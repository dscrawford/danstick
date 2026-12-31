//! The hot paths in process: a pty per pad, a pipe per clone, and `Republisher::forward` mirrored.

use std::collections::BTreeMap;
use std::fs::File;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use danstick_core::calibration::Declared;
use danstick_core::dsu::{self, Kind};
use danstick_core::dsupad;
use danstick_core::rumble::Rumble;
use danstick_core::tuning::{Debouncer, Tuning};
use danstick_core::xbox;
use danstick_daemon::dsu::Motion as Server;
use danstick_input::clone::{event_age, forwarded, Source};
use danstick_input::reactor::{Reactor, Watched};
use danstick_input::triton;
use evdev::{EventType, InputEvent};

use crate::alloc;
use crate::common::{
    now_ns, process_cpu_ns, sleep_until, threads, Config, Consumer, Motion, PadRun, Point, Rng,
    Rumbled, Run, Seen, Sent, Snapshot,
};

const REPORT_BYTES: usize = 64;
const REPORT_STATE: u8 = 0x42;
const RUMBLE_REPORT_BYTES: usize = 10;
const RUMBLE_REPORT: u8 = 0x80;
pub const EVENT_BYTES: usize = 24;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const ABS_X: u16 = 0;
/// The stick value every pad is left at, far outside any deadzone.
pub const FINAL_STICK: i16 = 20000;
pub const LOOP_THREAD: &str = "bench loop";
/// The start of the name `rumble_out::Writer` gives its thread.
const OUTPUT_THREAD: &str = "pad out";

/// The Puck's report bit and the key it decodes to, for the buttons this harness taps.
const BUTTONS: [(u32, u16); 8] = [
    (0x0000_0001, 0x130),
    (0x0000_0002, 0x131),
    (0x0000_0004, 0x134),
    (0x0000_0008, 0x133),
    (0x0008_0000, 0x136),
    (0x0000_0200, 0x137),
    (0x0000_4000, 0x13A),
    (0x0000_0040, 0x13B),
];

/// The harness's end of one fake hidraw node.
struct Puck {
    master: File,
    /// The slave again, to ask how much of what was written is still unread.
    tail: OwnedFd,
    path: PathBuf,
}

impl Puck {
    fn open() -> std::io::Result<Puck> {
        use rustix::fs::{Mode, OFlags};
        use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
        use rustix::termios::{tcgetattr, tcsetattr, OptionalActions};

        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
        grantpt(&master)?;
        unlockpt(&master)?;
        let name = ptsname(&master, Vec::new())?;
        let mut attrs = tcgetattr(&master)?;
        attrs.make_raw();
        tcsetattr(&master, OptionalActions::Now, &attrs)?;
        rustix::fs::fcntl_setfl(&master, OFlags::RDWR | OFlags::NONBLOCK)?;
        let path = PathBuf::from(name.to_string_lossy().into_owned());
        let tail = rustix::fs::open(
            &path,
            OFlags::RDWR | OFlags::NOCTTY | OFlags::NONBLOCK,
            Mode::empty(),
        )?;
        Ok(Puck {
            master: File::from(master),
            tail,
            path,
        })
    }

    /// Whether the node holds fewer than `ring` unread reports.
    fn has_room(&self, ring: usize) -> bool {
        rustix::io::ioctl_fionread(&self.tail)
            .map(|unread| (unread as usize) < ring * REPORT_BYTES)
            .unwrap_or(false)
    }
}

/// One pad as the loop holds it: what a `VirtualPad` holds, with a pipe for the clone.
struct Seat {
    player: u32,
    source: Source,
    tuning: Tuning,
    declared: BTreeMap<u16, Declared>,
    debouncer: Debouncer,
    tracker: dsupad::Tracker,
    translator: Option<xbox::Translator>,
    sink: OwnedFd,
    /// The game's rumble commands, standing in for the clone's own descriptor.
    ff: OwnedFd,
    dropped: u64,
    unexpected: u64,
}

#[derive(Debug, Default)]
pub struct Counters {
    pub reports: AtomicU64,
    pub events: AtomicU64,
    pub frames: AtomicU64,
    pub waits: AtomicU64,
}

