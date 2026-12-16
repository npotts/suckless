//! Serial ports: listing them, and one worker thread per open port.
//!
//! The worker owns the port. It reads (with a short timeout), splits the
//! bytes into frames, writes what the UI queues (paced uploads, macros with
//! waits), drives DTR/RTS/break, polls the modem lines, and when the device
//! disappears it waits for it to come back (matched by USB serial number,
//! else by path) and reopens it. The UI never touches the port; it sends
//! `Command`s and receives `Event`s, so a stuck port can't freeze the window.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use serialport::SerialPort;

use crate::framer::{self, Framer};

#[cfg(unix)]
type Native = serialport::TTYPort;
#[cfg(windows)]
type Native = serialport::COMPort;

/// How long a read waits for data; also the worker's tick.
const READ_TIMEOUT: Duration = Duration::from_millis(10);
const LINES_EVERY: Duration = Duration::from_millis(100);
const RESCAN_EVERY: Duration = Duration::from_secs(1);
/// Bytes written per step of an unpaced upload.
const UPLOAD_CHUNK: usize = 4096;

/// A port found on the system.
#[derive(Clone, Debug, PartialEq)]
pub struct PortInfo {
    pub path: String,
    /// "Arduino Uno", "FT232R USB UART", or the port type.
    pub desc: String,
    /// "2341:0043  SN 8573…" for USB adapters.
    pub usb: Option<String>,
    pub serial_number: Option<String>,
}

pub fn list() -> Vec<PortInfo> {
    let mut ports: Vec<PortInfo> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            let (desc, usb, serial_number) = match p.port_type {
                serialport::SerialPortType::UsbPort(u) => {
                    let desc = [u.manufacturer.as_deref(), u.product.as_deref()]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" ");
                    let mut usb = format!("{:04x}:{:04x}", u.vid, u.pid);
                    if let Some(sn) = &u.serial_number {
                        usb += &format!("  SN {sn}");
                    }
                    (if desc.is_empty() { "USB serial".into() } else { desc }, Some(usb), u.serial_number)
                }
                serialport::SerialPortType::BluetoothPort => ("Bluetooth".into(), None, None),
                serialport::SerialPortType::PciPort => ("PCI".into(), None, None),
                serialport::SerialPortType::Unknown => ("Serial port".into(), None, None),
            };
            PortInfo { path: p.port_name, desc, usb, serial_number }
        })
        .collect();
    ports.retain(|p| !placeholder_uart(&p.path));
    // ttyS2 before ttyS10.
    ports.sort_by_key(|p| natural_key(&p.path));
    ports
}

/// Linux creates ttyS0..ttyS31 whether or not there is a UART behind them;
/// sysfs gives those type 0 (PORT_UNKNOWN).
#[cfg(target_os = "linux")]
fn placeholder_uart(path: &str) -> bool {
    let Some(name) = path.strip_prefix("/dev/").filter(|n| n.starts_with("ttyS")) else { return false };
    std::fs::read_to_string(format!("/sys/class/tty/{name}/type")).is_ok_and(|t| t.trim() == "0")
}

#[cfg(not(target_os = "linux"))]
fn placeholder_uart(_path: &str) -> bool {
    false
}

/// Sort key that orders the digits in a name by value.
fn natural_key(s: &str) -> (String, u64) {
    let digits = s.len() - s.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (stem, num) = s.split_at(s.len() - digits);
    (stem.to_string(), num.parse().unwrap_or(0))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Parity {
    None,
    Even,
    Odd,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flow {
    None,
    RtsCts,
    XonXoff,
}

/// Everything the worker needs to open and frame a port.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub baud: u32,
    pub data_bits: u8,
    pub parity: Parity,
    pub stop_bits: u8,
    pub flow: Flow,
    pub framer: framer::Kind,
    pub max_len: usize,
    pub flush_ms: f64,
    pub reconnect: bool,
    pub dtr: bool,
    pub rts: bool,
}

pub enum Command {
    Configure(Settings),
    Write(Vec<u8>),
    /// Parts sent one after another, each after its wait (seconds).
    Sequence(Vec<(f64, Vec<u8>)>),
    Upload { data: Vec<u8>, byte_delay_ms: f64, line_delay_ms: f64 },
    CancelUpload,
    Dtr(bool),
    Rts(bool),
    Break(Duration),
}

/// The modem input lines; `None` when the port can't tell (a pty, say).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Lines {
    pub cts: Option<bool>,
    pub dsr: Option<bool>,
    pub ri: Option<bool>,
    pub cd: Option<bool>,
}

