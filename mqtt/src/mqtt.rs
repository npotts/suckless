//! Broker connection: one worker thread per connection, talking to the UI
//! through a channel. The UI never blocks on the network.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, Local};
use rumqttc::v5::mqttbytes::v5 as p5;
use rumqttc::TlsConfiguration;
use serde::{Deserialize, Serialize};

use crate::log::Level;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    Tcp,
    Tls,
    Ws,
    Wss,
}

impl Transport {
    pub const ALL: [Transport; 4] = [Transport::Tcp, Transport::Tls, Transport::Ws, Transport::Wss];

    pub fn label(self) -> &'static str {
        match self {
            Transport::Tcp => "TCP",
            Transport::Tls => "TLS",
            Transport::Ws => "WebSocket",
            Transport::Wss => "WebSocket+TLS",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Transport::Tcp => 1883,
            Transport::Tls => 8883,
            Transport::Ws => 8080,
            Transport::Wss => 8443,
        }
    }

    fn is_ws(self) -> bool {
        matches!(self, Transport::Ws | Transport::Wss)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Protocol {
    #[serde(rename = "3.1.1")]
    V311,
    #[serde(rename = "5")]
    V5,
}

impl Protocol {
    pub fn label(self) -> &'static str {
        match self {
            Protocol::V311 => "3.1.1",
            Protocol::V5 => "5.0",
        }
    }
}

/// Broker settings as stored in a connection profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub host: String,
    pub port: u16,
    pub transport: Transport,
    pub ws_path: String,
    pub protocol: Protocol,
    /// Empty means a random id is generated on each connect.
    pub client_id: String,
    pub username: String,
    pub password: String,
    pub keep_alive_secs: u16,
    pub clean_session: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            host: "localhost".into(),
            port: 1883,
            transport: Transport::Tcp,
            ws_path: "/mqtt".into(),
            protocol: Protocol::V311,
            client_id: String::new(),
            username: String::new(),
            password: String::new(),
            keep_alive_secs: 30,
            clean_session: true,
        }
    }
}

fn random_client_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("sucklessMqtt-{:08x}", nanos ^ std::process::id())
}

impl Settings {
    /// Address handed to rumqttc: a plain host, or a full URL for websockets.
    fn broker_addr(&self) -> String {
        if self.transport.is_ws() {
            let scheme = if self.transport == Transport::Wss { "wss" } else { "ws" };
            let path = if self.ws_path.starts_with('/') {
                self.ws_path.clone()
            } else {
                format!("/{}", self.ws_path)
            };
            format!("{scheme}://{}:{}{path}", self.host, self.port)
        } else {
            self.host.clone()
        }
    }

    pub fn describe(&self) -> String {
        let scheme = match self.transport {
            Transport::Tcp => "mqtt",
            Transport::Tls => "mqtts",
            Transport::Ws => "ws",
            Transport::Wss => "wss",
        };
        let path = if self.transport.is_ws() { self.ws_path.as_str() } else { "" };
        format!(
            "{scheme}://{}:{}{path} (MQTT {})",
            self.host,
            self.port,
            self.protocol.label()
        )
    }
}

/// A message to publish. `content_type`, `response_topic` and
/// `correlation` are MQTT 5 properties.
pub struct Outgoing {
    pub topic: String,
    pub qos: u8,
    pub retain: bool,
    pub payload: Bytes,
    pub content_type: Option<String>,
    pub response_topic: Option<String>,
    pub correlation: Option<Bytes>,
}

#[derive(Clone)]
pub struct Message {
    pub time: DateTime<Local>,
    pub topic: String,
    pub qos: u8,
    pub retain: bool,
    pub dup: bool,
    pub payload: Bytes,
    pub props: Option<Box<p5::PublishProperties>>,
}

pub enum Event {
    Connected { session_present: bool },
    ConnectionLost { reason: String, retry_in: Duration },
    Stopped,
    Message(Message),
    Log(Level, String),
}

/// Events are tagged with the connection generation so the UI can drop
/// stragglers from a connection it already replaced.
pub struct Envelope {
    pub generation: u64,
    pub event: Event,
}

enum ClientKind {
    V4(rumqttc::Client),
    V5(rumqttc::v5::Client),
}

pub struct Connection {
    client: ClientKind,
    stop: Arc<AtomicBool>,
}

