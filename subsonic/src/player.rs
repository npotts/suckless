//! In-process audio playback.
//!
//! A track is downloaded progressively into a [`StreamBuf`]; the decoder reads from it
//! through a blocking `Read + Seek` handle, so playback starts as soon as enough data
//! has arrived instead of after the whole file is fetched.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow};
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player};

// ── Progressive download buffer ────────────────────────────────────────────

#[derive(Default)]
struct BufState {
    data: Vec<u8>,
    total: Option<u64>,
    done: bool,
    cancelled: bool,
    error: Option<String>,
}

/// Shared, growing byte buffer filled by the downloader and read by the decoder.
#[derive(Clone, Default)]
pub struct StreamBuf(Arc<(Mutex<BufState>, Condvar)>);

impl StreamBuf {
    pub fn new(total: Option<u64>) -> Self {
        let b = Self::default();
        b.0.0.lock().unwrap().total = total;
        b
    }
    pub fn push(&self, chunk: &[u8]) {
        let (m, cv) = &*self.0;
        m.lock().unwrap().data.extend_from_slice(chunk);
        cv.notify_all();
    }
    pub fn finish(&self, error: Option<String>) {
        let (m, cv) = &*self.0;
        let mut s = m.lock().unwrap();
        s.done = true;
        s.error = error;
        cv.notify_all();
    }
    /// Abort: any blocked or future read returns EOF immediately.
    pub fn cancel(&self) {
        let (m, cv) = &*self.0;
        m.lock().unwrap().cancelled = true;
        cv.notify_all();
    }
    /// A finished buffer holding already-downloaded (cached) bytes.
    pub fn from_bytes(data: Vec<u8>) -> Self {
        let b = Self::default();
        {
            let mut s = b.0.0.lock().unwrap();
            s.total = Some(data.len() as u64);
            s.data = data;
            s.done = true;
        }
        b
    }
    /// The complete bytes, if the download finished cleanly (for caching).
    pub fn complete_data(&self) -> Option<Vec<u8>> {
        let s = self.0.0.lock().unwrap();
        (s.done && !s.cancelled && s.error.is_none() && !s.data.is_empty()).then(|| s.data.clone())
    }
    /// (bytes downloaded, total if known)
    pub fn progress(&self) -> (u64, Option<u64>) {
        let s = self.0.0.lock().unwrap();
        (s.data.len() as u64, s.total)
    }
    /// Block until at least `n` bytes are available or the download ended.
    pub fn wait_for(&self, n: u64) -> Result<()> {
        let (m, cv) = &*self.0;
        let mut s = m.lock().unwrap();
        while (s.data.len() as u64) < n && !s.done && !s.cancelled {
            s = cv.wait(s).unwrap();
        }
        if s.cancelled {
            return Err(anyhow!("cancelled"));
        }
        if let Some(e) = &s.error {
            if s.data.is_empty() {
                return Err(anyhow!("download failed: {e}"));
            }
        }
        Ok(())
    }
    pub fn reader(&self) -> StreamReader {
        StreamReader { buf: self.clone(), pos: 0 }
    }
}

pub struct StreamReader {
    buf: StreamBuf,
    pos: u64,
}

impl Read for StreamReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let (m, cv) = &*self.buf.0;
        let mut s = m.lock().unwrap();
        loop {
            if s.cancelled {
                return Ok(0);
            }
            let len = s.data.len() as u64;
            if self.pos < len {
                let start = self.pos as usize;
                let n = out.len().min(len as usize - start);
                out[..n].copy_from_slice(&s.data[start..start + n]);
                self.pos += n as u64;
                return Ok(n);
            }
            if s.done {
                return Ok(0);
            }
            s = cv.wait(s).unwrap();
        }
    }
}

