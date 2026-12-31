//! The real republisher between uinput pads and uinput clones; presses and sticks only.

use std::collections::BTreeMap;
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, UNIX_EPOCH};

use danstick_core::profile::Mapping;
use danstick_core::tuning::Tuning;
use danstick_input::clone::{self, IdentityMode};
use danstick_input::reactor::{Reactor, Watched};
use danstick_input::{Pad, Republisher};
use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, Device, EventType, InputEvent, InputId,
    KeyCode, UinputAbsSetup,
};

use crate::alloc;
use crate::common::{
    now_ns, sleep_until, Config, Consumer, PadRun, Point, Rng, Run, Seen, Sent, Streams,
};
use crate::fake::{clone_keys, joined, snapshot, spawn, Counters, FINAL_STICK, LOOP_THREAD};

const VENDOR: u16 = 0x1209;
const PRODUCT: u16 = 0x0B00;
const KEYS: [u16; 8] = [0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13A, 0x13B];
const STICKS: [AbsoluteAxisCode; 4] = [
    AbsoluteAxisCode::ABS_X,
    AbsoluteAxisCode::ABS_Y,
    AbsoluteAxisCode::ABS_RX,
    AbsoluteAxisCode::ABS_RY,
];

/// Whether this machine can make a uinput device at all.
pub fn available() -> bool {
    std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .is_ok()
}

/// Why a point cannot run in this mode, if it cannot.
pub fn unsupported(point: Point) -> Option<&'static str> {
    match point.streams {
        Streams::Buttons | Streams::Sticks => None,
        Streams::Gyro | Streams::Rumble | Streams::All => {
            Some("uinput mode drives presses and sticks only")
        }
    }
}

fn pad_name(index: usize) -> String {
    format!("danstick-bench pad {}", index + 1)
}

fn build(index: usize) -> std::io::Result<VirtualDevice> {
    let mut keys = AttributeSet::<KeyCode>::new();
    for code in KEYS {
        keys.insert(KeyCode::new(code));
    }
    let stick = AbsInfo::new(0, -32768, 32767, 0, 0, 0);
    let name = pad_name(index);
    let id = InputId::new(BusType::BUS_USB, VENDOR, PRODUCT + index as u16, 1);
    let mut builder = VirtualDevice::builder()?
        .name(&name)
        .input_id(id)
        .with_keys(&keys)?;
    for axis in STICKS {
        builder = builder.with_absolute_axis(&UinputAbsSetup::new(axis, stick))?;
    }
    builder.build()
}