const MAX_BACKOFF_SECS: u64 = 30;
const REPAINT_INTERVAL: Duration = Duration::from_millis(33);

fn tls_config() -> Result<TlsConfiguration, String> {
    static CONFIG: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let loaded = rustls_native_certs::load_native_certs();
            let mut roots = rustls::RootCertStore::empty();
            let (added, _) = roots.add_parsable_certificates(loaded.certs);
            if added == 0 {
                return Err(format!(
                    "no usable system CA certificates found ({} load errors)",
                    loaded.errors.len()
                ));
            }
            let config = rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth();
            Ok(Arc::new(config))
        })
        .clone()
        .map(TlsConfiguration::Rustls)
}

fn qos_v4(qos: u8) -> rumqttc::QoS {
    match qos {
        0 => rumqttc::QoS::AtMostOnce,
        1 => rumqttc::QoS::AtLeastOnce,
        _ => rumqttc::QoS::ExactlyOnce,
    }
}

fn qos_v5(qos: u8) -> rumqttc::v5::mqttbytes::QoS {
    match qos {
        0 => rumqttc::v5::mqttbytes::QoS::AtMostOnce,
        1 => rumqttc::v5::mqttbytes::QoS::AtLeastOnce,
        _ => rumqttc::v5::mqttbytes::QoS::ExactlyOnce,
    }
}

/// Worker-side sender: wraps events with the generation and wakes the UI.
#[derive(Clone)]
struct Out {
    generation: u64,
    tx: Sender<Envelope>,
    ctx: eframe::egui::Context,
}

impl Out {
    fn send(&self, event: Event) {
        let urgent = !matches!(event, Event::Message(_));
        let _ = self.tx.send(Envelope { generation: self.generation, event });
        // Message bursts are coalesced into ~30 UI frames per second.
        if urgent {
            self.ctx.request_repaint();
        } else {
            self.ctx.request_repaint_after(REPAINT_INTERVAL);
        }
    }

    fn log(&self, level: Level, text: impl Into<String>) {
        self.send(Event::Log(level, text.into()));
    }

    fn lost(&self, reason: String, backoff: &mut u64, stop: &AtomicBool) {
        let wait = Duration::from_secs(*backoff);
        self.send(Event::ConnectionLost { reason, retry_in: wait });
        sleep_unless_stopped(wait, stop);
        *backoff = (*backoff * 2).min(MAX_BACKOFF_SECS);
    }
}

fn sleep_unless_stopped(total: Duration, stop: &AtomicBool) {
    let step = Duration::from_millis(100);
    let mut slept = Duration::ZERO;
    while slept < total && !stop.load(Ordering::Relaxed) {
        thread::sleep(step);
        slept += step;
    }
}

impl Connection {
    pub fn start(
        generation: u64,
        settings: &Settings,
        tx: Sender<Envelope>,
        ctx: eframe::egui::Context,
    ) -> Result<Self, String> {
        if settings.host.trim().is_empty() {
            return Err("host is empty".into());
        }
        let out = Out { generation, tx, ctx };
        let stop = Arc::new(AtomicBool::new(false));
        let addr = settings.broker_addr();
        let keep_alive = Duration::from_secs(settings.keep_alive_secs.max(5) as u64);
        let client_id = match settings.client_id.trim() {
            "" => random_client_id(),
            id => id.to_string(),
        };

        let tls = match settings.transport {
            Transport::Tls | Transport::Wss => Some(tls_config()?),
            _ => None,
        };
        let transport = match settings.transport {
            Transport::Tcp => rumqttc::Transport::Tcp,
            Transport::Tls => rumqttc::Transport::Tls(tls.unwrap()),
            Transport::Ws => rumqttc::Transport::Ws,
            Transport::Wss => rumqttc::Transport::Wss(tls.unwrap()),
        };

        let client = match settings.protocol {
            Protocol::V311 => {
                let mut opts = rumqttc::MqttOptions::new(&client_id, addr, settings.port);
                opts.set_keep_alive(keep_alive)
                    .set_clean_session(settings.clean_session)
                    .set_transport(transport)
                    .set_max_packet_size(256 * 1024 * 1024, 256 * 1024 * 1024);
                if !settings.username.is_empty() {
                    opts.set_credentials(&settings.username, &settings.password);
                }
                let (client, conn) = rumqttc::Client::new(opts, 64);
                let stop = stop.clone();
                thread::Builder::new()
                    .name("mqtt-v4".into())
                    .spawn(move || run_v4(conn, out, stop))
                    .map_err(|e| e.to_string())?;
                ClientKind::V4(client)
            }
            Protocol::V5 => {
                let mut opts = rumqttc::v5::MqttOptions::new(&client_id, addr, settings.port);
                opts.set_keep_alive(keep_alive)
                    .set_clean_start(settings.clean_session)
                    .set_transport(transport)
                    .set_max_packet_size(Some(256 * 1024 * 1024));
                if !settings.username.is_empty() {
                    opts.set_credentials(&settings.username, &settings.password);
                }
                let (client, conn) = rumqttc::v5::Client::new(opts, 64);
                let stop = stop.clone();
                thread::Builder::new()
                    .name("mqtt-v5".into())
                    .spawn(move || run_v5(conn, out, stop))
                    .map_err(|e| e.to_string())?;
                ClientKind::V5(client)
            }
        };

        Ok(Self { client, stop })
    }

