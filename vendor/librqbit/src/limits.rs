use parking_lot::Mutex;
use serde::Deserialize;
use serde::Serialize;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

#[derive(Default, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitsConfig {
    pub upload_bps: Option<NonZeroU32>,
    pub download_bps: Option<NonZeroU32>,
}

/// A limit on bytes per second: a bucket that fills at the limit's rate, out of which every
/// block sent or asked for is paid.
///
/// (This is not the published crate's limiter. That one could not let through a block larger
/// than a second's worth of the limit, so a limit under 16 KiB/s stopped a torrent instead of
/// slowing it; and it started a full bucket on every change of the limit, so a limit changed
/// often, as one divided between torrents is, let through twice what it said.)
struct Limit {
    /// 0 for no limit.
    bps: AtomicU32,
    bucket: Mutex<Bucket>,
}

struct Bucket {
    bytes: f64,
    filled_at: Instant,
}

/// Nobody waits longer than this without looking at the limit again: it may have been raised
/// or lifted meanwhile.
const LONGEST_WAIT: Duration = Duration::from_millis(250);

impl Limit {
    fn new(bps: Option<NonZeroU32>) -> Self {
        Self {
            bps: AtomicU32::new(bps.map(|v| v.get()).unwrap_or(0)),
            bucket: Mutex::new(Bucket {
                bytes: 0.,
                filled_at: Instant::now(),
            }),
        }
    }

    async fn acquire(&self, size: NonZeroU32) -> crate::Result<()> {
        let size = f64::from(size.get());
        loop {
            let rate = f64::from(self.bps.load(Ordering::Relaxed));
            if rate == 0. {
                return Ok(());
            }
            let wait = {
                let mut bucket = self.bucket.lock();
                let now = Instant::now();
                // The bucket holds a second's worth, and never less than what is asked for.
                let room = rate.max(size);
                bucket.bytes = (bucket.bytes
                    + now.duration_since(bucket.filled_at).as_secs_f64() * rate)
                    .min(room);
                bucket.filled_at = now;
                if bucket.bytes >= size {
                    bucket.bytes -= size;
                    return Ok(());
                }
                Duration::from_secs_f64((size - bucket.bytes) / rate)
            };
            tokio::time::sleep(wait.clamp(Duration::from_millis(1), LONGEST_WAIT)).await;
        }
    }

    fn set(&self, limit: Option<NonZeroU32>) {
        // What is in the bucket stays: a new limit is a new rate of filling, not a new start.
        self.bps
            .store(limit.map(|v| v.get()).unwrap_or(0), Ordering::Relaxed);
    }

    fn get(&self) -> Option<NonZeroU32> {
        NonZeroU32::new(self.bps.load(Ordering::Relaxed))
    }
}

pub struct Limits {
    down: Limit,
    up: Limit,
}

impl Limits {
    pub fn new(config: LimitsConfig) -> Self {
        Self {
            down: Limit::new(config.download_bps),
            up: Limit::new(config.upload_bps),
        }
    }

    pub async fn prepare_for_upload(&self, len: NonZeroU32) -> crate::Result<()> {
        self.up.acquire(len).await
    }

    pub async fn prepare_for_download(&self, len: NonZeroU32) -> crate::Result<()> {
        self.down.acquire(len).await
    }

    pub fn set_upload_bps(&self, bps: Option<NonZeroU32>) {
        self.up.set(bps);
    }

    pub fn set_download_bps(&self, bps: Option<NonZeroU32>) {
        self.down.set(bps);
    }

    pub fn get_upload_bps(&self) -> Option<NonZeroU32> {
        self.up.get()
    }

    pub fn get_download_bps(&self) -> Option<NonZeroU32> {
        self.down.get()
    }

    pub fn get_config(&self) -> LimitsConfig {
        LimitsConfig {
            upload_bps: self.get_upload_bps(),
            download_bps: self.get_download_bps(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const BLOCK: NonZeroU32 = NonZeroU32::new(16 * 1024).unwrap();

    fn limits(down: u32) -> Limits {
        Limits::new(LimitsConfig {
            download_bps: NonZeroU32::new(down),
            upload_bps: None,
        })
    }

    #[tokio::test]
    async fn no_limit_is_no_wait() {
        let limits = limits(0);
        let start = Instant::now();
        for _ in 0..10_000 {
            limits.prepare_for_download(BLOCK).await.unwrap();
        }
        assert!(start.elapsed() < Duration::from_millis(200));
    }

    /// 160 KiB/s, ten blocks a second: thirteen blocks are paid for in 1.3 s, give or take
    /// what the machine was busy with.
    #[tokio::test]
    async fn the_rate_is_the_limit() {
        let limits = limits(160 * 1024);
        let start = Instant::now();
        for _ in 0..13 {
            limits.prepare_for_download(BLOCK).await.unwrap();
        }
        let took = start.elapsed().as_secs_f64();
        assert!((1.2..1.9).contains(&took), "{took} s");
    }

    /// The published limiter answered this with an error, and the peer was dropped.
    #[tokio::test]
    async fn a_limit_smaller_than_a_block() {
        let limits = limits(64 * 1024);
        limits.down.set(NonZeroU32::new(8 * 1024));
        let start = Instant::now();
        limits
            .prepare_for_download(NonZeroU32::new(4 * 1024).unwrap())
            .await
            .unwrap();
        limits.down.set(NonZeroU32::new(32 * 1024));
        limits.prepare_for_download(BLOCK).await.unwrap();
        let took = start.elapsed().as_secs_f64();
        // 20 KiB in all, at 8 KiB/s and then 32: more than a block's worth of the faster
        // rate, far less than the 2.5 s the slower one would take.
        assert!((0.4..1.6).contains(&took), "{took} s");
    }

    #[tokio::test]
    async fn a_lifted_limit_lets_those_waiting_go() {
        let limits = Arc::new(limits(1024));
        let waiting = {
            let limits = limits.clone();
            tokio::spawn(async move { limits.prepare_for_download(BLOCK).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        limits.set_download_bps(None);
        tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("still waiting on a limit that is gone")
            .unwrap()
            .unwrap();
    }

    /// Many peers of one torrent share its limit; none of them is left out.
    #[tokio::test]
    async fn everyone_gets_a_turn() {
        let limits = Arc::new(limits(320 * 1024));
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let limits = limits.clone();
            tasks.push(tokio::spawn(async move {
                for _ in 0..3 {
                    limits.prepare_for_download(BLOCK).await.unwrap();
                }
            }));
        }
        let start = Instant::now();
        for t in tasks {
            tokio::time::timeout(Duration::from_secs(5), t)
                .await
                .expect("a waiter was starved")
                .unwrap();
        }
        // 24 blocks at 20 a second.
        let took = start.elapsed().as_secs_f64();
        assert!((1.0..2.2).contains(&took), "{took} s");
    }
}