fn event_node(device: &mut VirtualDevice) -> std::io::Result<std::path::PathBuf> {
    for _ in 0..100 {
        let found = device.enumerate_dev_nodes_blocking()?.flatten().find(|p| {
            p.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("event"))
        });
        if let Some(path) = found {
            return Ok(path);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(std::io::Error::other("udev never made the pad's node"))
}

/// What the loop thread tells the harness once every pad is seated.
struct Seated {
    clone_nodes: Vec<String>,
    keys: Vec<Option<u16>>,
}

/// The daemon's part: every pad cloned, and `Republisher::forward` on each readable source.
fn serve(
    pads: Vec<Pad>,
    xbox: bool,
    counters: Arc<Counters>,
    stop: Arc<AtomicBool>,
    seated: mpsc::Sender<std::io::Result<Seated>>,
) {
    let mode = if xbox {
        IdentityMode::Xbox360Numbered
    } else {
        IdentityMode::Danstick
    };
    let made = (|| -> std::io::Result<(Republisher, Reactor, Seated)> {
        let mut vpads = Vec::new();
        for (index, pad) in pads.iter().enumerate() {
            let vpad = clone::create(
                pad,
                index as u32 + 1,
                mode,
                &BTreeMap::new(),
                Tuning::default(),
                true,
                &Mapping::default(),
            )
            .map_err(std::io::Error::other)?;
            vpads.push(vpad);
        }
        let keys = clone_keys(vpads.first().and_then(|v| v.translator.as_ref()), &KEYS);
        let mut clone_nodes = Vec::new();
        for vpad in &mut vpads {
            let node = vpad.node();
            clone_nodes.push(node.ok_or_else(|| std::io::Error::other("a clone has no node"))?);
        }
        let reactor = Reactor::new(danstick_daemon::TICK)?;
        for (index, vpad) in vpads.iter().enumerate() {
            reactor.watch(vpad.source.as_fd(), Watched::Source(index))?;
        }
        Ok((
            Republisher::new(vpads),
            reactor,
            Seated { clone_nodes, keys },
        ))
    })();
    let (mut republisher, mut reactor) = match made {
        Ok((republisher, reactor, told)) => {
            let _ = seated.send(Ok(told));
            (republisher, reactor)
        }
        Err(error) => {
            let _ = seated.send(Err(error));
            return;
        }
    };
    while !stop.load(Ordering::Relaxed) {
        let Ok(ready) = reactor.wait() else {
            continue;
        };
        counters.waits.fetch_add(1, Ordering::Relaxed);
        let items: Vec<Watched> = ready.iter().collect();
        for what in items {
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
    republisher.close();
}

fn generate(
    mut devices: Vec<VirtualDevice>,
    keys: Vec<u16>,
    clone_codes: Vec<u16>,
    point: Point,
    config: Config,
    counters: Arc<Counters>,
    stop: Arc<AtomicBool>,
) -> Vec<PadRun> {
    alloc::mark_harness();
    let rate = u64::from(point.rate_hz.max(1));
    let period_ns = 1_000_000_000 / rate;
    let press_every = (rate / u64::from(config.press_hz.max(1))).max(1);
    let mut runs = vec![PadRun::default(); devices.len()];
    let mut rngs: Vec<Rng> = (0..devices.len())
        .map(|index| Rng(0x9E37_79B9_7F4A_7C15 ^ (index as u64 + 1)))
        .collect();
    let mut held: Vec<Option<usize>> = vec![None; devices.len()];
    let mut next = vec![0usize; devices.len()];
    let start = now_ns();
    let mut tick: u64 = 0;
    let sync = InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0);
    while !stop.load(Ordering::Relaxed) {
        sleep_until(start + tick * period_ns);
        for (index, device) in devices.iter_mut().enumerate() {
            let mut frame: Vec<InputEvent> = Vec::with_capacity(6);
            if point.streams.sticks() {
                for axis in STICKS {
                    let value = rngs[index].around(8000);
                    frame.push(InputEvent::new(EventType::ABSOLUTE.0, axis.0, value));
                }
            }
            if !keys.is_empty() && (tick + index as u64 * 7).is_multiple_of(press_every) {
                let (at, value) = match held[index].take() {
                    Some(at) => {
                        next[index] = (at + 1) % keys.len();
                        (at, 0)
                    }
                    None => {
                        held[index] = Some(next[index]);
                        (next[index], 1)
                    }
                };
                frame.push(InputEvent::new(EventType::KEY.0, keys[at], value));
                runs[index].sent.push(Sent {
                    code: clone_codes[at],
                    value,
                    at_ns: now_ns(),
                });
            }
            if frame.is_empty() {
                continue;
            }
            frame.push(sync);
            if device.emit(&frame).is_ok() {
                counters.reports.fetch_add(1, Ordering::Relaxed);
            }
        }
        tick += 1;
    }
    for (index, device) in devices.iter_mut().enumerate() {
        let mut frame = Vec::new();
        if let Some(at) = held[index].take() {
            frame.push(InputEvent::new(EventType::KEY.0, keys[at], 0));
            runs[index].sent.push(Sent {
                code: clone_codes[at],
                value: 0,
                at_ns: now_ns(),
            });
        }
        if point.streams.sticks() {
            let value = i32::from(FINAL_STICK);
            frame.push(InputEvent::new(EventType::ABSOLUTE.0, STICKS[0].0, value));
            runs[index].expected_position = Some(value);
        }
        frame.push(sync);
        let _ = device.emit(&frame);
    }
    // Kept until the daemon has let go of them: dropping a pad here would end its clone's run.
    std::thread::sleep(Duration::from_millis(300));
    runs
}

/// What reading the clones' own nodes found, per pad.
type Heard = Vec<(Vec<Seen>, u64, Option<i32>)>;

fn consume(
    mut clones: Vec<Device>,
    point: Point,
    config: Config,
    stop: Arc<AtomicBool>,
    measuring: Arc<AtomicBool>,
) -> Heard {
    use rustix::event::{poll, PollFd, PollFlags};
    alloc::mark_harness();
    let mut heard: Heard = clones.iter().map(|_| (Vec::new(), 0, None)).collect();
    let mut next_stall = now_ns() + (config.warmup + config.duration / 3).as_nanos() as u64;
    let wait = rustix::time::Timespec {
        tv_sec: 0,
        tv_nsec: 20_000_000,
    };
    loop {
        let stopping = stop.load(Ordering::Relaxed);
        let now = now_ns();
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
                let _ = poll(&mut fds, Some(&wait));
            }
        }
        let mut any = false;
        for (clone, (seen, positions, last)) in clones.iter_mut().zip(heard.iter_mut()) {
            while let Ok(events) = clone.fetch_events() {
                let read_ns = now_ns();
                let mut count = 0;
                for event in events {
                    count += 1;
                    let stamp_ns = event
                        .timestamp()
                        .duration_since(UNIX_EPOCH)
                        .map(|since| since.as_nanos() as u64)
                        .unwrap_or(0);
                    match event.event_type() {
                        EventType::KEY => seen.push(Seen {
                            code: event.code(),
                            value: event.value(),
                            stamp_ns,
                            read_ns,
                        }),
                        EventType::ABSOLUTE => {
                            *positions += u64::from(measuring.load(Ordering::Relaxed));
                            if event.code() == STICKS[0].0 {
                                *last = Some(event.value());
                            }
                        }
                        _ => {}
                    }
                }
                if count == 0 {
                    break;
                }
                any = true;
            }
        }
        if stopping && !any {
            return heard;
        }
    }
}