    pub fn subscribe(&self, topic: &str, qos: u8) -> Result<(), String> {
        let ok = match &self.client {
            ClientKind::V4(c) => c.try_subscribe(topic, qos_v4(qos)).is_ok(),
            ClientKind::V5(c) => c.try_subscribe(topic, qos_v5(qos)).is_ok(),
        };
        if ok {
            Ok(())
        } else {
            Err(format!("could not queue subscribe for '{topic}' (request queue full or closed)"))
        }
    }

    pub fn unsubscribe(&self, topic: &str) -> Result<(), String> {
        let ok = match &self.client {
            ClientKind::V4(c) => c.try_unsubscribe(topic).is_ok(),
            ClientKind::V5(c) => c.try_unsubscribe(topic).is_ok(),
        };
        if ok {
            Ok(())
        } else {
            Err(format!("could not queue unsubscribe for '{topic}'"))
        }
    }

    /// Queues a publish. The MQTT 5 properties in `out` are dropped on 3.1.1.
    pub fn publish(&self, out: Outgoing) -> Result<(), String> {
        let topic = out.topic.clone();
        let result = match &self.client {
            ClientKind::V4(c) => {
                c.try_publish(out.topic, qos_v4(out.qos), out.retain, out.payload.to_vec()).map_err(|e| e.to_string())
            }
            ClientKind::V5(c) => {
                let props = p5::PublishProperties {
                    content_type: out.content_type,
                    response_topic: out.response_topic,
                    correlation_data: out.correlation,
                    ..Default::default()
                };
                c.try_publish_with_properties(out.topic, qos_v5(out.qos), out.retain, out.payload, props)
                    .map_err(|e| e.to_string())
            }
        };
        result.map_err(|e| format!("could not queue publish to '{topic}': {e}"))
    }

    pub fn is_v5(&self) -> bool {
        matches!(self.client, ClientKind::V5(_))
    }

    pub fn disconnect(&self) {
        self.stop.store(true, Ordering::Relaxed);
        match &self.client {
            ClientKind::V4(c) => {
                let _ = c.try_disconnect();
            }
            ClientKind::V5(c) => {
                let _ = c.try_disconnect();
            }
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.disconnect();
    }
}

fn run_v4(mut conn: rumqttc::Connection, out: Out, stop: Arc<AtomicBool>) {
    use rumqttc::{Event as E, Outgoing, Packet, SubscribeReasonCode};
    let mut backoff = 1;
    for event in conn.iter() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match event {
            Ok(E::Incoming(Packet::ConnAck(ack))) => {
                backoff = 1;
                out.send(Event::Connected { session_present: ack.session_present });
            }
            Ok(E::Incoming(Packet::Publish(p))) => out.send(Event::Message(Message {
                time: Local::now(),
                topic: p.topic,
                qos: p.qos as u8,
                retain: p.retain,
                dup: p.dup,
                payload: p.payload,
                props: None,
            })),
            Ok(E::Incoming(Packet::SubAck(ack))) => {
                for code in &ack.return_codes {
                    if *code == SubscribeReasonCode::Failure {
                        out.log(Level::Error, format!("broker rejected subscription (packet id {})", ack.pkid));
                    }
                }
            }
            Ok(E::Outgoing(Outgoing::Disconnect)) => break,
            Ok(_) => {}
            Err(e) => out.lost(e.to_string(), &mut backoff, &stop),
        }
    }
    out.send(Event::Stopped);
}

