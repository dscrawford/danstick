//! An evdev pad's force feedback on its own thread (danstick#64): the read loop
//! only posts each effect's newest data and play, applied at most once per `gap`.

use std::collections::BTreeMap;
use std::io;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use evdev::{EventType, FFEffect, FFEffectData, InputEvent};

/// Something that takes effects: a pad's evdev node, or a test's stand-in.
pub trait Motors: Send + 'static {
    type Effect: Made;
    fn make(&mut self, data: FFEffectData) -> io::Result<Self::Effect>;
    /// A gain or autocentre setting.
    fn set(&mut self, code: u16, value: i32) -> io::Result<()>;
}

/// An effect on the pad; dropping it erases it there.
pub trait Made {
    fn update(&mut self, data: FFEffectData) -> io::Result<()>;
    fn play(&mut self, count: i32) -> io::Result<()>;
}

impl Motors for evdev::Device {
    type Effect = FFEffect;

    fn make(&mut self, data: FFEffectData) -> io::Result<FFEffect> {
        self.upload_ff_effect(data)
    }

    fn set(&mut self, code: u16, value: i32) -> io::Result<()> {
        self.send_events(&[InputEvent::new(EventType::FORCEFEEDBACK.0, code, value)])
    }
}

impl Made for FFEffect {
    fn update(&mut self, data: FFEffectData) -> io::Result<()> {
        FFEffect::update(self, data)
    }

    fn play(&mut self, count: i32) -> io::Result<()> {
        FFEffect::play(self, count)
    }
}

/// The kernel's answer to an upload once every one of the device's effect slots is taken.
pub fn no_room(error: &io::Error) -> bool {
    error.raw_os_error() == Some(rustix::io::Errno::NOSPC.raw_os_error())
}

#[derive(Default)]
struct Wanted {
    data: Option<FFEffectData>,
    play: Option<i32>,
    erase: bool,
}

#[derive(Default)]
struct Mailbox {
    effects: BTreeMap<i16, Wanted>,
    settings: BTreeMap<u16, i32>,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    mailbox: Mutex<Mailbox>,
    ready: Condvar,
    /// How many of the game's effects are on the pad right now.
    on_source: AtomicUsize,
    replaced: AtomicU64,
    batches: AtomicU64,
}

/// How long letting go of a pad waits on its last stop and erases.
const LET_GO: Duration = Duration::from_millis(100);

/// A thread that gives a pad the newest of what a game asked of its clone.
pub struct Writer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    /// Disconnected when the thread ends.
    ended: mpsc::Receiver<()>,
}

impl Writer {
    /// `open` runs on the new thread and yields the pad; a failure ends the thread.
    pub fn spawn<M: Motors>(
        name: &str,
        gap: Duration,
        open: impl FnOnce() -> io::Result<M> + Send + 'static,
    ) -> io::Result<Writer> {
        let shared: Arc<Shared> = Arc::default();
        let theirs = Arc::clone(&shared);
        let label = name.to_owned();
        let (ending, ended) = mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name(format!("pad ff {name}"))
            .spawn(move || {
                let _ending = ending;
                match open() {
                    Ok(motors) => run(&theirs, motors, gap, &label),
                    Err(error) => log::debug!("{label}: no force feedback writer: {error}"),
                }
            })?;
        Ok(Writer {
            shared,
            thread: Some(thread),
            ended,
        })
    }

    fn post(&self, change: impl FnOnce(&mut Mailbox) -> bool) {
        let replaced = {
            let mut mailbox = self
                .shared
                .mailbox
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            change(&mut mailbox)
        };
        if replaced {
            self.shared.replaced.fetch_add(1, Ordering::Relaxed);
        }
        self.shared.ready.notify_one();
    }

    /// Keep or update an effect on the pad. Never waits on the device.
    pub fn load(&self, id: i16, data: FFEffectData) {
        self.post(|mailbox| {
            let wanted = mailbox.effects.entry(id).or_default();
            wanted.erase = false;
            wanted.data.replace(data).is_some()
        });
    }

    /// Start (`count` times) or stop (0) an effect, as `data` describes it now.
    pub fn play(&self, id: i16, data: FFEffectData, count: i32) {
        self.post(|mailbox| {
            let wanted = mailbox.effects.entry(id).or_default();
            wanted.erase = false;
            wanted.data = Some(data);
            wanted.play.replace(count).is_some()
        });
    }

