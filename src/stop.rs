//! The stop signals of a long run (issue 177): SIGINT (Ctrl-C) and SIGTERM, the signal
//! systemd's `stop` and a plain `kill` send. Both ask the run to stop cleanly; before this,
//! only SIGINT did, and a SIGTERM killed the process on the spot (for `state1-follow` that
//! costs a full redb repair at the next start).

/// SIGINT and SIGTERM as one stream; elsewhere than unix, Ctrl-C only.
pub struct StopSignals {
    #[cfg(unix)]
    int: tokio::signal::unix::Signal,
    #[cfg(unix)]
    term: tokio::signal::unix::Signal,
}

impl StopSignals {
    /// Installs the handlers. From then on neither signal ends the process by itself.
    pub fn new() -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Self {
                int: signal(SignalKind::interrupt())?,
                term: signal(SignalKind::terminate())?,
            })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }

    /// Waits for the next SIGINT or SIGTERM; `false` once no more can come.
    pub async fn next(&mut self) -> bool {
        #[cfg(unix)]
        {
            tokio::select! {
                s = self.int.recv() => s.is_some(),
                s = self.term.recv() => s.is_some(),
            }
        }
        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await.is_ok()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sigterm_is_a_stop_signal() {
        let mut s = StopSignals::new().unwrap();
        // SAFETY: raise(3) on our own process; the handler above is installed, so the
        // signal is delivered to the stream instead of ending the test binary.
        unsafe extern "C" {
            fn raise(sig: i32) -> i32;
        }
        assert_eq!(unsafe { raise(15) }, 0);
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), s.next()).await;
        assert_eq!(got.ok(), Some(true));
    }
}
