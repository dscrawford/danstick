//! The hot paths in process: the real `Republisher` between a pty per pad and a sink per clone.

use std::fs::File;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use danstick_core::dsu::{self, Kind};
use danstick_core::rumble::Rumble;
use danstick_core::tuning::Tuning;
use danstick_core::xbox;
use danstick_daemon::dsu::Motion as Server;
use danstick_input::clone::{self, Sink, Source};
use danstick_input::output::RECORD_BYTES;
use danstick_input::reactor::{Reactor, Watched};
use danstick_input::{triton, IdentityMode, Pad, Republisher, VirtualPad};

use crate::alloc;
use crate::common::{
    now_ns, process_cpu_ns, sleep_until, threads, throttled_us, Config, Consumer, Motion, PadRun,
    Point, Rng, Rumbled, Run, Seen, Sent, Snapshot,
};

pub const REPORT_BYTES: usize = 64;
const REPORT_STATE: u8 = 0x42;
const RUMBLE_REPORT_BYTES: usize = 10;
const RUMBLE_REPORT: u8 = 0x80;
const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const ABS_X: u16 = 0;
/// The stick value every pad is left at, far outside any deadzone.
pub const FINAL_STICK: i16 = 20000;
pub const LOOP_THREAD: &str = "bench loop";
/// The start of the name `rumble_out::Writer` gives its thread.
const OUTPUT_THREAD: &str = "pad out";

/// The Puck's report bit and the key it decodes to, for the buttons this harness taps.
pub const BUTTONS: [(u32, u16); 8] = [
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
#[derive(Debug)]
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

    /// The bytes written to the node that its reader can read now.
    fn unread(&self) -> Option<usize> {
        rustix::io::ioctl_fionread(&self.tail)
            .ok()
            .map(|unread| unread as usize)
    }

    /// The same once the pty has handed over everything it was written: asked of an empty node,
    /// this is all that is still on its way to the reader.
    fn unread_settled(&self) -> Option<usize> {
        use rustix::event::{poll, PollFd, PollFlags};
        let no_wait = rustix::time::Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // A poll that finds a tty's input empty waits for the worker that moves written bytes.
        let _ = poll(
            &mut [PollFd::new(&self.tail, PollFlags::IN)],
            Some(&no_wait),
        );
        self.unread()
    }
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
        throttled_us: throttled_us(),
    }
}

/// A seat as the daemon holds it, with a sink where its uinput device would be: the pad, the
/// end a game reads the clone at, and the end it sends rumble to.
fn seat(player: u32, puck: &Puck, xbox_layout: bool) -> std::io::Result<(VirtualPad, File, File)> {
    use rustix::pipe::{fcntl_setpipe_size, pipe_with, PipeFlags};
    let source = Source::Triton(Box::new(triton::Source::open(&puck.path)?));
    let flags = PipeFlags::NONBLOCK | PipeFlags::CLOEXEC;
    let (clone_read, events) = pipe_with(flags)?;
    // Room for a 200 ms stall at 8 kHz, so a stalled reader loses nothing in the fake itself.
    let _ = fcntl_setpipe_size(&events, 1 << 20);
    let (requests, game) = pipe_with(flags)?;
    let pad = Pad {
        path: puck.path.clone(),
        name: "bench Puck".to_owned(),
        phys: String::new(),
        uniq: String::new(),
        vid: 0x28de,
        pid: 0x1304,
        syspath: PathBuf::new(),
        visible: true,
        motion: None,
    };
    let mode = if xbox_layout {
        IdentityMode::Xbox360Numbered
    } else {
        IdentityMode::Danstick
    };
    let vpad = clone::create_on_sink(
        &pad,
        player,
        mode,
        Tuning::default(),
        source,
        Sink::new(events, requests),
    );
    Ok((vpad, File::from(clone_read), File::from(game)))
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

/// `Server::run` with only what a seated, playing daemon does on each wake.
fn serve(
    pads: Vec<VirtualPad>,
    mut server: Server,
    counters: Arc<Counters>,
    stop: Arc<AtomicBool>,
) -> std::io::Result<Vec<VirtualPad>> {
    let mut reactor = Reactor::new(danstick_daemon::TICK)?;
    for (index, vpad) in pads.iter().enumerate() {
        reactor.watch(vpad.source.as_fd(), Watched::Source(index))?;
        reactor.watch(vpad.clone.asked_fd(), Watched::Clone(index))?;
    }
    reactor.watch(server.as_fd(), Watched::Dsu)?;
    let mut republisher = Republisher::new(pads);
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
                    let pumped = republisher.forward(index);
                    reactor.arm_flush_by(republisher.position_wait(index));
                    counters
                        .events
                        .fetch_add(pumped.events as u64, Ordering::Relaxed);
                    counters
                        .frames
                        .fetch_add(pumped.frames as u64, Ordering::Relaxed);
                    if republisher
                        .pads
                        .get(index)
                        .is_some_and(danstick_daemon::dsu::has_slot)
                    {
                        server.publish_seated(&republisher.pads);
                    }
                }
                Watched::Clone(index) => republisher.feedback(index),
                Watched::Dsu => {
                    server.serve(&danstick_daemon::dsu::ports_of(&republisher.pads));
                    server.publish_seated(&republisher.pads);
                }
                Watched::Tick => {
                    reactor.take_tick();
                    republisher.flush_debounce();
                    republisher.tick_rumble();
                }
                Watched::Flush => {
                    reactor.take_flush();
                    let next = republisher.flush_positions();
                    reactor.arm_flush(next);
                }
                _ => {}
            }
        }
    }
    Ok(republisher.pads)
}