    pub fn erase(&self, id: i16) {
        self.post(|mailbox| {
            mailbox.effects.insert(
                id,
                Wanted {
                    erase: true,
                    ..Wanted::default()
                },
            );
            false
        });
    }

    /// Stop each of `ids`, whatever was about to play.
    pub fn stop(&self, ids: impl IntoIterator<Item = i16>) {
        self.post(|mailbox| {
            for id in ids {
                mailbox.effects.entry(id).or_default().play = Some(0);
            }
            false
        });
    }

    pub fn set(&self, code: u16, value: i32) {
        self.post(|mailbox| mailbox.settings.insert(code, value).is_some());
    }

    pub fn on_source(&self) -> usize {
        self.shared.on_source.load(Ordering::Relaxed)
    }

    /// Requests a newer one replaced before the pad was given them.
    pub fn replaced(&self) -> u64 {
        self.shared.replaced.load(Ordering::Relaxed)
    }

    /// Batches applied to the pad so far.
    pub fn batches(&self) -> u64 {
        self.shared.batches.load(Ordering::Relaxed)
    }
}

fn run<M: Motors>(shared: &Shared, mut motors: M, gap: Duration, label: &str) {
    let mut known: BTreeMap<i16, FFEffectData> = BTreeMap::new();
    let mut made: BTreeMap<i16, M::Effect> = BTreeMap::new();
    loop {
        let (effects, settings) = {
            let mut mailbox = shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if !mailbox.effects.is_empty() || !mailbox.settings.is_empty() {
                    break (
                        std::mem::take(&mut mailbox.effects),
                        std::mem::take(&mut mailbox.settings),
                    );
                }
                if mailbox.closed {
                    return;
                }
                mailbox = shared
                    .ready
                    .wait(mailbox)
                    .unwrap_or_else(|e| e.into_inner());
            }
        };
        for (code, value) in settings {
            if let Err(error) = motors.set(code, value) {
                log::debug!("{label}: ff setting {code:#x} not taken: {error}");
            }
        }
        for (id, wanted) in effects {
            apply(&mut motors, &mut known, &mut made, id, wanted, label);
        }
        shared.on_source.store(made.len(), Ordering::Relaxed);
        shared.batches.fetch_add(1, Ordering::Relaxed);
        // The gap, cut short by a close: the pad's last word still goes out, without a wait.
        let mailbox = shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        drop(
            shared
                .ready
                .wait_timeout_while(mailbox, gap, |mailbox| !mailbox.closed)
                .unwrap_or_else(|e| e.into_inner()),
        );
    }
}

fn apply<M: Motors>(
    motors: &mut M,
    known: &mut BTreeMap<i16, FFEffectData>,
    made: &mut BTreeMap<i16, M::Effect>,
    id: i16,
    wanted: Wanted,
    label: &str,
) {
    if wanted.erase {
        known.remove(&id);
        made.remove(&id);
        return;
    }
    if let Some(data) = wanted.data {
        let changed = known.insert(id, data) != Some(data);
        if let Some(effect) = made.get_mut(&id) {
            // Updated in place: a fresh upload would stop it mid-play, and fail on a
            // pad with room for one effect while the old one still holds it.
            if changed {
                if let Err(error) = effect.update(data) {
                    log::debug!("{label}: effect {id} not updated: {error}");
                }
            }
        } else if wanted.play.is_none() {
            match motors.make(data) {
                Ok(effect) => {
                    made.insert(id, effect);
                }
                // Fewer slots on the pad than the clone advertises: made at its play instead.
                Err(error) if no_room(&error) => {}
                Err(error) => log::debug!("{label}: effect {id} not made: {error}"),
            }
        }
    }
    let Some(count) = wanted.play else {
        return;
    };
    if !made.contains_key(&id) {
        let Some(data) = known.get(&id).copied() else {
            return;
        };
        if count == 0 {
            return;
        }
        let effect = match motors.make(data) {
            Err(error) if no_room(&error) => {
                // The pad is full: the effect being played takes the others' slots.
                made.clear();
                motors.make(data)
            }
            other => other,
        };
        match effect {
            Ok(effect) => {
                made.insert(id, effect);
            }
            Err(error) => {
                log::debug!("{label}: effect {id} could not be made again: {error}");
                return;
            }
        }
    }
    if let Some(effect) = made.get_mut(&id) {
        if let Err(error) = effect.play(count) {
            log::debug!("{label}: rumble write failed: {error}");
        }
    }
}