/// Run one sweep point through real uinput devices.
pub fn run(point: Point, config: &Config) -> std::io::Result<Run> {
    let mut devices = Vec::new();
    let mut pads = Vec::new();
    for index in 0..point.pads {
        let mut device = build(index)?;
        let path = event_node(&mut device)?;
        let event = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        pads.push(Pad {
            syspath: std::path::PathBuf::from(format!("/sys/class/input/{event}")),
            path,
            name: pad_name(index),
            phys: String::new(),
            uniq: String::new(),
            vid: VENDOR,
            pid: PRODUCT + index as u16,
            visible: true,
            motion: None,
        });
        devices.push(device);
    }
    // udev is still writing a new node's permissions for a moment after it appears.
    std::thread::sleep(Duration::from_millis(500));

    let counters = Arc::new(Counters::default());
    let stop_input = Arc::new(AtomicBool::new(false));
    let stop_loop = Arc::new(AtomicBool::new(false));
    let stop_readers = Arc::new(AtomicBool::new(false));
    let measuring = Arc::new(AtomicBool::new(false));
    let (told, seated) = mpsc::channel();
    let daemon = {
        let (counters, stop, xbox) = (Arc::clone(&counters), Arc::clone(&stop_loop), config.xbox);
        spawn(LOOP_THREAD, move || serve(pads, xbox, counters, stop, told))?
    };
    let seated = seated
        .recv()
        .map_err(|_| std::io::Error::other("the loop thread ended before seating"))??;
    let mut clones = Vec::new();
    for node in &seated.clone_nodes {
        let clone = Device::open(node)?;
        clone.set_nonblocking(true)?;
        clones.push(clone);
    }
    let (keys, clone_codes): (Vec<u16>, Vec<u16>) = KEYS
        .iter()
        .zip(&seated.keys)
        .filter_map(|(key, clone)| clone.map(|code| (*key, code)))
        .unzip();
    let consumer = {
        let (config, stop) = (config.clone(), Arc::clone(&stop_readers));
        let measuring = Arc::clone(&measuring);
        spawn("bench game", move || {
            consume(clones, point, config, stop, measuring)
        })?
    };
    let generator = {
        let (config, counters, stop) = (
            config.clone(),
            Arc::clone(&counters),
            Arc::clone(&stop_input),
        );
        spawn("bench pads", move || {
            generate(devices, keys, clone_codes, point, config, counters, stop)
        })?
    };

    std::thread::sleep(config.warmup);
    let before = snapshot(&counters);
    measuring.store(true, Ordering::Relaxed);
    std::thread::sleep(config.duration);
    measuring.store(false, Ordering::Relaxed);
    let after = snapshot(&counters);

    stop_input.store(true, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(200));
    stop_loop.store(true, Ordering::Relaxed);
    joined(daemon, "loop")?;
    let mut runs = joined(generator, "pad")?;
    stop_readers.store(true, Ordering::Relaxed);
    let heard = joined(consumer, "game")?;
    for (run, (seen, positions, last)) in runs.iter_mut().zip(heard) {
        run.seen = seen;
        run.position_updates = positions;
        run.last_position = last;
    }
    Ok(Run {
        pads: runs,
        before,
        after,
        notes: vec!["uinput: the real Republisher::forward and kernel stamps".to_owned()],
    })
}