pub fn snapshot(counters: &Counters) -> Snapshot {
    let (daemon_cpu_ns, daemon_rw) = threads(&[LOOP_THREAD, OUTPUT_THREAD]);
    let (allocs, alloc_bytes) = alloc::counted();
    Snapshot {
        wall_ns: now_ns(),
        process_cpu_ns: process_cpu_ns(),
        daemon_cpu_ns,
        daemon_rw,
        allocs,
        alloc_bytes,
        reports: counters.reports.load(Ordering::Relaxed),
        events: counters.events.load(Ordering::Relaxed),
        frames: counters.frames.load(Ordering::Relaxed),
        waits: counters.waits.load(Ordering::Relaxed),
    }
}

fn seat(player: u32, puck: &Puck, xbox_layout: bool) -> std::io::Result<(Seat, OwnedFd, OwnedFd)> {
    use rustix::pipe::{fcntl_setpipe_size, pipe_with, PipeFlags};
    let source = Source::Triton(Box::new(triton::Source::open(&puck.path)?));
    let flags = PipeFlags::NONBLOCK | PipeFlags::CLOEXEC;
    let (clone_read, sink) = pipe_with(flags)?;
    // Room for a 200 ms stall at 8 kHz, so a stalled reader loses nothing in the fake itself.
    let _ = fcntl_setpipe_size(&sink, 1 << 20);
    let (ff, game) = pipe_with(flags)?;
    let declared = source.declared_axes();
    let tracker = dsupad::Tracker::new(
        declared
            .iter()
            .map(|(code, axis)| {
                let range = dsupad::Range::declared(axis.minimum, axis.maximum, axis.value);
                (*code, range)
            })
            .collect(),
    )
    .with_faces(source.faces());
    let translator = xbox_layout.then(|| {
        let (keys, _) = source.capabilities();
        xbox::Translator::new(
            &keys,
            &source.axis_spans(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            source.faces(),
        )
    });
    let tuning = Tuning::default();
    let seat = Seat {
        player,
        source,
        debouncer: Debouncer::new(tuning.debounce_ms),
        tuning,
        declared,
        tracker,
        translator,
        sink,
        ff,
        dropped: 0,
        unexpected: 0,
    };
    Ok((seat, clone_read, game))
}

/// The key a clone shows for each tapped button, `None` where the layout has no place for it.
pub fn clone_keys(translator: Option<&xbox::Translator>, codes: &[u16]) -> Vec<Option<u16>> {
    let Some(translator) = translator else {
        return codes.iter().map(|code| Some(*code)).collect();
    };
    let mut probe = translator.clone();
    codes
        .iter()
        .map(|&code| {
            let pressed = probe.translate(EV_KEY, code, 1);
            probe.translate(EV_KEY, code, 0);
            pressed
                .iter()
                .find(|out| out.kind == EV_KEY && out.value == 1)
                .map(|out| out.code)
        })
        .collect()
}

/// `VirtualPad::shape` without a calibration: tuning for an axis, debounce for a key.
fn shape(seat: &mut Seat, event: InputEvent, now_ms: u64) -> Option<InputEvent> {
    let code = event.code();
    let value = match event.event_type() {
        EventType::ABSOLUTE => {
            seat.tuning
                .shape_axis(code, event.value(), seat.declared.get(&code))?
        }
        EventType::KEY => {
            if seat.tuning.ignores_button(code) {
                return None;
            }
            seat.debouncer.key(code, event.value(), now_ms)?
        }
        _ => return Some(event),
    };
    Some(InputEvent::new(event.event_type().0, code, value))
}

/// `VirtualPad::outgoing`, allocation for allocation.
fn outgoing(seat: &mut Seat, event: InputEvent) -> Vec<InputEvent> {
    let Some(translator) = seat.translator.as_mut() else {
        return vec![event];
    };
    translator
        .translate(event.event_type().0, event.code(), event.value())
        .into_iter()
        .map(|out| InputEvent::new(out.kind, out.code, out.value))
        .collect()
}

/// Write one frame to the fake clone, stamped now as uinput would stamp it.
fn emit(sink: &OwnedFd, frame: &[InputEvent], bytes: &mut Vec<u8>) -> std::io::Result<()> {
    bytes.clear();
    let stamp = now_ns().to_le_bytes();
    for event in frame {
        bytes.extend_from_slice(&stamp);
        bytes.extend_from_slice(&[0u8; 8]);
        bytes.extend_from_slice(&event.event_type().0.to_le_bytes());
        bytes.extend_from_slice(&event.code().to_le_bytes());
        bytes.extend_from_slice(&event.value().to_le_bytes());
    }
    let mut written = 0;
    while written < bytes.len() {
        match rustix::io::write(sink, &bytes[written..]) {
            Ok(count) => written += count,
            Err(rustix::io::Errno::AGAIN) if written == 0 => {
                return Err(std::io::ErrorKind::WouldBlock.into())
            }
            // A frame half in the pipe is finished, or its reader would lose its place.
            Err(rustix::io::Errno::AGAIN) => std::thread::yield_now(),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// What the generator never sends: a sign the pty handed over a report out of step.
fn is_unexpected(event: &InputEvent) -> bool {
    match event.event_type() {
        EventType::KEY => {
            event.value() == 1 && !BUTTONS.iter().any(|(_, code)| *code == event.code())
        }
        EventType::ABSOLUTE => matches!(event.code(), 2 | 5 | 0x10 | 0x11) && event.value() != 0,
        _ => false,
    }
}

/// The body of `Republisher::forward`, writing to the seat's pipe.
fn forward(
    seat: &mut Seat,
    pending: &mut Vec<InputEvent>,
    frame: &mut Vec<InputEvent>,
    bytes: &mut Vec<u8>,
    started: Instant,
    counters: &Counters,
) {
    let before = pending.len();
    if seat.source.fetch_events(pending).is_err() {
        return;
    }
    let read = &pending[before..];
    counters
        .events
        .fetch_add(read.len() as u64, Ordering::Relaxed);
    seat.unexpected += read.iter().filter(|event| is_unexpected(event)).count() as u64;
    let is_press = |event: &&InputEvent| {
        danstick_core::assign::is_press(event.event_type().0, event.code(), event.value())
    };
    std::hint::black_box(read.iter().find(is_press).map(event_age));

    frame.clear();
    let now_ms = started.elapsed().as_millis() as u64;
    let complete = pending
        .iter()
        .rposition(|event| event.event_type() == EventType::SYNCHRONIZATION)
        .map(|at| at + 1)
        .unwrap_or(0);
    for event in pending.drain(..complete) {
        if !forwarded(event.event_type()) {
            continue;
        }
        if event.event_type() == EventType::SYNCHRONIZATION {
            if frame.is_empty() {
                continue;
            }
            frame.push(event);
            match emit(&seat.sink, frame, bytes) {
                Ok(()) => {
                    counters.frames.fetch_add(1, Ordering::Relaxed);
                }
                Err(_) => seat.dropped += 1,
            }
            frame.clear();
            continue;
        }
        let Some(shaped) = shape(seat, event, now_ms) else {
            continue;
        };
        seat.tracker
            .apply(shaped.event_type().0, shaped.code(), shaped.value());
        frame.extend(outgoing(seat, shaped));
    }
    if let Some(sample) = seat.source.motion() {
        seat.tracker.set_motion(sample);
    }
}

/// `Republisher::feedback` for a source danstick drives: each command is an upload and a play.
fn feedback(seat: &mut Seat, started: Instant) {
    let mut buffer = [0u8; 4 * 64];
    let Ok(size) = rustix::io::read(&seat.ff, &mut buffer) else {
        return;
    };
    let commands: Vec<(u16, u16)> = buffer[..size]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| {
            (
                u16::from_le_bytes([c[0], c[1]]),
                u16::from_le_bytes([c[2], c[3]]),
            )
        })
        .collect();
    let now_ms = started.elapsed().as_millis() as u64;
    for (strong, weak) in commands {
        if let Some(driven) = seat.source.driven_rumble() {
            let rumble = Rumble {
                strong,
                weak,
                length_ms: 0,
                delay_ms: 0,
            };
            driven.upload(1, rumble);
            driven.play(1, 1, now_ms);
        }
        let _ = seat.source.send_rumble(now_ms);
    }
}

/// `Server::publish_motion`: every seat's picture, to whoever subscribed.
fn publish_motion(seats: &[Seat], server: &mut Server) {
    if !server.has_clients() {
        return;
    }
    let mut ports = Vec::new();
    let mut pads = Vec::new();
    for seat in seats {
        let has_motion = seat.source.motion().is_some();
        ports.push(danstick_daemon::dsu::port_for(seat.player, has_motion));
        pads.push(*seat.tracker.pad());
    }
    server.publish(&ports, &pads);
}

/// `Server::run` with only what a seated, playing daemon does on each wake.
fn serve(
    mut seats: Vec<Seat>,
    mut server: Server,
    counters: Arc<Counters>,
    stop: Arc<AtomicBool>,
) -> std::io::Result<Vec<Seat>> {
    let mut reactor = Reactor::new(danstick_daemon::TICK)?;
    for (index, seat) in seats.iter().enumerate() {
        reactor.watch(seat.source.as_fd(), Watched::Source(index))?;
        reactor.watch(seat.ff.as_fd(), Watched::Clone(index))?;
    }
    reactor.watch(server.as_fd(), Watched::Dsu)?;
    let started = Instant::now();
    let mut pending: Vec<InputEvent> = Vec::with_capacity(64);
    let mut frame: Vec<InputEvent> = Vec::with_capacity(64);
    let mut bytes: Vec<u8> = Vec::with_capacity(64 * EVENT_BYTES);
    while !stop.load(Ordering::Relaxed) {
        let ready = match reactor.wait() {
            Ok(ready) => ready,
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        };
        counters.waits.fetch_add(1, Ordering::Relaxed);
        // Copied out as the server copies it, so the wake costs the allocation it costs there.
        let items: Vec<Watched> = ready.iter().collect();
        for what in items {
            std::hint::black_box(Instant::now());
            match what {
                Watched::Source(index) => {
                    if let Some(seat) = seats.get_mut(index) {
                        forward(
                            seat,
                            &mut pending,
                            &mut frame,
                            &mut bytes,
                            started,
                            &counters,
                        );
                    }
                    publish_motion(&seats, &mut server);
                }
                Watched::Clone(index) => {
                    if let Some(seat) = seats.get_mut(index) {
                        feedback(seat, started);
                    }
                }
                Watched::Dsu => {
                    let ports: Vec<dsu::Port> = seats
                        .iter()
                        .map(|seat| {
                            danstick_daemon::dsu::port_for(
                                seat.player,
                                seat.source.motion().is_some(),
                            )
                        })
                        .collect();
                    server.serve(&ports);
                    publish_motion(&seats, &mut server);
                }
                Watched::Tick => {
                    reactor.take_tick();
                    let now_ms = started.elapsed().as_millis() as u64;
                    for seat in &mut seats {
                        // No debounce is configured, so nothing is ever due; the call is the cost.
                        std::hint::black_box(seat.debouncer.due(now_ms));
                        let _ = seat.source.send_rumble(now_ms);
                    }
                }
                _ => {}
            }
        }
    }
    Ok(seats)
}

/// What the generator keeps for one pad.
struct Hand {
    rng: Rng,
    mask: u32,
    /// The buttons in the last report the node took.
    delivered: u32,
    next: usize,
    pressed: bool,
    sequence: u8,
    imu_tick: u32,
    gyro: i16,
    run: PadRun,
}

fn report(hand: &Hand, sticks: [i16; 4]) -> [u8; REPORT_BYTES] {
    let mut report = [0u8; REPORT_BYTES];
    report[0] = REPORT_STATE;
    let payload = &mut report[1..];
    payload[0] = hand.sequence;
    payload[1..5].copy_from_slice(&hand.mask.to_le_bytes());
    for (index, value) in sticks.iter().enumerate() {
        let at = 9 + index * 2;
        payload[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }
    payload[29..33].copy_from_slice(&hand.imu_tick.to_le_bytes());
    // Gravity, so the sample is never the all-zero one that means "not read yet".
    payload[37..39].copy_from_slice(&16384i16.to_le_bytes());
    payload[39..41].copy_from_slice(&hand.gyro.to_le_bytes());
    report
}

fn write_report(puck: &Puck, bytes: &[u8; REPORT_BYTES], ring: usize) -> bool {
    puck.has_room(ring) && matches!(rustix::io::write(&puck.master, bytes), Ok(REPORT_BYTES))
}

/// Every pad's reports at the polling rate, until told to stop; then one last resting report.
fn generate(
    pucks: Arc<Vec<Puck>>,
    keys: Vec<(u32, u16)>,
    point: Point,
    config: Config,
    counters: Arc<Counters>,
    stop: Arc<AtomicBool>,
) -> Vec<PadRun> {
    alloc::mark_harness();
    let rate = u64::from(point.rate_hz.max(1));
    let period_ns = 1_000_000_000 / rate;
    let press_every = (rate / u64::from(config.press_hz.max(1))).max(1);
    let gyro_every = (rate / u64::from(config.gyro_hz.max(1))).max(1);
    let gyro_step_us = (gyro_every * 1_000_000 / rate) as u32;
    let mut hands: Vec<Hand> = (0..pucks.len())
        .map(|index| Hand {
            rng: Rng(0x9E37_79B9_7F4A_7C15 ^ (index as u64 + 1)),
            mask: 0,
            delivered: 0,
            next: 0,
            pressed: false,
            sequence: 0,
            imu_tick: 0,
            gyro: 0,
            run: PadRun {
                motion: (point.streams.gyro() && index < dsu::MAX_SLOTS).then(Motion::default),
                ..PadRun::default()
            },
        })
        .collect();
    let mut start = now_ns();
    let mut tick: u64 = 0;
    while !stop.load(Ordering::Relaxed) {
        let due = start + tick * period_ns;
        let now = now_ns();
        if now > due + 50_000_000 {
            // Too far behind to catch up honestly: the shortfall shows in the report rate.
            start += now - due;
        }
        sleep_until(due);
        for (index, (puck, hand)) in pucks.iter().zip(hands.iter_mut()).enumerate() {
            if !keys.is_empty() && (tick + index as u64 * 7).is_multiple_of(press_every) {
                let (bit, code) = keys[hand.next];
                if hand.pressed {
                    hand.mask &= !bit;
                    hand.pressed = false;
                    hand.next = (hand.next + 1) % keys.len();
                    if hand.delivered & bit == 0 {
                        // The press never left the pad: a full ring took it, not danstick.
                        hand.run.sent.pop();
                        hand.run.ring_lost += 1;
                    } else {
                        hand.run.sent.push(Sent {
                            code,
                            value: 0,
                            at_ns: now_ns(),
                        });
                    }
                } else {
                    hand.mask |= bit;
                    hand.pressed = true;
                    hand.run.sent.push(Sent {
                        code,
                        value: 1,
                        at_ns: now_ns(),
                    });
                }
            }
            if point.streams.gyro() && tick.is_multiple_of(gyro_every) {
                hand.imu_tick = hand.imu_tick.wrapping_add(gyro_step_us);
                hand.gyro = (hand.rng.next() % 2001) as i16;
                if let Some(motion) = hand.run.motion.as_mut() {
                    motion.source_samples += 1;
                    motion.source_degrees +=
                        f64::from(hand.gyro) / 32768.0 * 2000.0 * f64::from(gyro_step_us) / 1e6;
                }
            }
            let sticks = if point.streams.sticks() {
                [(); 4].map(|()| hand.rng.around(8000) as i16)
            } else {
                [0; 4]
            };
            hand.sequence = hand.sequence.wrapping_add(1);
            if write_report(puck, &report(hand, sticks), config.ring) {
                hand.delivered = hand.mask;
                counters.reports.fetch_add(1, Ordering::Relaxed);
            } else {
                hand.run.ring_dropped_reports += 1;
            }
        }
        tick += 1;
    }
    for (puck, hand) in pucks.iter().zip(hands.iter_mut()) {
        if hand.pressed {
            let (bit, code) = keys[hand.next];
            hand.mask &= !bit;
            if hand.delivered & bit == 0 {
                hand.run.sent.pop();
                hand.run.ring_lost += 1;
            } else {
                hand.run.sent.push(Sent {
                    code,
                    value: 0,
                    at_ns: now_ns(),
                });
            }
        }
        let sticks = if point.streams.sticks() {
            hand.run.expected_position = Some(i32::from(FINAL_STICK));
            [FINAL_STICK, 0, 0, 0]
        } else {
            [0; 4]
        };
        hand.sequence = hand.sequence.wrapping_add(1);
        let last = report(hand, sticks);
        let deadline = Instant::now() + Duration::from_millis(500);
        while !write_report(puck, &last, config.ring) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    hands.into_iter().map(|hand| hand.run).collect()
}

/// The game: a new rumble level for every pad at the game's rate.
fn rumble(
    games: Vec<OwnedFd>,
    hz: u32,
    stop: Arc<AtomicBool>,
    last_levels: Arc<Vec<AtomicU64>>,
) -> (u64, u64) {
    alloc::mark_harness();
    let period_ns = 1_000_000_000 / u64::from(hz.max(1));
    let start = now_ns();
    let mut tick: u64 = 0;
    while !stop.load(Ordering::Relaxed) {
        sleep_until(start + tick * period_ns);
        tick += 1;
        let level = (tick as u16).wrapping_mul(211) | 1;
        let mut command = [0u8; 4];
        command[..2].copy_from_slice(&level.to_le_bytes());
        command[2..].copy_from_slice(&level.to_le_bytes());
        for (game, last) in games.iter().zip(last_levels.iter()) {
            if rustix::io::write(game, &command).is_ok() {
                last.store(u64::from(level), Ordering::Relaxed);
            }
        }
    }
    (tick, now_ns() - start)
}

/// The Puck's motors: every rumble report the output threads wrote, and when.
fn motors(pucks: Arc<Vec<Puck>>, stop: Arc<AtomicBool>) -> Vec<Rumbled> {
    use rustix::event::{poll, PollFd, PollFlags};
    alloc::mark_harness();
    let mut heard = vec![Rumbled::default(); pucks.len()];
    let mut last_at: Vec<Option<u64>> = vec![None; pucks.len()];
    let wait = rustix::time::Timespec {
        tv_sec: 0,
        tv_nsec: 10_000_000,
    };
    loop {
        let stopping = stop.load(Ordering::Relaxed);
        let mut fds: Vec<PollFd> = pucks
            .iter()
            .map(|puck| PollFd::new(&puck.master, PollFlags::IN))
            .collect();
        let _ = poll(&mut fds, Some(&wait));
        let mut any = false;
        for (index, puck) in pucks.iter().enumerate() {
            let mut buffer = [0u8; RUMBLE_REPORT_BYTES * 64];
            let Ok(size) = rustix::io::read(&puck.master, &mut buffer) else {
                continue;
            };
            let at = now_ns();
            for report in buffer[..size].as_chunks::<RUMBLE_REPORT_BYTES>().0 {
                if report[0] != RUMBLE_REPORT {
                    continue;
                }
                any = true;
                let rumbled = &mut heard[index];
                rumbled.writes += 1;
                rumbled.last_written = u16::from_le_bytes([report[4], report[5]]);
                rumbled.first_ns.get_or_insert(at);
                rumbled.last_ns = at;
                if let Some(previous) = last_at[index] {
                    let gap = at.saturating_sub(previous);
                    rumbled.min_gap_ns = Some(rumbled.min_gap_ns.map_or(gap, |m| m.min(gap)));
                }
                last_at[index] = Some(at);
            }
        }
        if stopping && !any {
            return heard;
        }
    }
}

/// What the consumer thread heard.
struct Heard {
    seen: Vec<Vec<Seen>>,
    position_updates: Vec<u64>,
    last_position: Vec<Option<i32>>,
    motion: [Motion; dsu::MAX_SLOTS],
}

fn subscribe(client: &UdpSocket, to: SocketAddr) {
    let mut out = Vec::new();
    out.extend_from_slice(&dsu::CLIENT_MAGIC);
    out.extend_from_slice(&dsu::PROTOCOL_VERSION.to_le_bytes());
    out.extend_from_slice(&12u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&99u32.to_le_bytes());
    out.extend_from_slice(&(Kind::PadData as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 8]);
    let crc = dsu::crc32(&out);
    out[8..12].copy_from_slice(&crc.to_le_bytes());
    let _ = client.send_to(&out, to);
}

fn hear_motion(packet: &[u8], motion: &mut [Motion; dsu::MAX_SLOTS]) {
    if packet.len() < dsu::MAX_PACKET_BYTES
        || packet[16..20] != (Kind::PadData as u32).to_le_bytes()
    {
        return;
    }
    let Some(slot) = motion.get_mut(packet[20] as usize) else {
        return;
    };
    let u32_at = |at: usize| {
        u32::from_le_bytes([packet[at], packet[at + 1], packet[at + 2], packet[at + 3]])
    };
    let counter = u32_at(32);
    let mut stamp = [0u8; 8];
    stamp.copy_from_slice(&packet[68..76]);
    let stamp_us = u64::from_le_bytes(stamp);
    let gyro = f64::from(f32::from_bits(u32_at(88)));
    if slot.packets == 0 {
        slot.first_counter = counter;
    } else if stamp_us < slot.last_stamp_us {
        slot.backwards += 1;
    } else {
        slot.client_degrees += gyro * (stamp_us - slot.last_stamp_us) as f64 / 1e6;
    }
    slot.packets += 1;
    slot.last_counter = counter;
    slot.last_stamp_us = stamp_us;
}

/// Whoever reads the clones and the motion server: a game, behaving as the point says.
fn consume(
    clones: Vec<OwnedFd>,
    motion_client: Option<(UdpSocket, SocketAddr)>,
    point: Point,
    config: Config,
    stop: Arc<AtomicBool>,
    measuring: Arc<AtomicBool>,
) -> Heard {
    use rustix::event::{poll, PollFd, PollFlags};
    alloc::mark_harness();
    let mut heard = Heard {
        seen: clones.iter().map(|_| Vec::with_capacity(4096)).collect(),
        position_updates: vec![0; clones.len()],
        last_position: vec![None; clones.len()],
        motion: [Motion::default(); dsu::MAX_SLOTS],
    };
    let mut next_stall = now_ns() + (config.warmup + config.duration / 3).as_nanos() as u64;
    let mut next_subscribe = 0;
    let wait = rustix::time::Timespec {
        tv_sec: 0,
        tv_nsec: 20_000_000,
    };
    let mut buffer = [0u8; EVENT_BYTES * 170];
    loop {
        let stopping = stop.load(Ordering::Relaxed);
        let now = now_ns();
        if let Some((client, to)) = motion_client.as_ref() {
            if now >= next_subscribe {
                subscribe(client, *to);
                next_subscribe = now + 1_000_000_000;
            }
        }
        match point.consumer {
            Consumer::Slow => std::thread::sleep(config.slow),
            Consumer::Stalled if now >= next_stall && !stopping => {
                std::thread::sleep(config.stall);
                next_stall += 1_000_000_000;
            }
            Consumer::Fast | Consumer::Stalled => {
                let mut fds: Vec<PollFd> = clones
                    .iter()
                    .map(|clone| PollFd::new(clone, PollFlags::IN))
                    .collect();
                if let Some((client, _)) = motion_client.as_ref() {
                    fds.push(PollFd::new(client, PollFlags::IN));
                }
                let _ = poll(&mut fds, Some(&wait));
            }
        }
        let mut any = false;
        for (index, clone) in clones.iter().enumerate() {
            while let Ok(size) = rustix::io::read(clone, &mut buffer) {
                if size == 0 {
                    break;
                }
                any = true;
                let read_ns = now_ns();
                for event in buffer[..size].as_chunks::<EVENT_BYTES>().0 {
                    let mut stamp = [0u8; 8];
                    stamp.copy_from_slice(&event[..8]);
                    let kind = u16::from_le_bytes([event[16], event[17]]);
                    let code = u16::from_le_bytes([event[18], event[19]]);
                    let value = i32::from_le_bytes([event[20], event[21], event[22], event[23]]);
                    match kind {
                        EV_KEY => heard.seen[index].push(Seen {
                            code,
                            value,
                            stamp_ns: u64::from_le_bytes(stamp),
                            read_ns,
                        }),
                        EV_ABS => {
                            heard.position_updates[index] +=
                                u64::from(measuring.load(Ordering::Relaxed));
                            if code == ABS_X {
                                heard.last_position[index] = Some(value);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if let Some((client, _)) = motion_client.as_ref() {
            let mut packet = [0u8; dsu::MAX_PACKET_BYTES];
            while let Ok((size, _)) = client.recv_from(&mut packet) {
                any = true;
                hear_motion(&packet[..size], &mut heard.motion);
            }
        }
        if stopping && !any {
            return heard;
        }
    }
}

pub fn spawn<T: Send + 'static>(
    name: &str,
    body: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<T>> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(body)
}

pub fn joined<T>(handle: std::thread::JoinHandle<T>, what: &str) -> std::io::Result<T> {
    handle
        .join()
        .map_err(|_| std::io::Error::other(format!("the {what} thread panicked")))
}

/// Run one sweep point in process.
pub fn run(point: Point, config: &Config) -> std::io::Result<Run> {
    let mut pucks = Vec::new();
    let mut seats = Vec::new();
    let mut clones = Vec::new();
    let mut games = Vec::new();
    for index in 0..point.pads {
        let puck = Puck::open()?;
        let (seat, clone, game) = seat(index as u32 + 1, &puck, config.xbox)?;
        pucks.push(puck);
        seats.push(seat);
        clones.push(clone);
        games.push(game);
    }
    let pucks = Arc::new(pucks);
    let codes: Vec<u16> = BUTTONS.iter().map(|(_, code)| *code).collect();
    let keys: Vec<(u32, u16)> = clone_keys(seats[0].translator.as_ref(), &codes)
        .into_iter()
        .zip(BUTTONS)
        .filter_map(|(clone, (bit, _))| clone.map(|code| (bit, code)))
        .collect();

    let probe = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
    let port = probe.local_addr()?.port();
    drop(probe);
    let server = Server::bind(port)?;
    let motion_client = if point.streams.gyro() {
        let client = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
        client.set_nonblocking(true)?;
        let to = SocketAddr::from(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
        Some((client, to))
    } else {
        None
    };

    let counters = Arc::new(Counters::default());
    let stop_input = Arc::new(AtomicBool::new(false));
    let stop_loop = Arc::new(AtomicBool::new(false));
    let stop_readers = Arc::new(AtomicBool::new(false));
    let last_levels: Arc<Vec<AtomicU64>> =
        Arc::new((0..point.pads).map(|_| AtomicU64::new(0)).collect());

    let measuring = Arc::new(AtomicBool::new(false));
    let consumer = {
        let (config, stop) = (config.clone(), Arc::clone(&stop_readers));
        let measuring = Arc::clone(&measuring);
        spawn("bench game", move || {
            consume(clones, motion_client, point, config, stop, measuring)
        })?
    };
    let motors_thread = if point.streams.rumble() {
        let (pucks, stop) = (Arc::clone(&pucks), Arc::clone(&stop_readers));
        Some(spawn("bench motors", move || motors(pucks, stop))?)
    } else {
        None
    };
    let daemon = {
        let (counters, stop) = (Arc::clone(&counters), Arc::clone(&stop_loop));
        spawn(LOOP_THREAD, move || serve(seats, server, counters, stop))?
    };
    // The subscription is in before the first sample, so the client can count every one.
    std::thread::sleep(Duration::from_millis(50));
    let generator = {
        let (pucks, config) = (Arc::clone(&pucks), config.clone());
        let (counters, stop) = (Arc::clone(&counters), Arc::clone(&stop_input));
        spawn("bench pads", move || {
            generate(pucks, keys, point, config, counters, stop)
        })?
    };
    let mut idle_games = None;
    let rumbler = if point.streams.rumble() {
        let (stop, levels, hz) = (
            Arc::clone(&stop_input),
            Arc::clone(&last_levels),
            config.rumble_hz,
        );
        Some(spawn("bench rumble", move || {
            rumble(games, hz, stop, levels)
        })?)
    } else {
        // Held open: a pipe whose writer has gone is readable for ever, and the loop would spin.
        idle_games = Some(games);
        None
    };

    std::thread::sleep(config.warmup);
    let before = snapshot(&counters);
    measuring.store(true, Ordering::Relaxed);
    std::thread::sleep(config.duration);
    measuring.store(false, Ordering::Relaxed);
    let after = snapshot(&counters);

    stop_input.store(true, Ordering::Relaxed);
    let mut runs = joined(generator, "pad")?;
    let commands = rumbler.map(|thread| joined(thread, "rumble")).transpose()?;
    // Long enough for the last frame to cross and the last rumble level to be written.
    std::thread::sleep(Duration::from_millis(200));
    stop_loop.store(true, Ordering::Relaxed);
    let seats = joined(daemon, "loop")??;
    stop_readers.store(true, Ordering::Relaxed);
    let heard = joined(consumer, "game")?;
    let rumbled = motors_thread
        .map(|thread| joined(thread, "motors"))
        .transpose()?;

    for (index, run) in runs.iter_mut().enumerate() {
        run.clone_dropped = seats[index].dropped;
        run.unexpected_events = seats[index].unexpected;
        run.position_updates = heard.position_updates[index];
        run.last_position = heard.last_position[index];
        if let Some(motion) = run.motion.as_mut() {
            let client = heard.motion[index];
            *motion = Motion {
                source_samples: motion.source_samples,
                source_degrees: motion.source_degrees,
                ..client
            };
        }
        if let Some(rumbled) = rumbled.as_ref() {
            run.rumble = Some(Rumbled {
                commands: commands.map_or(0, |(ticks, _)| ticks),
                command_span_ns: commands.map_or(0, |(_, span)| span),
                last_command: last_levels[index].load(Ordering::Relaxed) as u16,
                ..rumbled[index]
            });
        }
    }
    let mut seen = heard.seen;
    for (run, seen) in runs.iter_mut().zip(seen.iter_mut()) {
        run.seen = std::mem::take(seen);
    }
    drop(seats);
    drop(idle_games);
    Ok(Run {
        pads: runs,
        before,
        after,
        notes: Vec::new(),
    })
}