impl Drop for Writer {
    /// Has what is still waiting applied (a stop reaches the pad) and every effect let go,
    /// waiting at most `LET_GO`: a pad that stopped answering never holds up its caller.
    fn drop(&mut self) {
        self.shared
            .mailbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed = true;
        self.shared.ready.notify_one();
        let Some(thread) = self.thread.take() else {
            return;
        };
        match self.ended.recv_timeout(LET_GO) {
            Err(mpsc::RecvTimeoutError::Timeout) => {
                log::warn!("a pad's force feedback is still being written; left to finish alone");
            }
            _ => {
                let _ = thread.join();
            }
        }
    }
}

impl std::fmt::Debug for Writer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ff_out::Writer")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[derive(Debug, PartialEq, Clone, Copy)]
    enum Did {
        Made(u16),
        Updated(u16),
        Played(u16, i32),
        Erased(u16),
        Set(u16, i32),
    }

    /// A pad whose every call takes `slow`, with room for `room` effects.
    struct Fake {
        slow: Duration,
        room: usize,
        live: Arc<AtomicUsize>,
        did: mpsc::Sender<(Did, Instant)>,
    }

    struct FakeEffect {
        strong: u16,
        slow: Duration,
        live: Arc<AtomicUsize>,
        did: mpsc::Sender<(Did, Instant)>,
    }

    fn strong(data: &FFEffectData) -> u16 {
        match data.kind {
            evdev::FFEffectKind::Rumble {
                strong_magnitude, ..
            } => strong_magnitude,
            _ => 0,
        }
    }

    impl Motors for Fake {
        type Effect = FakeEffect;

        fn make(&mut self, data: FFEffectData) -> io::Result<FakeEffect> {
            std::thread::sleep(self.slow);
            if self.live.load(Ordering::SeqCst) >= self.room {
                return Err(io::Error::from_raw_os_error(
                    rustix::io::Errno::NOSPC.raw_os_error(),
                ));
            }
            self.live.fetch_add(1, Ordering::SeqCst);
            let _ = self.did.send((Did::Made(strong(&data)), Instant::now()));
            Ok(FakeEffect {
                strong: strong(&data),
                slow: self.slow,
                live: Arc::clone(&self.live),
                did: self.did.clone(),
            })
        }

        fn set(&mut self, code: u16, value: i32) -> io::Result<()> {
            let _ = self.did.send((Did::Set(code, value), Instant::now()));
            Ok(())
        }
    }

    impl Made for FakeEffect {
        fn update(&mut self, data: FFEffectData) -> io::Result<()> {
            std::thread::sleep(self.slow);
            self.strong = strong(&data);
            let _ = self.did.send((Did::Updated(self.strong), Instant::now()));
            Ok(())
        }

        fn play(&mut self, count: i32) -> io::Result<()> {
            std::thread::sleep(self.slow);
            let _ = self
                .did
                .send((Did::Played(self.strong, count), Instant::now()));
            Ok(())
        }
    }

    impl Drop for FakeEffect {
        fn drop(&mut self) {
            self.live.fetch_sub(1, Ordering::SeqCst);
            let _ = self.did.send((Did::Erased(self.strong), Instant::now()));
        }
    }

    fn rumble(strong: u16) -> FFEffectData {
        FFEffectData {
            direction: 0,
            trigger: evdev::FFTrigger::default(),
            replay: evdev::FFReplay {
                length: 1000,
                delay: 0,
            },
            kind: evdev::FFEffectKind::Rumble {
                strong_magnitude: strong,
                weak_magnitude: 0,
            },
        }
    }

    const GAP: Duration = Duration::from_millis(20);

    fn pad(slow_ms: u64, room: usize) -> (Writer, mpsc::Receiver<(Did, Instant)>) {
        let (did, seen) = mpsc::channel();
        let fake = Fake {
            slow: Duration::from_millis(slow_ms),
            room,
            live: Arc::default(),
            did,
        };
        (
            Writer::spawn("test", GAP, move || Ok(fake)).expect("spawn"),
            seen,
        )
    }

    fn all(seen: &mpsc::Receiver<(Did, Instant)>) -> Vec<Did> {
        seen.try_iter().map(|(did, _)| did).collect()
    }

    #[test]
    fn a_game_updating_its_effect_every_millisecond_never_waits_on_the_pad() {
        let (writer, seen) = pad(8, 16);
        let start = Instant::now();
        for level in 1..=300u16 {
            writer.play(0, rumble(level), 1);
            std::thread::sleep(Duration::from_millis(1));
        }
        let waited = start.elapsed().saturating_sub(Duration::from_millis(300));
        assert!(
            waited < Duration::from_millis(150),
            "the read loop waited {waited:?}"
        );
        let batches = writer.batches();
        assert!(writer.replaced() > 200, "{} replaced", writer.replaced());
        drop(writer);
        let did: Vec<(Did, Instant)> = seen.try_iter().collect();
        let plays: Vec<&(Did, Instant)> = did
            .iter()
            .filter(|(what, _)| matches!(what, Did::Played(..)))
            .collect();
        assert_eq!(
            plays.last().map(|(what, _)| *what),
            Some(Did::Played(300, 1)),
            "the last level reaches the pad"
        );
        assert!(batches <= 300 / 20 + 2, "{batches} batches in 300 ms");
        for pair in plays.windows(2) {
            assert!(pair[1].1 - pair[0].1 >= GAP, "two plays inside the gap");
        }
    }

    #[test]
    fn an_effect_is_made_once_and_updated_in_place_only_when_it_changes() {
        let (writer, seen) = pad(0, 16);
        writer.load(3, rumble(100));
        std::thread::sleep(Duration::from_millis(40));
        writer.play(3, rumble(100), 1);
        std::thread::sleep(Duration::from_millis(40));
        writer.play(3, rumble(200), 1);
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(writer.on_source(), 1);
        assert_eq!(
            all(&seen),
            [
                Did::Made(100),
                Did::Played(100, 1),
                Did::Updated(200),
                Did::Played(200, 1)
            ]
        );
        assert_eq!(writer.replaced(), 0);
    }

    #[test]
    fn a_full_pad_gives_the_effect_being_played_the_others_slots() {
        let (writer, seen) = pad(0, 1);
        writer.load(0, rumble(10));
        writer.load(1, rumble(20));
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(
            writer.on_source(),
            1,
            "one fits; the other waits for its play"
        );
        writer.play(1, rumble(20), 1);
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(
            all(&seen),
            [
                Did::Made(10),
                Did::Erased(10),
                Did::Made(20),
                Did::Played(20, 1)
            ]
        );
    }

    #[test]
    fn a_stop_posted_just_before_the_pad_is_let_go_still_goes_out_and_nothing_stays() {
        let (writer, seen) = pad(5, 16);
        writer.play(0, rumble(900), 1);
        std::thread::sleep(Duration::from_millis(30));
        writer.stop([0]);
        let start = Instant::now();
        drop(writer);
        assert!(
            start.elapsed() < Duration::from_millis(15),
            "letting go waited out the gap"
        );
        let did = all(&seen);
        assert_eq!(
            &did[did.len() - 2..],
            [Did::Played(900, 0), Did::Erased(900)]
        );
    }

    #[test]
    fn an_erase_takes_the_effect_off_the_pad_and_a_setting_is_passed_on() {
        let (writer, seen) = pad(0, 16);
        writer.load(0, rumble(5));
        writer.set(0x60, 0x8000);
        std::thread::sleep(Duration::from_millis(40));
        writer.erase(0);
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(writer.on_source(), 0);
        assert_eq!(
            all(&seen),
            [Did::Set(0x60, 0x8000), Did::Made(5), Did::Erased(5)]
        );
    }

    #[test]
    fn a_pad_that_stopped_answering_never_holds_up_letting_it_go() {
        let (writer, _seen) = pad(5000, 16);
        writer.play(0, rumble(1), 1);
        std::thread::sleep(Duration::from_millis(20));
        let start = Instant::now();
        drop(writer);
        assert!(start.elapsed() < LET_GO * 2, "waited {:?}", start.elapsed());
    }

    #[test]
    fn a_pad_that_cannot_be_opened_ends_the_thread_and_posts_go_nowhere() {
        let writer = Writer::spawn::<Fake>("test", GAP, || {
            Err(io::Error::from(io::ErrorKind::NotFound))
        })
        .expect("spawn");
        writer.play(0, rumble(1), 1);
        drop(writer);
    }
}