/// Line errors counted by the driver since the port was opened (Linux).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Errors {
    pub parity: u64,
    pub framing: u64,
    pub overrun: u64,
    pub breaks: u64,
}

#[derive(Debug)]
pub enum Event {
    Opened { path: String, serial_number: Option<String> },
    /// Couldn't open; still trying when reconnecting, else given up.
    OpenFailed { error: String, retrying: bool },
    /// Bytes as read, and the frames they completed.
    Data { t: f64, bytes: Vec<u8>, frames: Vec<framer::Out> },
    /// Frames ended by time (idle gap, flush).
    Frames(Vec<framer::Out>),
    /// Bytes written (one `Write`, sequence part or upload step).
    Sent { t: f64, bytes: Vec<u8> },
    Lines(Lines),
    Errors(Errors),
    /// The device went away; waiting for it when reconnecting.
    Lost { error: String, waiting: bool },
    Upload { sent: usize, total: usize, done: bool },
    /// A non-fatal problem (a setting the port refused, a failed write).
    Problem(String),
}

/// From a worker to the UI: which tab, which open (stale ones are ignored), what.
pub struct Envelope {
    pub tab: u64,
    pub generation: u64,
    pub event: Event,
}

/// The UI's end of an open port. Dropping it stops the worker and closes the port.
pub struct Connection {
    tx: Sender<Command>,
    pub generation: u64,
}

impl Connection {
    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }
}

pub fn open(
    path: String,
    serial_number: Option<String>,
    settings: Settings,
    start: Instant,
    tab: u64,
    generation: u64,
    events: Sender<Envelope>,
    ctx: egui::Context,
) -> Connection {
    let (tx, rx) = mpsc::channel();
    let worker = Worker {
        path,
        serial_number,
        settings,
        start,
        out: Out { tab, generation, events, ctx },
        rx,
    };
    thread::Builder::new()
        .name(format!("port-{tab}"))
        .spawn(move || worker.run())
        .expect("spawn port worker");
    Connection { tx, generation }
}

struct Out {
    tab: u64,
    generation: u64,
    events: Sender<Envelope>,
    ctx: egui::Context,
}

impl Out {
    /// False once the UI is gone.
    fn send(&self, event: Event) -> bool {
        let ok = self.events.send(Envelope { tab: self.tab, generation: self.generation, event }).is_ok();
        self.ctx.request_repaint();
        ok
    }
}

struct Worker {
    path: String,
    serial_number: Option<String>,
    settings: Settings,
    start: Instant,
    out: Out,
    rx: Receiver<Command>,
}

/// A write waiting its turn.
struct Pending {
    due: Instant,
    bytes: Vec<u8>,
}

struct Upload {
    data: Vec<u8>,
    pos: usize,
    byte_delay: Duration,
    line_delay: Duration,
    next: Instant,
}

enum Step {
    Continue,
    Stop,
}