/// What the generator keeps for one pad.
struct Hand {
    rng: Rng,
    mask: u32,
    /// The buttons in the last report the node took.
    delivered: u32,
    /// An upper bound on the bytes the node was written and its reader has not read.
    outstanding: usize,
    next: usize,
    pressed: bool,
    sequence: u8,
    imu_tick: u32,
    gyro: i16,
    run: PadRun,
}

/// A Puck state report: its buttons, its four stick axes and one gyro sample.
pub fn state_report(
    sequence: u8,
    buttons: u32,
    sticks: [i16; 4],
    imu_tick: u32,
    gyro: i16,
) -> [u8; REPORT_BYTES] {
    let mut report = [0u8; REPORT_BYTES];
    report[0] = REPORT_STATE;
    let payload = &mut report[1..];
    payload[0] = sequence;
    payload[1..5].copy_from_slice(&buttons.to_le_bytes());
    for (index, value) in sticks.iter().enumerate() {
        let at = 9 + index * 2;
        payload[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }
    payload[29..33].copy_from_slice(&imu_tick.to_le_bytes());
    // Gravity, so the sample is never the all-zero one that means "not read yet".
    payload[37..39].copy_from_slice(&16384i16.to_le_bytes());
    payload[39..41].copy_from_slice(&gyro.to_le_bytes());
    report
}

fn report(hand: &Hand, sticks: [i16; 4]) -> [u8; REPORT_BYTES] {
    state_report(hand.sequence, hand.mask, sticks, hand.imu_tick, hand.gyro)
}

/// The most a node may be owed, read or not. N_TTY hands a reader 4095 bytes at once and no
/// more: 63 reports and all but a byte of the next, with every later read a byte out of step.
const MOST_OUTSTANDING: usize = 48 * REPORT_BYTES;

/// Hand the node a report, whole or not at all; false when its ring is full. `outstanding` is
/// never less than what was written and not yet read.
fn write_report(
    puck: &Puck,
    bytes: &[u8; REPORT_BYTES],
    ring: usize,
    outstanding: &mut usize,
) -> bool {
    let room = ring.min(MOST_OUTSTANDING / REPORT_BYTES) * REPORT_BYTES;
    let Some(mut unread) = puck.unread() else {
        return false;
    };
    if unread == 0 && *outstanding >= room {
        // Unread counts only what the pty has passed on. With nothing unread it can be made to
        // pass on the rest, and what is then unread is all there is.
        let Some(settled) = puck.unread_settled() else {
            return false;
        };
        unread = settled;
        *outstanding = settled;
    }
    if unread >= room || *outstanding + REPORT_BYTES > MOST_OUTSTANDING {
        return false;
    }
    let mut written = 0;
    while written < REPORT_BYTES {
        match rustix::io::write(&puck.master, &bytes[written..]) {
            Ok(size) => written += size,
            Err(_) if written == 0 => return false,
            // Part of a report is in: the rest follows it, or every later report is out of step.
            Err(_) => std::thread::yield_now(),
        }
    }
    *outstanding += REPORT_BYTES;
    true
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
            outstanding: 0,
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
                } else if hand.delivered == hand.mask {
                    hand.mask |= bit;
                    hand.pressed = true;
                    hand.run.sent.push(Sent {
                        code,
                        value: 1,
                        at_ns: now_ns(),
                    });
                }
                // Otherwise the last release is still not on the pad: a press now would share
                // its report, and two changes in one report arrive in bit order, not this one.
            }
            if point.streams.gyro() && tick.is_multiple_of(gyro_every) {
                hand.imu_tick = hand.imu_tick.wrapping_add(gyro_step_us);
                hand.gyro = (hand.rng.draw() % 2001) as i16;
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
            if write_report(
                puck,
                &report(hand, sticks),
                config.ring,
                &mut hand.outstanding,
            ) {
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
        while !write_report(puck, &last, config.ring, &mut hand.outstanding)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    hands.into_iter().map(|hand| hand.run).collect()
}

/// The game: a new rumble level for every pad at the game's rate.
fn rumble(
    games: Vec<File>,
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
        let rumble = Rumble {
            strong: level,
            weak: level,
            length_ms: 0,
            delay_ms: 0,
        };
        // As a game through SDL: the effect uploaded again at its new level, then played.
        let upload = Sink::upload(tick as i32, 1, rumble);
        let play = Sink::play(1, 1);
        for (game, last) in games.iter().zip(last_levels.iter()) {
            if rustix::io::write(game, &upload).is_ok() && rustix::io::write(game, &play).is_ok() {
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

/// What the generator never causes on a clone: a sign the pty handed over a report out of step.
fn is_unexpected(keys: &[u16], kind: u16, code: u16, value: i32) -> bool {
    match kind {
        EV_KEY => value == 1 && !keys.contains(&code),
        EV_ABS => matches!(code, 2 | 5 | 0x10 | 0x11) && value != 0,
        _ => false,
    }
}

/// What the consumer thread heard.
struct Heard {
    seen: Vec<Vec<Seen>>,
    /// Per clone, events the generator never causes: the pty handed over a report out of step.
    unexpected: Vec<u64>,
    position_updates: Vec<u64>,
    /// Per clone, frames read in the window, and those of them that moved an axis.
    frames: Vec<u64>,
    position_frames: Vec<u64>,
    last_position: Vec<Option<i32>>,
    motion: [Motion; dsu::MAX_SLOTS],
}

/// Ask a DSU server for every slot's pad data, as a game does once a second.
pub fn subscribe(client: &UdpSocket, to: SocketAddr) {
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
    clones: Vec<File>,
    keys: Vec<u16>,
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
        unexpected: vec![0; clones.len()],
        position_updates: vec![0; clones.len()],
        frames: vec![0; clones.len()],
        position_frames: vec![0; clones.len()],
        last_position: vec![None; clones.len()],
        motion: [Motion::default(); dsu::MAX_SLOTS],
    };
    let mut next_stall = now_ns() + (config.warmup + config.duration / 3).as_nanos() as u64;
    let mut next_subscribe = 0;
    let wait = rustix::time::Timespec {
        tv_sec: 0,
        tv_nsec: 20_000_000,
    };
    // Per clone, whether the frame being read has any event yet, and any axis.
    let mut open = vec![(false, false); clones.len()];
    let mut buffer = [0u8; RECORD_BYTES * 170];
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
                for event in buffer[..size].as_chunks::<RECORD_BYTES>().0 {
                    let i64_at = |at: usize| {
                        let mut bytes = [0u8; 8];
                        bytes.copy_from_slice(&event[at..at + 8]);
                        i64::from_ne_bytes(bytes)
                    };
                    // An input_event's own stamp: wall-clock seconds and microseconds.
                    let stamp_ns = i64_at(0) as u64 * 1_000_000_000 + i64_at(8) as u64 * 1_000;
                    let kind = u16::from_ne_bytes([event[16], event[17]]);
                    let code = u16::from_ne_bytes([event[18], event[19]]);
                    let value = i32::from_ne_bytes([event[20], event[21], event[22], event[23]]);
                    heard.unexpected[index] += u64::from(is_unexpected(&keys, kind, code, value));
                    let (any_event, any_axis) = &mut open[index];
                    if kind == EV_SYN {
                        let counted = measuring.load(Ordering::Relaxed);
                        heard.frames[index] += u64::from(*any_event && counted);
                        heard.position_frames[index] += u64::from(*any_axis && counted);
                        (*any_event, *any_axis) = (false, false);
                    } else {
                        *any_event = true;
                        *any_axis |= kind == EV_ABS;
                    }
                    match kind {
                        EV_KEY => heard.seen[index].push(Seen {
                            code,
                            value,
                            stamp_ns,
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
        let keys = keys.iter().map(|(_, code)| *code).collect();
        spawn("bench game", move || {
            consume(clones, keys, motion_client, point, config, stop, measuring)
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
        run.unexpected_events = heard.unexpected[index];
        run.position_updates = heard.position_updates[index];
        run.clone_frames = heard.frames[index];
        run.position_frames = heard.position_frames[index];
        run.flood = seats[index].flood_counters();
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

/// Seated pads with no loop running: a bench hands a pad its reports and makes the wake itself.
#[derive(Debug)]
pub struct Rig {
    pucks: Vec<Puck>,
    clones: Vec<File>,
    /// Held open: a clone whose game has gone reads as closed.
    _games: Vec<File>,
    pub republisher: Republisher,
}

impl Rig {
    pub fn new(pads: usize, xbox_layout: bool) -> std::io::Result<Rig> {
        let mut rig = Rig {
            pucks: Vec::new(),
            clones: Vec::new(),
            _games: Vec::new(),
            republisher: Republisher::new(Vec::new()),
        };
        let mut seats = Vec::new();
        for index in 0..pads {
            let puck = Puck::open()?;
            let (vpad, clone, game) = seat(index as u32 + 1, &puck, xbox_layout)?;
            rig.pucks.push(puck);
            rig.clones.push(clone);
            rig._games.push(game);
            seats.push(vpad);
        }
        rig.republisher = Republisher::new(seats);
        Ok(rig)
    }

    /// Write a pad's node these reports and wait until its source can read every one.
    pub fn feed(&self, pad: usize, reports: &[[u8; REPORT_BYTES]]) -> std::io::Result<()> {
        let puck = &self.pucks[pad];
        for report in reports {
            rustix::io::write(&puck.master, report)?;
        }
        // A pty hands what was written to its other end from a kernel worker, a moment later.
        let deadline = Instant::now() + Duration::from_secs(1);
        while rustix::io::ioctl_fionread(&puck.tail)? < (reports.len() * REPORT_BYTES) as u64 {
            if Instant::now() > deadline {
                return Err(std::io::Error::other("the pty never delivered the reports"));
            }
            std::hint::spin_loop();
        }
        Ok(())
    }

    /// Read every clone empty, as a game would, and say how many bytes they held.
    pub fn drain(&self) -> usize {
        let mut buffer = [0u8; RECORD_BYTES * 170];
        let mut total = 0;
        for clone in &self.clones {
            while let Ok(size) = rustix::io::read(clone, &mut buffer) {
                if size == 0 {
                    break;
                }
                total += size;
            }
        }
        total
    }
}
