//! A question asked off the loop thread: the Triton liveness probe blocks for a USB transfer a slot.

use std::collections::BTreeSet;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};

/// The last answer to a slow question, and a thread that asks it again when told to.
#[derive(Debug)]
pub struct Probe {
    ask: SyncSender<()>,
    live: Arc<Mutex<BTreeSet<String>>>,
}

impl Probe {
    pub fn spawn(probe: impl Fn() -> BTreeSet<String> + Send + 'static) -> std::io::Result<Probe> {
        let (ask, asked) = sync_channel(1);
        let live = Arc::new(Mutex::new(BTreeSet::new()));
        let theirs = Arc::clone(&live);
        std::thread::Builder::new()
            .name("triton probe".to_owned())
            .spawn(move || {
                while asked.recv().is_ok() {
                    let found = probe();
                    *theirs.lock().unwrap_or_else(PoisonError::into_inner) = found;
                }
            })?;
        Ok(Probe { ask, live })
    }

    /// Have it asked again. Never waits: an ask while one is waiting is that ask.
    pub fn ask(&self) {
        let _ = self.ask.try_send(());
    }

    /// The last answer, empty until the first.
    pub fn live(&self) -> BTreeSet<String> {
        self.live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn forget(&self) {
        self.live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    const SLOW: Duration = Duration::from_millis(150);

    fn answered(probe: &Probe, want: usize) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if probe.live().len() == want {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn asking_and_reading_never_wait_for_a_slow_probe() {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        let probe = Probe::spawn(move || {
            count.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(SLOW);
            BTreeSet::from(["/dev/hidraw3".to_owned()])
        })
        .expect("a thread");

        let started = Instant::now();
        for _ in 0..50 {
            probe.ask();
            assert!(probe.live().is_empty(), "no answer before the probe ends");
        }
        assert!(
            started.elapsed() < SLOW / 3,
            "the loop waited for the probe"
        );

        assert!(answered(&probe, 1), "the answer never came");
        // Fifty asks while it was busy are at most one more probe, not fifty.
        std::thread::sleep(SLOW * 3);
        assert!(asked.load(Ordering::SeqCst) <= 2);

        probe.forget();
        assert!(probe.live().is_empty());
    }
}
