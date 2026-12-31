//! A pad's output on its own thread, apart from its input (danstick#62).
//!
//! A hidraw write waits for the device whatever O_NONBLOCK says, so the read
//! loop only posts: one slot holds the newest motor levels, written at most
//! once per `gap`, beside a periodic chore (lizard mode refused).

use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Mailbox {
    next: Option<(u16, u16)>,
    /// Levels a newer one replaced before they were written.
    replaced: u64,
    chore_now: bool,
    closed: bool,
}

type Shared = Arc<(Mutex<Mailbox>, Condvar)>;
type Chore = Box<dyn FnMut() -> io::Result<()> + Send>;

/// A thread that writes the newest motor levels it was given, no faster than `gap`.
pub struct Writer {
    shared: Shared,
    thread: Option<JoinHandle<()>>,
}

impl Writer {
    pub fn spawn<F>(name: &str, gap: Duration, write: F) -> io::Result<Self>
    where
        F: FnMut(u16, u16) -> io::Result<()> + Send + 'static,
    {
        Self::spawn_with_chore(name, gap, write, None)
    }

    /// As `spawn`, and `chore.1` runs at once and then every `chore.0`, between writes.
    pub fn spawn_with_chore<F>(
        name: &str,
        gap: Duration,
        mut write: F,
        mut chore: Option<(Duration, Chore)>,
    ) -> io::Result<Self>
    where
        F: FnMut(u16, u16) -> io::Result<()> + Send + 'static,
    {
        let shared: Shared = Arc::default();
        let theirs = Arc::clone(&shared);
        let label = name.to_owned();
        let thread = std::thread::Builder::new()
            .name(format!("pad out {name}"))
            .spawn(move || {
                let (lock, ready) = &*theirs;
                let mut chore_due = Instant::now();
                loop {
                    let (motors, run_chore) = {
                        let mut mailbox = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            let chore_now = chore.is_some()
                                && (mailbox.chore_now || Instant::now() >= chore_due);
                            if mailbox.next.is_some() || chore_now {
                                mailbox.chore_now = false;
                                break (mailbox.next.take(), chore_now);
                            }
                            if mailbox.closed {
                                return;
                            }
                            mailbox = match chore {
                                Some(_) => {
                                    let wait = chore_due.saturating_duration_since(Instant::now());
                                    ready
                                        .wait_timeout(mailbox, wait)
                                        .unwrap_or_else(|e| e.into_inner())
                                        .0
                                }
                                None => ready.wait(mailbox).unwrap_or_else(|e| e.into_inner()),
                            };
                        }
                    };
                    if run_chore {
                        if let Some((every, chore)) = chore.as_mut() {
                            if let Err(error) = chore() {
                                log::debug!("{label}: periodic report not sent: {error}");
                            }
                            chore_due = Instant::now() + *every;
                        }
                    }
                    if let Some((low, high)) = motors {
                        if let Err(error) = write(low, high) {
                            log::debug!("{label}: rumble report not sent: {error}");
                        }
                        std::thread::sleep(gap);
                    }
                }
            })?;
        Ok(Writer {
            shared,
            thread: Some(thread),
        })
    }

    /// Hand over the levels to send next, replacing any not yet sent. Never waits on the device.
    pub fn post(&self, low: u16, high: u16) {
        let (lock, ready) = &*self.shared;
        {
            let mut mailbox = lock.lock().unwrap_or_else(|e| e.into_inner());
            if mailbox.next.replace((low, high)).is_some() {
                mailbox.replaced += 1;
            }
        }
        ready.notify_one();
    }

    /// Levels a newer one replaced before the pad was written (danstick#64).
    pub fn replaced(&self) -> u64 {
        let (lock, _) = &*self.shared;
        lock.lock().unwrap_or_else(|e| e.into_inner()).replaced
    }

    /// Run the chore now rather than when it is next due (a pad that has just paired).
    pub fn chore_now(&self) {
        let (lock, ready) = &*self.shared;
        lock.lock().unwrap_or_else(|e| e.into_inner()).chore_now = true;
        ready.notify_one();
    }
}

impl Drop for Writer {
    /// Sends what is still waiting (a pad let go of is told to stop) before the thread ends.
    fn drop(&mut self) {
        let (lock, ready) = &*self.shared;
        lock.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
        ready.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl std::fmt::Debug for Writer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("rumble_out::Writer")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    /// A device that takes 30 ms over every report, as a busy wireless link can.
    type Seen = mpsc::Receiver<((u16, u16), Instant)>;

    fn slow_device() -> (Writer, Seen) {
        let (sent, seen) = mpsc::channel();
        let writer = Writer::spawn("test", Duration::from_millis(20), move |low, high| {
            std::thread::sleep(Duration::from_millis(30));
            let _ = sent.send(((low, high), Instant::now()));
            Ok(())
        })
        .expect("spawn");
        (writer, seen)
    }

    #[test]
    fn a_game_rumbling_every_millisecond_never_waits_on_the_device() {
        let (writer, _seen) = slow_device();
        let start = Instant::now();
        for level in 0..300u16 {
            writer.post(level, level);
            std::thread::sleep(Duration::from_millis(1));
        }
        let waited = start.elapsed() - Duration::from_millis(300);
        // Synchronous, 300 reports at 30 ms each would have held the loop for 9 s.
        assert!(
            waited < Duration::from_millis(200),
            "the input thread waited {waited:?}"
        );
    }

    #[test]
    fn only_the_newest_level_is_sent_and_no_faster_than_the_gap() {
        let (writer, seen) = slow_device();
        for level in 1..=300u16 {
            writer.post(level, 0);
            std::thread::sleep(Duration::from_millis(1));
        }
        let replaced = writer.replaced();
        drop(writer);
        let sent: Vec<_> = seen.try_iter().collect();
        assert!(replaced > 200, "{replaced} replaced, of 300 posted");
        assert_eq!(
            sent.last().map(|s| s.0),
            Some((300, 0)),
            "the last level reaches the pad"
        );
        assert!(
            sent.len() <= 300 / 50 + 2,
            "{} writes for 300 changes",
            sent.len()
        );
        for pair in sent.windows(2) {
            assert!(pair[1].1 - pair[0].1 >= Duration::from_millis(20));
        }
    }

    #[test]
    fn a_stop_posted_just_before_the_pad_is_let_go_still_goes_out() {
        let (writer, seen) = slow_device();
        writer.post(0xFFFF, 0xFFFF);
        writer.post(0, 0);
        drop(writer);
        assert_eq!(seen.try_iter().last().map(|s| s.0), Some((0, 0)));
    }

    #[test]
    fn the_chore_runs_at_once_and_on_its_period_without_any_rumble() {
        let (ran, runs) = mpsc::channel();
        let writer = Writer::spawn_with_chore(
            "test",
            Duration::from_millis(20),
            |_, _| Ok(()),
            Some((
                Duration::from_millis(50),
                Box::new(move || {
                    let _ = ran.send(Instant::now());
                    Ok(())
                }),
            )),
        )
        .expect("spawn");
        std::thread::sleep(Duration::from_millis(175));
        writer.chore_now();
        std::thread::sleep(Duration::from_millis(10));
        drop(writer);
        let count = runs.try_iter().count();
        assert!(
            (4..=6).contains(&count),
            "{count} runs: at once, every 50 ms, and when asked"
        );
    }
}