fn run_v5(mut conn: rumqttc::v5::Connection, out: Out, stop: Arc<AtomicBool>) {
    use p5::{Packet, SubscribeReasonCode};
    use rumqttc::v5::Event as E;
    use rumqttc::Outgoing;
    let mut backoff = 1;
    for event in conn.iter() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match event {
            Ok(E::Incoming(Packet::ConnAck(ack))) => {
                backoff = 1;
                out.send(Event::Connected { session_present: ack.session_present });
            }
            Ok(E::Incoming(Packet::Publish(p))) => out.send(Event::Message(Message {
                time: Local::now(),
                topic: String::from_utf8_lossy(&p.topic).into_owned(),
                qos: p.qos as u8,
                retain: p.retain,
                dup: p.dup,
                payload: p.payload,
                props: p.properties.map(Box::new),
            })),
            Ok(E::Incoming(Packet::SubAck(ack))) => {
                let reason = ack
                    .properties
                    .as_ref()
                    .and_then(|p| p.reason_string.clone())
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default();
                for code in &ack.return_codes {
                    if !matches!(code, SubscribeReasonCode::Success(_)) {
                        out.log(
                            Level::Error,
                            format!("broker rejected subscription (packet id {}): {code:?}{reason}", ack.pkid),
                        );
                    }
                }
            }
            Ok(E::Incoming(Packet::Disconnect(d))) => {
                let reason = d
                    .properties
                    .and_then(|p| p.reason_string)
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default();
                out.log(Level::Warn, format!("broker sent DISCONNECT {:?}{reason}", d.reason_code));
            }
            Ok(E::Outgoing(Outgoing::Disconnect)) => break,
            Ok(_) => {}
            Err(e) => out.lost(e.to_string(), &mut backoff, &stop),
        }
    }
    out.send(Event::Stopped);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    /// Needs a broker: `mosquitto -c` with anonymous TCP on 18831 and
    /// websockets on 18832. Run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn roundtrip_against_local_broker() {
        for (transport, port) in [(Transport::Tcp, 18831), (Transport::Ws, 18832)] {
            for protocol in [Protocol::V311, Protocol::V5] {
                roundtrip(transport, port, protocol);
            }
        }
    }

    fn roundtrip(transport: Transport, port: u16, protocol: Protocol) {
        let settings = Settings { port, transport, protocol, ws_path: "/".into(), ..Settings::default() };
        let (tx, rx) = mpsc::channel();
        let conn = Connection::start(1, &settings, tx, eframe::egui::Context::default()).unwrap();
        let label = settings.describe();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got = None;
        while got.is_none() && Instant::now() < deadline {
            let Ok(env) = rx.recv_timeout(Duration::from_millis(100)) else { continue };
            match env.event {
                Event::Connected { .. } => {
                    conn.subscribe("sucklessMqtt/test/#", 1).unwrap();
                    std::thread::sleep(Duration::from_millis(200));
                    let status = std::process::Command::new("mosquitto_pub")
                        .args(["-p", "18831", "-t", "sucklessMqtt/test/a", "-m", "hello\u{1}"])
                        .status()
                        .unwrap();
                    assert!(status.success());
                }
                Event::Message(m) => got = Some(m),
                Event::ConnectionLost { reason, .. } => panic!("{label}: {reason}"),
                Event::Log(level, text) => println!("{label}: {level:?} {text}"),
                Event::Stopped => panic!("{label}: stopped"),
            }
        }
        let m = got.unwrap_or_else(|| panic!("{label}: no message"));
        assert_eq!(m.topic, "sucklessMqtt/test/a");
        assert_eq!(&m.payload[..], b"hello\x01");
        conn.disconnect();
        let stopped = (0..50).any(|_| {
            matches!(rx.recv_timeout(Duration::from_millis(100)), Ok(Envelope { event: Event::Stopped, .. }))
        });
        assert!(stopped, "{label}: worker did not stop");
        println!("ok: {label}");
    }
}
