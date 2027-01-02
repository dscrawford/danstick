//! What a clone's frames are written to and its force feedback read from.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use evdev::uinput::VirtualDevice;
use evdev::{EventSummary, FFEffectData, InputEvent, UInputCode};

#[cfg(feature = "bench")]
pub use sink::{Sink, RECORD_BYTES};

/// A clone's device: uinput, always, in a daemon.
#[derive(Debug)]
pub enum Output {
    Uinput(Uinput),
    /// Test and bench only: a pair of descriptors standing in for `/dev/uinput`.
    #[cfg(feature = "bench")]
    Sink(Sink),
}

/// What a game asked of a clone, its uploads and erases already answered.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Asked {
    Upload {
        id: i16,
        data: FFEffectData,
    },
    Erase {
        id: i16,
    },
    /// An `EV_FF` play, stop or gain.
    Event(InputEvent),
}

/// A uinput clone whose force feedback requests are answered on their own thread.
#[derive(Debug)]
pub struct Uinput {
    // Dropped first: the thread holds the device open until it is joined.
    answerer: Answerer,
    device: Arc<Mutex<VirtualDevice>>,
    writer: OwnedFd,
}

impl Output {
    /// A clone on `device`, its force feedback answered by a thread of its own.
    pub fn new(device: VirtualDevice) -> std::io::Result<Output> {
        let writer = device.as_fd().try_clone_to_owned()?;
        let device = Arc::new(Mutex::new(device));
        let answerer = Answerer::spawn(&device)?;
        Ok(Output::Uinput(Uinput {
            answerer,
            device,
            writer,
        }))
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Answer every request waiting on `device`, handing what was asked to `publish` first:
/// a game's call returns only once the loop can see what it asked. Whether anything was.
fn answer_waiting(
    device: &mut VirtualDevice,
    publish: impl FnOnce(&mut Vec<Asked>),
) -> std::io::Result<bool> {
    let events: Vec<InputEvent> = device.fetch_events()?.collect();
    let mut asked = Vec::with_capacity(events.len());
    let (mut uploads, mut erases) = (Vec::new(), Vec::new());
    for event in events {
        match event.destructure() {
            EventSummary::UInput(request, UInputCode::UI_FF_UPLOAD, _) => {
                if let Ok(mut upload) = device.process_ff_upload(request) {
                    asked.push(Asked::Upload {
                        id: upload.effect_id(),
                        data: upload.effect(),
                    });
                    upload.set_retval(0);
                    uploads.push(upload);
                }
            }
            EventSummary::UInput(request, UInputCode::UI_FF_ERASE, _) => {
                if let Ok(mut erase) = device.process_ff_erase(request) {
                    asked.push(Asked::Erase {
                        id: erase.effect_id() as i16,
                    });
                    erase.set_retval(0);
                    erases.push(erase);
                }
            }
            EventSummary::ForceFeedback(..) => asked.push(Asked::Event(event)),
            _ => {}
        }
    }
    let any = !asked.is_empty();
    if any {
        publish(&mut asked);
    }
    // Each game's ioctl returns as its answer is dropped.
    drop(uploads);
    drop(erases);
    Ok(any)
}

/// The thread answering one clone's uploads and erases, whatever the loop is doing.
#[derive(Debug)]
struct Answerer {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[derive(Debug)]
struct Shared {
    asked: Mutex<Vec<Asked>>,
    /// Readable while `asked` has something for the loop.
    wake: OwnedFd,
    stop: OwnedFd,
}

fn eventfd() -> std::io::Result<OwnedFd> {
    use rustix::event::EventfdFlags;
    Ok(rustix::event::eventfd(
        0,
        EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK,
    )?)
}

fn signal(fd: &OwnedFd) {
    let _ = rustix::io::write(fd, &1u64.to_ne_bytes());
}

impl Answerer {
    fn spawn(device: &Arc<Mutex<VirtualDevice>>) -> std::io::Result<Answerer> {
        let watch = locked(device).as_fd().try_clone_to_owned()?;
        rustix::fs::fcntl_setfl(
            &watch,
            rustix::fs::fcntl_getfl(&watch)? | rustix::fs::OFlags::NONBLOCK,
        )?;
        let shared = Arc::new(Shared {
            asked: Mutex::new(Vec::new()),
            wake: eventfd()?,
            stop: eventfd()?,
        });
        let thread = std::thread::Builder::new()
            .name("danstick-ff".into())
            .spawn({
                let shared = Arc::clone(&shared);
                let device = Arc::clone(device);
                move || answer(&device, &watch, &shared)
            })?;
        Ok(Answerer {
            shared,
            thread: Some(thread),
        })
    }

    fn take(&self, out: &mut Vec<Asked>) {
        let mut count = [0u8; 8];
        let _ = rustix::io::read(&self.shared.wake, &mut count);
        out.append(&mut locked(&self.shared.asked));
    }
}

impl Drop for Answerer {
    fn drop(&mut self) {
        signal(&self.shared.stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn answer(device: &Mutex<VirtualDevice>, watch: &OwnedFd, shared: &Shared) {
    use rustix::event::{PollFd, PollFlags};
    loop {
        let mut fds = [
            PollFd::new(watch, PollFlags::IN),
            PollFd::new(&shared.stop, PollFlags::IN),
        ];
        match rustix::event::poll(&mut fds, None) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(_) => return,
        }
        if !fds[1].revents().is_empty() {
            return;
        }
        let answered = answer_waiting(&mut locked(device), |asked| {
            locked(&shared.asked).append(asked);
        });
        match answered {
            // Woken only once the game has its answer: the loop must not take its CPU first.
            Ok(true) => signal(&shared.wake),
            Ok(false) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// The bytes the kernel reads a slice of events as.
#[allow(unsafe_code)]
fn as_bytes(events: &[InputEvent]) -> &[u8] {
    // SAFETY: `InputEvent` is `repr(transparent)` over `input_event`, integers with no padding.
    unsafe { std::slice::from_raw_parts(events.as_ptr().cast(), std::mem::size_of_val(events)) }
}

/// Write all of `data` in as few writes as the descriptor takes it in: one, on uinput.
fn write_whole(fd: BorrowedFd<'_>, mut data: &[u8]) -> std::io::Result<()> {
    while !data.is_empty() {
        match rustix::io::write(fd, data) {
            Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
            Ok(count) => data = &data[count..],
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

impl Output {
    /// Post one frame, which ends in its own `SYN_REPORT`, in one write.
    #[inline]
    pub fn emit(&mut self, events: &[InputEvent]) -> std::io::Result<()> {
        match self {
            Output::Uinput(clone) => write_whole(clone.writer.as_fd(), as_bytes(events)),
            #[cfg(feature = "bench")]
            Output::Sink(sink) => sink.emit(events),
        }
    }

    /// Append what a game asked of the clone since the last call; the game has its answers.
    pub fn take_asked(&mut self, out: &mut Vec<Asked>) -> std::io::Result<()> {
        match self {
            Output::Uinput(clone) => {
                clone.answerer.take(out);
                Ok(())
            }
            #[cfg(feature = "bench")]
            Output::Sink(sink) => match sink.take_asked(out) {
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(()),
                other => other,
            },
        }
    }

    /// What is readable whenever [`Output::take_asked`] has something to give.
    pub fn asked_fd(&self) -> BorrowedFd<'_> {
        match self {
            Output::Uinput(clone) => clone.answerer.shared.wake.as_fd(),
            #[cfg(feature = "bench")]
            Output::Sink(sink) => sink.as_fd(),
        }
    }

    /// This device's `eventN`, if udev has made it yet; a sink has none.
    pub fn event_node(&mut self) -> Option<String> {
        match self {
            Output::Uinput(clone) => locked(&clone.device)
                .enumerate_dev_nodes_blocking()
                .ok()?
                .find_map(|path| {
                    path.ok().filter(|path| {
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name.starts_with("event"))
                    })
                })
                .map(|path| path.display().to_string()),
            #[cfg(feature = "bench")]
            Output::Sink(_) => None,
        }
    }
}

#[cfg(feature = "bench")]
mod sink {
    use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
    use std::time::{SystemTime, UNIX_EPOCH};

    use danstick_core::rumble::Rumble;
    use evdev::UInputCode;
    use evdev::{EventType, FFEffectData, FFEffectKind, FFReplay, FFTrigger, InputEvent};

    use super::{write_whole, Asked};

    /// One `struct input_event` as a 64-bit kernel lays it out: seconds, microseconds, type,
    /// code, value.
    pub const RECORD_BYTES: usize = 24;
    const READ_RECORDS: usize = 64;

    /// Test and bench only: a clone with no uinput device behind it.
    ///
    /// Frames go out on one descriptor as raw `input_event` records stamped with the wall clock
    /// at the write, as the kernel stamps what uinput is given, in the one `write` a frame that
    /// uinput gets. What a game would ask of the clone is read from the other descriptor in the
    /// same records: an `EV_FF` play, or an `EV_UINPUT` request whose sixteen timestamp bytes
    /// carry the effect ([`Sink::upload`]), since no ioctl can fetch it. Nothing answers the
    /// request, so the two ioctls and the `dup` uinput costs per upload are not made.
    #[derive(Debug)]
    pub struct Sink {
        events: OwnedFd,
        requests: OwnedFd,
        bytes: Vec<u8>,
    }

    fn record(time: [u8; 16], kind: u16, code: u16, value: i32) -> [u8; RECORD_BYTES] {
        let mut out = [0u8; RECORD_BYTES];
        out[..16].copy_from_slice(&time);
        out[16..18].copy_from_slice(&kind.to_ne_bytes());
        out[18..20].copy_from_slice(&code.to_ne_bytes());
        out[20..].copy_from_slice(&value.to_ne_bytes());
        out
    }

    impl Sink {
        /// A sink writing frames to `events` and reading a game's requests from `requests`.
        pub fn new(events: OwnedFd, requests: OwnedFd) -> Sink {
            Sink {
                events,
                requests,
                bytes: Vec::with_capacity(64 * RECORD_BYTES),
            }
        }

        /// The record a game writes to upload `rumble` as effect `id`, under request `request`.
        pub fn upload(request: i32, id: i16, rumble: Rumble) -> [u8; RECORD_BYTES] {
            let mut time = [0u8; 16];
            time[..2].copy_from_slice(&id.to_ne_bytes());
            time[2..4].copy_from_slice(&rumble.strong.to_ne_bytes());
            time[4..6].copy_from_slice(&rumble.weak.to_ne_bytes());
            time[6..8].copy_from_slice(&rumble.length_ms.to_ne_bytes());
            time[8..10].copy_from_slice(&rumble.delay_ms.to_ne_bytes());
            record(
                time,
                EventType::UINPUT.0,
                UInputCode::UI_FF_UPLOAD.0,
                request,
            )
        }

        /// The record a game writes to erase effect `id`, under request `request`.
        pub fn erase(request: i32, id: i16) -> [u8; RECORD_BYTES] {
            let mut time = [0u8; 16];
            time[..2].copy_from_slice(&id.to_ne_bytes());
            record(
                time,
                EventType::UINPUT.0,
                UInputCode::UI_FF_ERASE.0,
                request,
            )
        }

        /// The record a game writes to play effect `id` `count` times, or stop it with 0.
        pub fn play(id: u16, count: i32) -> [u8; RECORD_BYTES] {
            record([0; 16], EventType::FORCEFEEDBACK.0, id, count)
        }

        pub(super) fn emit(&mut self, events: &[InputEvent]) -> std::io::Result<()> {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let mut time = [0u8; 16];
            time[..8].copy_from_slice(&(now.as_secs() as i64).to_ne_bytes());
            time[8..].copy_from_slice(&i64::from(now.subsec_micros()).to_ne_bytes());
            self.bytes.clear();
            for event in events {
                self.bytes.extend_from_slice(&record(
                    time,
                    event.event_type().0,
                    event.code(),
                    event.value(),
                ));
            }
            write_whole(self.events.as_fd(), &self.bytes)
        }

        pub(super) fn take_asked(&mut self, out: &mut Vec<Asked>) -> std::io::Result<()> {
            let mut buffer = [0u8; READ_RECORDS * RECORD_BYTES];
            let size = rustix::io::read(&self.requests, &mut buffer)?;
            let records = buffer[..size].as_chunks::<RECORD_BYTES>().0;
            for bytes in records {
                let u16_at = |at: usize| u16::from_ne_bytes([bytes[at], bytes[at + 1]]);
                let kind = u16_at(16);
                let code = u16_at(18);
                let value = i32::from_ne_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
                let id = u16_at(0) as i16;
                out.push(match (kind, code) {
                    (kind, code)
                        if kind == EventType::UINPUT.0 && code == UInputCode::UI_FF_UPLOAD.0 =>
                    {
                        Asked::Upload {
                            id,
                            data: FFEffectData {
                                direction: 0,
                                trigger: FFTrigger::default(),
                                replay: FFReplay {
                                    length: u16_at(6),
                                    delay: u16_at(8),
                                },
                                kind: FFEffectKind::Rumble {
                                    strong_magnitude: u16_at(2),
                                    weak_magnitude: u16_at(4),
                                },
                            },
                        }
                    }
                    (kind, _) if kind == EventType::UINPUT.0 => Asked::Erase { id },
                    _ => Asked::Event(InputEvent::new(kind, code, value)),
                });
            }
            Ok(())
        }
    }

    impl AsFd for Sink {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.requests.as_fd()
        }
    }
}

#[cfg(all(test, feature = "bench"))]
mod tests {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::time::{SystemTime, UNIX_EPOCH};

    use danstick_core::rumble::Rumble;
    use evdev::{EventSummary, EventType, FFEffectKind, InputEvent};
    use rustix::fs::{fcntl_setfl, OFlags};

    use super::*;

    fn sink() -> (Output, File, File) {
        let (clone_read, events) = std::io::pipe().expect("a pipe");
        let (requests, game) = std::io::pipe().expect("a pipe");
        fcntl_setfl(&events, OFlags::WRONLY | OFlags::NONBLOCK).expect("non-blocking");
        fcntl_setfl(&requests, OFlags::NONBLOCK).expect("non-blocking");
        fcntl_setfl(&clone_read, OFlags::NONBLOCK).expect("non-blocking");
        (
            Output::Sink(Sink::new(events.into(), requests.into())),
            File::from(std::os::fd::OwnedFd::from(clone_read)),
            File::from(std::os::fd::OwnedFd::from(game)),
        )
    }

    /// The write syscalls this thread has made, as the kernel counts them.
    fn writes() -> Option<u64> {
        let io = std::fs::read_to_string("/proc/thread-self/io").ok()?;
        let line = io.lines().find_map(|line| line.strip_prefix("syscw: "))?;
        line.trim().parse().ok()
    }

    #[test]
    fn a_frame_reaches_a_sink_as_input_events_in_the_one_write_uinput_is_given() {
        let (mut output, mut clone, _game) = sink();
        let frame = [
            InputEvent::new(EventType::KEY.0, 0x130, 1),
            InputEvent::new(EventType::ABSOLUTE.0, 0, -7),
            InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
        ];
        let before = writes();
        output.emit(&frame).expect("emit");
        let after = writes();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("a clock")
            .as_secs() as i64;

        let mut bytes = [0u8; RECORD_BYTES * 8];
        let size = clone.read(&mut bytes).expect("read");
        let records = bytes[..size].as_chunks::<RECORD_BYTES>().0;
        let seen: Vec<(u16, u16, i32)> = records
            .iter()
            .map(|r| {
                (
                    u16::from_ne_bytes([r[16], r[17]]),
                    u16::from_ne_bytes([r[18], r[19]]),
                    i32::from_ne_bytes([r[20], r[21], r[22], r[23]]),
                )
            })
            .collect();
        assert_eq!(seen, [(1, 0x130, 1), (3, 0, -7), (0, 0, 0)]);
        assert_eq!(size, 3 * RECORD_BYTES, "a whole number of records");
        for record in records {
            let mut seconds = [0u8; 8];
            seconds.copy_from_slice(&record[..8]);
            let stamped = i64::from_ne_bytes(seconds);
            assert!((now - 1..=now).contains(&stamped), "stamped {stamped}");
        }
        if let (Some(before), Some(after)) = (before, after) {
            assert_eq!(after - before, 1, "write syscalls for one frame");
        } else {
            eprintln!("skipped: no /proc/thread-self/io to count writes with");
        }
    }

    #[test]
    fn a_sink_with_no_room_refuses_the_frame_whole() {
        let (mut output, mut clone, _game) = sink();
        let frame = [InputEvent::new(EventType::KEY.0, 0x130, 1); 100];
        let mut refused = false;
        for _ in 0..1000 {
            if let Err(error) = output.emit(&frame) {
                assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
                refused = true;
                break;
            }
        }
        assert!(refused, "a pipe nobody reads never filled");
        let mut total = 0;
        let mut bytes = [0u8; 4096];
        while let Ok(size) = clone.read(&mut bytes) {
            if size == 0 {
                break;
            }
            total += size;
        }
        assert_eq!(total % RECORD_BYTES, 0, "a record was cut");
    }

    #[test]
    fn a_game_uploads_plays_and_erases_an_effect_through_a_sink() {
        let (mut output, _clone, mut game) = sink();
        let mut asked = Vec::new();
        output.take_asked(&mut asked).expect("nothing asked yet");
        assert!(asked.is_empty());
        let rumble = Rumble {
            strong: 0x4000,
            weak: 0x1234,
            length_ms: 250,
            delay_ms: 3,
        };
        game.write_all(&Sink::upload(7, 2, rumble)).expect("upload");
        game.write_all(&Sink::play(2, 1)).expect("play");
        game.write_all(&Sink::erase(8, 2)).expect("erase");

        output.take_asked(&mut asked).expect("three requests");
        let [Asked::Upload { id: 2, data }, Asked::Event(play), Asked::Erase { id: 2 }] = asked[..]
        else {
            panic!("not an upload, a play and an erase: {asked:?}");
        };
        assert_eq!((data.replay.length, data.replay.delay), (250, 3));
        assert_eq!(
            data.kind,
            FFEffectKind::Rumble {
                strong_magnitude: 0x4000,
                weak_magnitude: 0x1234
            }
        );
        let EventSummary::ForceFeedback(_, code, 1) = play.destructure() else {
            panic!("not a play: {play:?}");
        };
        assert_eq!(code.0, 2);
    }
}

#[cfg(test)]
mod raw_tests {
    use evdev::{EventType, InputEvent};

    use super::{as_bytes, write_whole};
    use std::io::Read;
    use std::os::fd::AsFd;

    #[test]
    fn a_frame_is_handed_over_as_the_kernels_own_records_in_order() {
        let frame = [
            InputEvent::new(EventType::KEY.0, 0x130, 1),
            InputEvent::new(EventType::ABSOLUTE.0, 1, -7),
            InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
        ];
        let bytes = as_bytes(&frame);
        let record = std::mem::size_of::<InputEvent>();
        assert_eq!(bytes.len(), 3 * record);
        // Type, code and value are the last eight bytes of a record on every Linux ABI.
        let seen: Vec<(u16, u16, i32)> = bytes
            .chunks_exact(record)
            .map(|r| {
                let r = &r[record - 8..];
                (
                    u16::from_ne_bytes([r[0], r[1]]),
                    u16::from_ne_bytes([r[2], r[3]]),
                    i32::from_ne_bytes([r[4], r[5], r[6], r[7]]),
                )
            })
            .collect();
        assert_eq!(seen, [(1, 0x130, 1), (3, 1, -7), (0, 0, 0)]);
    }

    #[test]
    fn all_that_is_given_is_written_and_nothing_is_written_for_nothing() {
        let (mut read, write) = std::io::pipe().expect("a pipe");
        write_whole(write.as_fd(), &[]).expect("nothing to write");
        // More than a pipe holds at once.
        let data: Vec<u8> = (0..300_000u32).map(|at| at as u8).collect();
        let expected = data.clone();
        let reader = std::thread::spawn(move || {
            let mut got = Vec::new();
            read.read_to_end(&mut got).expect("read");
            got
        });
        write_whole(write.as_fd(), &data).expect("write");
        drop(write);
        assert_eq!(reader.join().expect("the reader"), expected);
    }
}
