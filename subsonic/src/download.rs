//! Download plumbing: cancellation, priority, and stall detection.
//!
//! The queue always wins. Queue downloads (the playing track, then the next few
//! tracks) hold the [`Gate`]; background "cache for offline" jobs wait at the gate
//! before every chunk. Every download takes a [`Cancel`] so it stops immediately
//! when the track or the queue changes, not at the next chunk.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use opensubsonic::{Client, StreamOptions};
use tokio::sync::Notify;

/// A download that receives nothing for this long is abandoned.
pub const STALL: Duration = Duration::from_secs(20);

#[derive(Default)]
struct CancelInner {
    flag: AtomicBool,
    notify: Notify,
}

/// Cancellation token shared between the UI and one download job.
#[derive(Clone, Default)]
pub struct Cancel(Arc<CancelInner>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.flag.store(true, Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.flag.load(Ordering::SeqCst)
    }

    /// Resolves once cancelled.
    pub async fn cancelled(&self) {
        loop {
            let n = self.0.notify.notified();
            tokio::pin!(n);
            n.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            n.await;
        }
    }

    /// Run `fut` unless cancelled first.
    pub async fn run<T>(&self, fut: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            _ = self.cancelled() => None,
            v = fut => Some(v),
        }
    }
}

/// Counts active queue downloads; background downloads wait until it's zero.
#[derive(Clone, Default)]
pub struct Gate(Arc<AtomicUsize>);

pub struct GateGuard(Gate);

impl Drop for GateGuard {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Gate {
    /// Mark a queue download as active until the guard drops.
    pub fn hold(&self) -> GateGuard {
        self.0.fetch_add(1, Ordering::SeqCst);
        GateGuard(self.clone())
    }

    pub fn busy(&self) -> bool {
        self.0.load(Ordering::SeqCst) > 0
    }

    /// Wait until no queue download is running.
    pub async fn wait_clear(&self) {
        while self.busy() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Fetch {
    Done,
    Cancelled,
}

/// Stream a song chunk by chunk into `sink`. Stops when cancelled, when no data
/// arrives for [`STALL`], or on error. With `yield_to`, pauses before every chunk
/// while the queue is downloading.
pub async fn fetch(
    client: &Client,
    id: &str,
    opts: &StreamOptions,
    cancel: &Cancel,
    yield_to: Option<&Gate>,
    mut sink: impl FnMut(&[u8]),
) -> Result<Fetch, String> {
    if let Some(g) = yield_to {
        if cancel.run(g.wait_clear()).await.is_none() {
            return Ok(Fetch::Cancelled);
        }
    }
    let start = cancel.run(tokio::time::timeout(STALL, client.stream_chunked(id, opts))).await;
    let mut stream = match start {
        None => return Ok(Fetch::Cancelled),
        Some(Err(_)) => return Err(format!("no response in {}s", STALL.as_secs())),
        Some(Ok(Err(e))) => return Err(e.to_string()),
        Some(Ok(Ok(s))) => s,
    };
    loop {
        if let Some(g) = yield_to {
            if cancel.run(g.wait_clear()).await.is_none() {
                return Ok(Fetch::Cancelled);
            }
        }
        match cancel.run(tokio::time::timeout(STALL, stream.next())).await {
            None => return Ok(Fetch::Cancelled),
            Some(Err(_)) => return Err(format!("stalled: no data for {}s", STALL.as_secs())),
            Some(Ok(None)) => return Ok(Fetch::Done),
            Some(Ok(Some(Err(e)))) => return Err(e.to_string()),
            Some(Ok(Some(Ok(chunk)))) => sink(&chunk),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancel_interrupts_a_pending_future() {
        let c = Cancel::default();
        let c2 = c.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            c2.cancel();
        });
        let r = c.run(tokio::time::sleep(Duration::from_secs(30))).await;
        assert!(r.is_none());
        // Already-cancelled tokens resolve immediately.
        assert!(c.run(async { 1 }).await.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gate_holds_background_until_released() {
        let g = Gate::default();
        let guard = g.hold();
        assert!(g.busy());
        let g2 = g.clone();
        let waiter = tokio::spawn(async move { g2.wait_clear().await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiter.is_finished());
        drop(guard);
        tokio::time::timeout(Duration::from_secs(2), waiter).await.unwrap().unwrap();
    }
}