impl Seek for StreamReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let new = match to {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::Current(d) => self.pos as i64 + d,
            SeekFrom::End(d) => {
                let (m, cv) = &*self.buf.0;
                let mut s = m.lock().unwrap();
                // Without a known length we must wait for the whole file.
                while s.total.is_none() && !s.done && !s.cancelled {
                    s = cv.wait(s).unwrap();
                }
                let end = s.total.unwrap_or(s.data.len() as u64);
                end as i64 + d
            }
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

/// Bytes to buffer before handing the stream to the decoder.
pub const PREFETCH: u64 = 256 * 1024;

/// Build a decoder over a (possibly still downloading) buffer. Blocks until the
/// prefetch threshold is reached, so call it off the UI thread.
pub fn decode(buf: &StreamBuf, suffix: Option<&str>) -> Result<Decoder<StreamReader>> {
    buf.wait_for(PREFETCH)?;
    let mut b = Decoder::builder().with_data(buf.reader()).with_seekable(true).with_gapless(true);
    if let (_, Some(total)) = buf.progress() {
        b = b.with_byte_len(total);
    }
    if let Some(s) = suffix {
        b = b.with_hint(s);
    }
    b.build().map_err(|e| anyhow!("decode: {e}"))
}

// ── Output ──────────────────────────────────────────────────────────────────

pub struct Audio {
    sink: MixerDeviceSink,
    /// One player per track: dropping it stops that track without blocking.
    player: Option<Arc<Player>>,
    volume: f32,
}

impl Audio {
    pub fn open(volume: f32) -> Result<Self> {
        let mut sink = DeviceSinkBuilder::open_default_sink().map_err(|e| anyhow!("audio output: {e}"))?;
        sink.log_on_drop(false);
        Ok(Self { sink, player: None, volume })
    }

    pub fn play(&mut self, dec: Decoder<StreamReader>) {
        self.stop();
        let p = Player::connect_new(self.sink.mixer());
        p.set_volume(self.volume);
        p.append(dec);
        p.play();
        self.player = Some(Arc::new(p));
    }

    pub fn stop(&mut self) {
        if let Some(p) = self.player.take() {
            p.stop();
        }
    }

    pub fn toggle_pause(&self) {
        if let Some(p) = &self.player {
            if p.is_paused() { p.play() } else { p.pause() }
        }
    }

    pub fn is_paused(&self) -> bool {
        self.player.as_ref().is_some_and(|p| p.is_paused())
    }

    pub fn has_track(&self) -> bool {
        self.player.is_some()
    }

    /// True once the loaded track has played to its end.
    pub fn finished(&self) -> bool {
        self.player.as_ref().is_some_and(|p| p.empty())
    }

    pub fn position(&self) -> Duration {
        self.player.as_ref().map(|p| p.get_pos()).unwrap_or_default()
    }

    /// Seek without blocking the caller (rodio waits for the audio thread).
    pub fn seek(&self, to: Duration) {
        if let Some(p) = self.player.clone() {
            std::thread::spawn(move || {
                let _ = p.try_seek(to);
            });
        }
    }

    pub fn set_volume(&mut self, v: f32) {
        self.volume = v;
        if let Some(p) = &self.player {
            p.set_volume(v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_blocks_until_data_then_eof() {
        let buf = StreamBuf::new(Some(6));
        let mut r = buf.reader();
        let w = buf.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            w.push(b"abc");
            w.push(b"def");
            w.finish(None);
        });
        let mut out = Vec::new();
        r.read_to_end(&mut out).unwrap();
        t.join().unwrap();
        assert_eq!(out, b"abcdef");
        assert_eq!(r.seek(SeekFrom::End(-2)).unwrap(), 4);
        let mut two = [0u8; 2];
        r.read_exact(&mut two).unwrap();
        assert_eq!(&two, b"ef");
    }

    #[test]
    fn cancel_unblocks_reader() {
        let buf = StreamBuf::new(None);
        let mut r = buf.reader();
        let c = buf.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            c.cancel();
        });
        let mut b = [0u8; 4];
        assert_eq!(r.read(&mut b).unwrap(), 0);
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    use std::time::Instant;

    /// Feed a real file slowly and report how much had arrived when the decoder
    /// became ready. Run with: SSS_AUDIO=path cargo test decoder_start -- --ignored --nocapture
    #[test]
    #[ignore]
    fn decoder_start_needs_how_much() {
        let path = std::env::var("SSS_AUDIO").expect("SSS_AUDIO=file");
        let data = std::fs::read(&path).unwrap();
        let suffix = path.rsplit('.').next().map(str::to_string);
        let buf = StreamBuf::new(Some(data.len() as u64));
        let w = buf.clone();
        let total = data.len();
        std::thread::spawn(move || {
            for c in data.chunks(16 * 1024) {
                w.push(c);
                std::thread::sleep(Duration::from_millis(20));
            }
            w.finish(None);
        });
        let t = Instant::now();
        let r = decode(&buf, suffix.as_deref());
        let (got, _) = buf.progress();
        println!("{path}: ready={} after {:?}, {got}/{total} bytes downloaded", r.is_ok(), t.elapsed());
    }
}
