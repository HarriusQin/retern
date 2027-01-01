//! Live connections do not poll the network monitor. An outage owns its
//! timer, OS subscription, and manual wake handle for this attempt series.
use super::*;
use tokio::sync::Notify;
#[path = "network.rs"]
mod network;

const BASE: u64 = 500;
struct Backoff {
    delay: u64,
    budget: Option<Duration>,
}
impl Backoff {
    fn new(ttl: Option<u32>) -> Self {
        // The server may observe the disconnect one QUIC idle timeout
        // after us. Legacy peers do not communicate a retention bound.
        let budget = ttl
            .filter(|n| *n != 0)
            .map(|n| Duration::from_secs(u64::from(n)) + IDLE_TIMEOUT);
        Self {
            delay: BASE,
            budget,
        }
    }
    fn reset(&mut self) {
        self.delay = BASE;
    }
    fn remaining(&self, elapsed: Duration) -> Result<Duration> {
        let left = self.budget.unwrap_or(Duration::MAX).saturating_sub(elapsed);
        ensure!(
            !left.is_zero(),
            "remote retention window elapsed; session record retained"
        );
        Ok(left)
    }
    fn next(&mut self, elapsed: Duration, entropy: u8) -> Result<Duration> {
        let cap = self.remaining(elapsed)?;
        let jitter = u64::from(entropy) * self.delay / 1024;
        let wait = Duration::from_millis(self.delay + jitter);
        self.delay = (self.delay * 2).min(24000);
        Ok(wait.min(cap))
    }
}

pub(super) struct Recovery {
    policy: Backoff,
    since: Instant,
    started: Option<Duration>,
    wake: Arc<Notify>,
    changes: Option<network::Changes>,
}
impl Recovery {
    pub fn new(ttl: Option<u32>, wake: Arc<Notify>) -> Self {
        Self {
            policy: Backoff::new(ttl),
            since: Instant::now(),
            started: network::continuous(),
            wake,
            changes: network::Changes::open().ok(),
        }
    }
    fn elapsed(&self) -> Duration {
        // Include sleep without trusting user-adjustable wall time.
        self.started.zip(network::continuous()).map_or_else(
            || self.since.elapsed(),
            |(start, now)| now.saturating_sub(start),
        )
    }
    async fn changed(&mut self) {
        loop {
            let changed = async {
                match &self.changes {
                    Some(c) => c.changed().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _=self.wake.notified()=>break,
                event=changed=>match event {
                    Err(_)=>self.changes=None,
                    Ok(())=>{
                        // Coalesce a route/address burst, without extending
                        // the existing deadline or trusting its contents.
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        break;
                    }
                },
            }
        }
        self.policy.reset();
    }
    pub async fn dial(
        &mut self,
        ep: &quinn::Endpoint,
        addr: SocketAddr,
    ) -> Result<quinn::Connection> {
        // While TLS is still pending we can replace a stale dial. Never
        // cancel the subsequent credential rotation on a route hint.
        tokio::select! {
            biased;
            result=ep.connect(addr,"tern.invalid")?=>return Ok(result?),
            _=self.changed()=>{}
        }
        Ok(ep.connect(addr, "tern.invalid")?.await?)
    }
    pub async fn wait(&mut self) -> Result<()> {
        let delay = self.policy.next(self.elapsed(), random::<1>()?[0])?;
        tokio::select! {
            _=tokio::time::sleep(delay)=>{},
            _=self.changed()=>{},
        }
        self.policy.remaining(self.elapsed())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn active_session_outlives_five_minutes_but_honors_remote_retention() {
        let mut policy = Backoff::new(Some(86400));
        assert!(policy.next(Duration::from_secs(361), 0).is_ok());
        assert!(policy.next(Duration::from_secs(18 * 3600), 0).is_ok());
        assert!(policy.next(Duration::from_secs(86409), 0).is_err());
        for ttl in [None, Some(0)] {
            let mut policy = Backoff::new(ttl);
            for _ in 0..100 {
                let d = policy.next(Duration::from_secs(99 * 86400), 255).unwrap();
                assert!(d >= Duration::from_millis(500) && d <= Duration::from_secs(30));
            }
        }
    }
    #[test]
    fn expiry_limits_backoff_and_wake_resets_it() {
        let mut p = Backoff::new(Some(30));
        for _ in 0..9 {
            p.next(Duration::ZERO, 0).unwrap();
        }
        assert!(p.next(Duration::from_secs(37), 255).unwrap() <= Duration::from_secs(1));
        p.reset();
        assert_eq!(
            p.next(Duration::ZERO, 0).unwrap(),
            Duration::from_millis(500)
        );
    }
    #[tokio::test]
    async fn explicit_migration_interrupts_sleep_and_resets_backoff() {
        let notify = Arc::new(tokio::sync::Notify::new());
        let mut retry = Recovery::new(Some(86400), notify.clone());
        retry.policy.delay = 24000;
        notify.notify_one();
        timeout(Duration::from_secs(1), retry.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retry.policy.delay, 500);
    }
    #[test]
    fn transient_routing_failure_is_retryable_but_identity_failure_is_not() {
        for kind in [
            std::io::ErrorKind::NetworkUnreachable,
            std::io::ErrorKind::HostUnreachable,
            std::io::ErrorKind::AddrNotAvailable,
        ] {
            assert!(frontend::interrupted(&std::io::Error::from(kind).into()));
        }
        assert!(!frontend::interrupted(&anyhow::anyhow!(
            "session denied or expired"
        )));
        assert!(!frontend::interrupted(
            &std::io::Error::from(std::io::ErrorKind::PermissionDenied).into()
        ));
    }
}
