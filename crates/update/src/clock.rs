use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

/// The time, as the updater and the watchdog see it.
#[async_trait]
pub trait Clock: Send + Sync {
    /// The time of day.
    fn now(&self) -> DateTime<Utc>;
    /// The time since some fixed point; it never jumps.
    fn mono(&self) -> Duration;
    async fn sleep(&self, d: Duration);
}

pub struct SystemClock;

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

#[async_trait]
impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
    fn mono(&self) -> Duration {
        START.elapsed()
    }
    async fn sleep(&self, d: Duration) {
        tokio::time::sleep(d).await
    }
}
