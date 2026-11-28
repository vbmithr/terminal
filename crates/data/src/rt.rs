//! Background tasks and timers, on tokio.

use std::future::Future;
use std::time::{Duration, Instant};

/// Run `fut` in the background.
pub fn spawn<F: Future<Output = ()> + Send + 'static>(fut: F) {
    tokio::spawn(fut);
}

/// Run CPU-bound work off the async workers; `None` if it panicked.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

pub async fn sleep(d: Duration) {
    tokio::time::sleep(d).await;
}

/// `fut` ran past its deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Elapsed;

impl std::fmt::Display for Elapsed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("deadline has elapsed")
    }
}

impl std::error::Error for Elapsed {}

/// Run `fut` for at most `d`.
pub async fn timeout<F: Future>(d: Duration, fut: F) -> Result<F::Output, Elapsed> {
    let (fut, deadline) = (std::pin::pin!(fut), std::pin::pin!(sleep(d)));
    match futures::future::select(fut, deadline).await {
        futures::future::Either::Left((out, _)) => Ok(out),
        futures::future::Either::Right(_) => Err(Elapsed),
    }
}

/// A periodic timer: the first tick completes at once, later ones every `period`. A late
/// tick fires immediately and the next one is a full period after it.
pub struct Interval {
    period: Duration,
    next: Instant,
}

pub fn interval(period: Duration) -> Interval {
    Interval { period, next: Instant::now() }
}

impl Interval {
    /// Wait for the next tick. Dropping the future part-way (in `select!`) loses nothing.
    pub async fn tick(&mut self) {
        let now = Instant::now();
        if self.next > now {
            sleep(self.next - now).await;
        }
        self.next = self.next.max(Instant::now()) + self.period;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn interval_spaces_ticks() {
        let mut iv = interval(Duration::from_millis(20));
        let t0 = Instant::now();
        iv.tick().await;
        assert!(t0.elapsed() < Duration::from_millis(15), "first tick is immediate");
        iv.tick().await;
        iv.tick().await;
        assert!(t0.elapsed() >= Duration::from_millis(40));
        assert_eq!(blocking(|| 6 * 7).await, Some(42));
    }

    #[tokio::test]
    async fn timeout_stops_at_the_deadline() {
        assert_eq!(timeout(Duration::from_secs(5), async { 7 }).await, Ok(7));
        let t0 = Instant::now();
        assert_eq!(timeout(Duration::from_millis(20), std::future::pending::<()>()).await, Err(Elapsed));
        assert!(t0.elapsed() >= Duration::from_millis(20));
    }
}