impl Worker {
    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    fn run(mut self) {
        let mut last_error = None;
        loop {
            match self.try_open() {
                Ok(port) => {
                    last_error = None;
                    if let Step::Stop = self.serve(port) {
                        return;
                    }
                    // Lost; serve() said whether we wait.
                    if !self.settings.reconnect {
                        return;
                    }
                }
                Err(e) => {
                    let retrying = self.settings.reconnect;
                    if last_error.as_ref() != Some(&e) {
                        if !self.out.send(Event::OpenFailed { error: e.clone(), retrying }) {
                            return;
                        }
                        last_error = Some(e);
                    }
                    if !retrying {
                        return;
                    }
                }
            }
            // Waiting for the device: take commands (settings may change), rescan now and then.
            let until = Instant::now() + RESCAN_EVERY;
            while Instant::now() < until {
                match self.rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(Command::Configure(s)) => self.settings = s,
                    Ok(Command::Dtr(v)) => self.settings.dtr = v,
                    Ok(Command::Rts(v)) => self.settings.rts = v,
                    Ok(_) => {}
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            self.find_device();
        }
    }

    /// When the device is back under another path (same USB serial number), follow it.
    fn find_device(&mut self) {
        let Some(sn) = &self.serial_number else { return };
        if let Some(p) = list().into_iter().find(|p| p.serial_number.as_ref() == Some(sn)) {
            self.path = p.path;
        }
    }

    fn try_open(&mut self) -> Result<Native, String> {
        let s = &self.settings;
        let mut port = serialport::new(&self.path, s.baud)
            .data_bits(data_bits(s.data_bits))
            .parity(parity(s.parity))
            .stop_bits(if s.stop_bits == 2 { serialport::StopBits::Two } else { serialport::StopBits::One })
            .flow_control(flow(s.flow))
            .timeout(READ_TIMEOUT)
            .open_native()
            .map_err(|e| format!("cannot open {}: {e}", self.path))?;
        // Ptys and some adapters don't have these lines; that's fine.
        let _ = port.write_data_terminal_ready(s.dtr);
        let _ = port.write_request_to_send(s.rts);
        if self.serial_number.is_none() {
            self.serial_number = list().into_iter().find(|p| p.path == self.path).and_then(|p| p.serial_number);
        }
        Ok(port)
    }

    fn configure(&mut self, port: &mut Native, s: Settings, framer: &mut Framer) {
        let old = std::mem::replace(&mut self.settings, s);
        let s = &self.settings;
        let mut problems = Vec::new();
        let mut check = |what: &str, r: serialport::Result<()>| {
            if let Err(e) = r {
                problems.push(format!("{what}: {e}"));
            }
        };
        if s.baud != old.baud {
            check("baud", port.set_baud_rate(s.baud));
        }
        if s.data_bits != old.data_bits {
            check("data bits", port.set_data_bits(data_bits(s.data_bits)));
        }
        if s.parity != old.parity {
            check("parity", port.set_parity(parity(s.parity)));
        }
        if s.stop_bits != old.stop_bits {
            let stop = if s.stop_bits == 2 { serialport::StopBits::Two } else { serialport::StopBits::One };
            check("stop bits", port.set_stop_bits(stop));
        }
        if s.flow != old.flow {
            check("flow control", port.set_flow_control(flow(s.flow)));
        }
        if (s.framer, s.max_len, s.flush_ms) != (old.framer, old.max_len, old.flush_ms) {
            *framer = make_framer(s);
        }
        for p in problems {
            self.out.send(Event::Problem(format!("{}: {p}", self.path)));
        }
    }

    /// Serves an open port until it is lost (Continue) or the UI closes it (Stop).
    fn serve(&mut self, mut port: Native) -> Step {
        let mut framer = make_framer(&self.settings);
        if !self.out.send(Event::Opened { path: self.path.clone(), serial_number: self.serial_number.clone() }) {
            return Step::Stop;
        }
        let mut queue: VecDeque<Pending> = VecDeque::new();
        let mut upload: Option<Upload> = None;
        let mut break_until: Option<Instant> = None;
        let mut lines = Lines::default();
        let mut lines_at = Instant::now();
        let mut first_lines = true;
        let errors_base = error_counts(&port);
        let mut errors = Errors::default();
        let mut buf = vec![0u8; 64 * 1024];

        loop {
            // Commands.
            loop {
                match self.rx.try_recv() {
                    Ok(Command::Configure(s)) => self.configure(&mut port, s, &mut framer),
                    Ok(Command::Write(bytes)) => queue.push_back(Pending { due: Instant::now(), bytes }),
                    Ok(Command::Sequence(parts)) => {
                        let mut at = queue.back().map_or(Instant::now(), |p| p.due.max(Instant::now()));
                        for (wait, bytes) in parts {
                            at += Duration::from_secs_f64(wait.max(0.0));
                            queue.push_back(Pending { due: at, bytes });
                        }
                    }
                    Ok(Command::Upload { data, byte_delay_ms, line_delay_ms }) => {
                        upload = Some(Upload {
                            data,
                            pos: 0,
                            byte_delay: Duration::from_secs_f64(byte_delay_ms.max(0.0) / 1000.0),
                            line_delay: Duration::from_secs_f64(line_delay_ms.max(0.0) / 1000.0),
                            next: Instant::now(),
                        });
                    }
                    Ok(Command::CancelUpload) => {
                        if let Some(u) = upload.take() {
                            self.out.send(Event::Upload { sent: u.pos, total: u.data.len(), done: true });
                        }
                    }
                    Ok(Command::Dtr(v)) => {
                        self.settings.dtr = v;
                        if let Err(e) = port.write_data_terminal_ready(v) {
                            self.out.send(Event::Problem(format!("DTR: {e}")));
                        }
                    }
                    Ok(Command::Rts(v)) => {
                        self.settings.rts = v;
                        if let Err(e) = port.write_request_to_send(v) {
                            self.out.send(Event::Problem(format!("RTS: {e}")));
                        }
                    }
                    Ok(Command::Break(d)) => match port.set_break() {
                        Ok(()) => break_until = Some(Instant::now() + d),
                        Err(e) => {
                            self.out.send(Event::Problem(format!("break: {e}")));
                        }
                    },
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Step::Stop,
                }
            }

            if break_until.is_some_and(|t| Instant::now() >= t) {
                let _ = port.clear_break();
                break_until = None;
            }

            // The next upload step, once earlier writes are out.
            if let Some(u) = &mut upload
                && queue.is_empty()
                && Instant::now() >= u.next
            {
                let rest = &u.data[u.pos..];
                let n = if !u.byte_delay.is_zero() {
                    1
                } else if !u.line_delay.is_zero() {
                    rest.iter().position(|&b| b == b'\n').map_or(rest.len(), |p| p + 1)
                } else {
                    rest.len().min(UPLOAD_CHUNK)
                };
                queue.push_back(Pending { due: Instant::now(), bytes: rest[..n].to_vec() });
                u.pos += n;
                u.next = Instant::now() + if u.byte_delay.is_zero() { u.line_delay } else { u.byte_delay };
                let done = u.pos >= u.data.len();
                self.out.send(Event::Upload { sent: u.pos, total: u.data.len(), done });
                if done {
                    upload = None;
                }
            }

            // Writes that are due. A full output buffer (flow control) leaves the rest for later.
            while queue.front().is_some_and(|p| Instant::now() >= p.due) {
                let p = queue.front_mut().unwrap();
                match port.write(&p.bytes) {
                    Ok(n) => {
                        let sent: Vec<u8> = p.bytes.drain(..n).collect();
                        if p.bytes.is_empty() {
                            queue.pop_front();
                        }
                        self.out.send(Event::Sent { t: self.now(), bytes: sent });
                    }
                    Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted) => break,
                    Err(e) => return self.lost(format!("write: {e}")),
                }
            }

            // Read (this is also the loop's pace: it waits up to READ_TIMEOUT).
            match port.read(&mut buf) {
                Ok(0) => return self.lost("the device closed".into()),
                Ok(n) => {
                    let t = self.now();
                    let bytes = buf[..n].to_vec();
                    let frames = framer.push(&bytes, t);
                    if !self.out.send(Event::Data { t, bytes, frames }) {
                        return Step::Stop;
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(e) => return self.lost(e.to_string()),
            }
            let timed = framer.tick(self.now());
            if !timed.is_empty() {
                self.out.send(Event::Frames(timed));
            }

            if lines_at.elapsed() >= LINES_EVERY {
                lines_at = Instant::now();
                let now = Lines {
                    cts: port.read_clear_to_send().ok(),
                    dsr: port.read_data_set_ready().ok(),
                    ri: port.read_ring_indicator().ok(),
                    cd: port.read_carrier_detect().ok(),
                };
                if now != lines || first_lines {
                    lines = now;
                    first_lines = false;
                    self.out.send(Event::Lines(lines));
                }
                if let (Some(base), Some(c)) = (errors_base, error_counts(&port)) {
                    let e = Errors {
                        parity: c.parity.saturating_sub(base.parity),
                        framing: c.framing.saturating_sub(base.framing),
                        overrun: c.overrun.saturating_sub(base.overrun),
                        breaks: c.breaks.saturating_sub(base.breaks),
                    };
                    if e != errors {
                        errors = e;
                        self.out.send(Event::Errors(e));
                    }
                }
            }
        }
    }

    fn lost(&mut self, error: String) -> Step {
        let waiting = self.settings.reconnect;
        if self.out.send(Event::Lost { error: format!("{}: {error}", self.path), waiting }) { Step::Continue } else { Step::Stop }
    }
}

fn make_framer(s: &Settings) -> Framer {
    let mut f = Framer::new(s.framer);
    f.max_len = s.max_len;
    f.flush_ms = s.flush_ms;
    f
}

fn data_bits(n: u8) -> serialport::DataBits {
    match n {
        5 => serialport::DataBits::Five,
        6 => serialport::DataBits::Six,
        7 => serialport::DataBits::Seven,
        _ => serialport::DataBits::Eight,
    }
}

fn parity(p: Parity) -> serialport::Parity {
    match p {
        Parity::None => serialport::Parity::None,
        Parity::Even => serialport::Parity::Even,
        Parity::Odd => serialport::Parity::Odd,
    }
}

fn flow(f: Flow) -> serialport::FlowControl {
    match f {
        Flow::None => serialport::FlowControl::None,
        Flow::RtsCts => serialport::FlowControl::Hardware,
        Flow::XonXoff => serialport::FlowControl::Software,
    }
}

/// The driver's error counters (TIOCGICOUNT); `None` where unsupported.
#[cfg(target_os = "linux")]
fn error_counts(port: &Native) -> Option<Errors> {
    use std::os::fd::AsRawFd;
    #[repr(C)]
    #[derive(Default)]
    struct SerialIcounter {
        cts: libc::c_int,
        dsr: libc::c_int,
        rng: libc::c_int,
        dcd: libc::c_int,
        rx: libc::c_int,
        tx: libc::c_int,
        frame: libc::c_int,
        overrun: libc::c_int,
        parity: libc::c_int,
        brk: libc::c_int,
        buf_overrun: libc::c_int,
        reserved: [libc::c_int; 9],
    }
    const TIOCGICOUNT: libc::c_ulong = 0x545D;
    let mut c = SerialIcounter::default();
    // SAFETY: TIOCGICOUNT fills a serial_icounter_struct, which `c` matches in layout.
    let r = unsafe { libc::ioctl(port.as_raw_fd(), TIOCGICOUNT as _, &mut c as *mut SerialIcounter) };
    (r == 0).then(|| Errors {
        parity: c.parity as u64,
        framing: c.frame as u64,
        overrun: (c.overrun + c.buf_overrun) as u64,
        breaks: c.brk as u64,
    })
}

#[cfg(not(target_os = "linux"))]
fn error_counts(_port: &Native) -> Option<Errors> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::framer::LineEnd;

    fn settings() -> Settings {
        Settings {
            baud: 115_200,
            data_bits: 8,
            parity: Parity::None,
            stop_bits: 1,
            flow: Flow::None,
            framer: framer::Kind::Line(LineEnd::CrLf),
            max_len: 4096,
            flush_ms: 1000.0,
            reconnect: false,
            dtr: true,
            rts: true,
        }
    }

    /// Waits for an event matching `want`, skipping others.
    fn expect(rx: &Receiver<Envelope>, what: &str, mut want: impl FnMut(&Event) -> bool) -> Event {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if let Ok(env) = rx.recv_timeout(Duration::from_millis(50))
                && want(&env.event)
            {
                return env.event;
            }
        }
        panic!("timed out waiting for {what}");
    }

    #[test]
    fn reads_frames_writes_and_notices_loss() {
        let (mut master, slave) = serialport::TTYPort::pair().unwrap();
        let path = slave.name().unwrap();
        // The worker opens the device end itself (exclusively).
        drop(slave);
        let (tx, rx) = mpsc::channel();
        let conn = open(path.clone(), None, settings(), Instant::now(), 7, 1, tx, egui::Context::default());
        expect(&rx, "Opened", |e| matches!(e, Event::Opened { .. }));

        // Device -> app: a line split over two writes comes out as one frame.
        master.write_all(b"temp=21").unwrap();
        master.write_all(b".5\r\nhum=40\r\n").unwrap();
        let mut frames = Vec::new();
        while frames.len() < 2 {
            if let Event::Data { frames: f, .. } = expect(&rx, "Data", |e| matches!(e, Event::Data { .. })) {
                frames.extend(f.into_iter().map(|(_, d, _)| String::from_utf8(d).unwrap()));
            }
        }
        assert_eq!(frames, ["temp=21.5", "hum=40"]);

        // App -> device, including a sequence with a wait.
        conn.send(Command::Write(b"id\r".to_vec()));
        conn.send(Command::Sequence(vec![(0.0, b"A".to_vec()), (0.05, b"B".to_vec())]));
        let mut got = Vec::new();
        let until = Instant::now() + Duration::from_secs(5);
        master.set_timeout(Duration::from_millis(50)).unwrap();
        let mut buf = [0u8; 64];
        while got.len() < 5 && Instant::now() < until {
            if let Ok(n) = master.read(&mut buf) {
                got.extend_from_slice(&buf[..n]);
            }
        }
        assert_eq!(got, b"id\rAB");
        expect(&rx, "Sent", |e| matches!(e, Event::Sent { bytes, .. } if bytes == b"id\r"));

        // Idle-gap framing ends frames by time.
        let mut s = settings();
        s.framer = framer::Kind::IdleGap { ms: 20.0 };
        conn.send(Command::Configure(s));
        std::thread::sleep(Duration::from_millis(50));
        master.write_all(&[1, 2, 3]).unwrap();
        let ev = expect(&rx, "a timed frame", |e| matches!(e, Event::Frames(_)));
        let Event::Frames(f) = ev else { unreachable!() };
        assert_eq!(f[0].1, vec![1, 2, 3]);

        // The other end goes away.
        drop(master);
        expect(&rx, "Lost", |e| matches!(e, Event::Lost { .. }));
        drop(conn);
    }

    #[test]
    fn missing_port_reports_failure() {
        let (tx, rx) = mpsc::channel();
        let _conn = open("/dev/nonexistent-serial".into(), None, settings(), Instant::now(), 1, 1, tx, egui::Context::default());
        let ev = expect(&rx, "OpenFailed", |e| matches!(e, Event::OpenFailed { .. }));
        assert!(matches!(ev, Event::OpenFailed { retrying: false, .. }));
    }
}
