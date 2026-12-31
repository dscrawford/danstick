//! How long a game waits on a clone to take its rumble (danstick#70).
//!
//! A game's `EVIOCSFF` on a uinput clone blocks the game's thread until danstick
//! answers `UI_BEGIN_FF_UPLOAD`/`UI_END_FF_UPLOAD`. Through Wine (XInputSetState)
//! that thread may be the one reading input, so the round trip must stay well
//! under a millisecond, quiet or while the pad floods danstick with input.

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use danstick_core::tuning::Tuning;
use danstick_input::clone::{self, Source, VirtualPad};
use danstick_input::reactor::{Reactor, Watched};
use danstick_input::{pad, triton, Republisher};
use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, Device, EventType, FFEffectData, InputEvent,
    InputId, KeyCode, UinputAbsSetup,
};

/// The budget for one update and play, at the 99th percentile.
const BUDGET_MS: f64 = 1.0;
const PHASE: Duration = Duration::from_millis(1500);
/// How often the game sets its rumble: faster than any frame.
const GAME_PERIOD: Duration = Duration::from_millis(2);

fn uinput_available() -> bool {
    std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .is_ok()
}

macro_rules! needs_uinput {
    () => {
        if !uinput_available() {
            assert!(
                std::env::var_os("DANSTICK_REQUIRE_UINPUT").is_none(),
                "/dev/uinput is not writable and DANSTICK_REQUIRE_UINPUT is set"
            );
            eprintln!("skipping: /dev/uinput is not writable");
            return;
        }
    };
}

fn level(level: u16) -> FFEffectData {
    FFEffectData {
        direction: 0,
        trigger: evdev::FFTrigger::default(),
        replay: evdev::FFReplay {
            length: 0,
            delay: 0,
        },
        kind: evdev::FFEffectKind::Rumble {
            strong_magnitude: level,
            weak_magnitude: level,
        },
    }
}

/// The daemon's loop (`danstick serve`) over `pads`, on its own thread, until `stop`.
fn serve(pads: Vec<VirtualPad>, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<Vec<VirtualPad>> {
    std::thread::spawn(move || {
        let mut reactor = Reactor::new(Duration::from_millis(20)).expect("a reactor");
        for (index, vpad) in pads.iter().enumerate() {
            reactor
                .watch(vpad.source.as_fd(), Watched::Source(index))
                .expect("watch the pad");
            reactor
                .watch(vpad.clone.as_fd(), Watched::Clone(index))
                .expect("watch the clone");
        }
        let mut republisher = Republisher::new(pads);
        while !stop.load(Ordering::Relaxed) {
            let Ok(ready) = reactor.wait() else {
                continue;
            };
            for what in ready.iter() {
                match what {
                    Watched::Source(index) => {
                        let _ = republisher.forward(index);
                        reactor.arm_flush(republisher.flush_positions());
                    }
                    Watched::Clone(index) => republisher.feedback(index),
                    Watched::Tick => {
                        reactor.take_tick();
                        republisher.flush_debounce();
                        republisher.tick_rumble();
                    }
                    Watched::Flush => {
                        reactor.take_flush();
                        reactor.arm_flush(republisher.flush_positions());
                    }
                    _ => {}
                }
            }
        }
        std::mem::take(&mut republisher.pads)
    })
}

/// What one phase cost the game, in ms per update + play.
struct Cost {
    sorted: Vec<f64>,
}

impl Cost {
    fn at(&self, fraction: f64) -> f64 {
        self.sorted[((self.sorted.len() - 1) as f64 * fraction).round() as usize]
    }

    fn line(&self, phase: &str) -> String {
        format!(
            "{phase}: n={} p50={:.3} p99={:.3} max={:.3} ms",
            self.sorted.len(),
            self.at(0.5),
            self.at(0.99),
            self.at(1.0)
        )
    }
}

/// A game on `node` re-setting one effect every [`GAME_PERIOD`], one batch of samples per phase.
struct Game {
    phases: mpsc::Receiver<Cost>,
    next: mpsc::Sender<bool>,
    handle: std::thread::JoinHandle<()>,
}

impl Game {
    fn start(node: String) -> Game {
        let (next, go) = mpsc::channel::<bool>();
        let (tell, phases) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let mut game = open_as_a_game(&node);
            let mut effect = game.upload_ff_effect(level(1)).expect("an effect");
            effect.play(1).expect("play");
            let mut now = 1u16;
            // Each `true` is a phase to time; `false` lets go of the effect and ends.
            while go.recv() == Ok(true) {
                let mut sorted = Vec::new();
                let started = Instant::now();
                while started.elapsed() < PHASE {
                    now = now.wrapping_add(977) | 1;
                    let sent = Instant::now();
                    // As SDL's rumble does: the same effect updated, then played again.
                    effect.update(level(now)).expect("an update");
                    effect.play(1).expect("a play");
                    sorted.push(sent.elapsed().as_secs_f64() * 1000.0);
                    std::thread::sleep(GAME_PERIOD);
                }
                sorted.sort_by(f64::total_cmp);
                let _ = tell.send(Cost { sorted });
            }
            drop(effect);
        });
        Game {
            phases,
            next,
            handle,
        }
    }

    fn phase(&self) -> Cost {
        self.next.send(true).expect("the game");
        self.phases
            .recv_timeout(PHASE * 20)
            .expect("the game's phase never ended: an upload went unanswered")
    }

    fn end(self) {
        let _ = self.next.send(false);
        self.handle.join().expect("the game");
    }
}

fn open_as_a_game(node: &str) -> Device {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match Device::open(node) {
            Ok(device) => return device,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Err(error) => panic!("open the clone {node}: {error}"),
        }
    }
}

/// Phases while `input` is set to each rate (reports per second, 0 for none), with the clone answering.
fn costs(game: &Game, input: &AtomicU64, rates: &[u64]) -> Vec<(u64, Cost)> {
    rates
        .iter()
        .map(|&rate| {
            input.store(rate, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(50));
            (rate, game.phase())
        })
        .collect()
}

fn check(kind: &str, costs: &[(u64, Cost)]) {
    for (rate, cost) in costs {
        eprintln!("FF UPLOAD {kind} {}", cost.line(&format!("input {rate}/s")));
    }
    for (rate, cost) in costs {
        assert!(
            cost.at(0.99) < BUDGET_MS,
            "{kind}: with input at {rate}/s a game's rumble update waited {}",
            cost.line("p99 over budget")
        );
    }
}

// -- a Steam Controller Puck: a pty in place of its hidraw node -----------------

struct FakeHidraw {
    master: std::fs::File,
    slave: PathBuf,
}

fn fake_hidraw() -> Option<FakeHidraw> {
    use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
    use rustix::termios::{tcgetattr, tcsetattr, OptionalActions};
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).ok()?;
    grantpt(&master).ok()?;
    unlockpt(&master).ok()?;
    let name = ptsname(&master, Vec::new()).ok()?;
    let mut attrs = tcgetattr(&master).ok()?;
    attrs.make_raw();
    tcsetattr(&master, OptionalActions::Now, &attrs).ok()?;
    Some(FakeHidraw {
        master: std::fs::File::from(master),
        slave: PathBuf::from(name.to_string_lossy().into_owned()),
    })
}

/// A Puck's state report with the left stick at `x`.
fn state_report(x: i16) -> Vec<u8> {
    let mut report = vec![0x42, 0];
    report.extend_from_slice(&0u32.to_le_bytes());
    for value in [0, 0, x, 0, 0, 0i16] {
        report.extend_from_slice(&value.to_le_bytes());
    }
    report.resize(54, 0);
    report
}

/// The Puck's radio: state reports at `rate` a second, and whatever danstick writes it read away.
fn puck_radio(
    mut master: std::fs::File,
    rate: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<usize> {
    rustix::fs::fcntl_setfl(&master, rustix::fs::OFlags::NONBLOCK).expect("non-blocking");
    std::thread::spawn(move || {
        let mut written = Vec::new();
        let mut buffer = [0u8; 4096];
        let mut x = 0i16;
        while !stop.load(Ordering::Relaxed) {
            while let Ok(size) = master.read(&mut buffer) {
                if size == 0 {
                    break;
                }
                written.extend_from_slice(&buffer[..size]);
            }
            let per_second = rate.load(Ordering::Relaxed);
            if per_second == 0 {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            x = x.wrapping_add(7919);
            let _ = master.write_all(&state_report(x));
            std::thread::sleep(Duration::from_micros(1_000_000 / per_second));
        }
        written
            .chunks(10)
            .filter(|report| report[0] == 0x80)
            .count()
    })
}

/// danstick#70: a game re-setting a Puck seat's rumble every 2 ms waits under 1 ms
/// each time, with the pad quiet, at its own 250 reports a second, and at 1 kHz.
#[test]
fn a_games_rumble_update_on_a_puck_seat_never_waits_a_millisecond() {
    needs_uinput!();
    let Some(fake) = fake_hidraw() else {
        eprintln!("skipping: no usable /dev/ptmx here");
        return;
    };
    let source = triton::Source::open(&fake.slave).expect("open the pty as a Puck");
    let found = pad::Pad {
        path: fake.slave.clone(),
        name: "danstick test Puck".to_owned(),
        phys: String::new(),
        uniq: String::new(),
        vid: 0x28de,
        pid: 0x1304,
        syspath: PathBuf::new(),
        visible: true,
        motion: None,
    };
    let mut vpad = clone::create_on_uinput(
        &found,
        1,
        Tuning::default(),
        Source::Triton(Box::new(source)),
    )
    .expect("a clone");
    clone::nonblocking(&vpad.clone).expect("non-blocking");
    let node = vpad.node().expect("the clone's node");

    let stop = Arc::new(AtomicBool::new(false));
    let rate = Arc::new(AtomicU64::new(0));
    let radio = puck_radio(fake.master, rate.clone(), stop.clone());
    let daemon = serve(vec![vpad], stop.clone());
    let game = Game::start(node);
    let costs = costs(&game, &rate, &[0, 250, 1000]);
    game.end();
    std::thread::sleep(Duration::from_millis(100));
    stop.store(true, Ordering::Relaxed);
    let pads = daemon.join().expect("the loop");
    let reports = radio.join().expect("the radio");
    eprintln!("FF UPLOAD puck: {reports} rumble reports reached the pad");

    check("puck", &costs);
    assert!(reports > 0, "no rumble reached the Puck");
    assert_eq!(
        pads[0].effect_counts().0,
        0,
        "the game's effect outlived it"
    );
}

// -- an evdev pad whose driver takes 8 ms over every effect ---------------------

#[derive(Default)]
struct Driver {
    uploads: AtomicU64,
    erases: AtomicU64,
}

/// A rumbling pad, its driver answering slowly on a thread; a handle to move its stick with.
fn slow_pad(slow: Duration, stop: Arc<AtomicBool>) -> (pad::Pad, std::fs::File, Arc<Driver>) {
    let mut keys = AttributeSet::<KeyCode>::new();
    keys.insert(KeyCode::BTN_SOUTH);
    let mut ff = AttributeSet::<evdev::FFEffectCode>::new();
    ff.insert(evdev::FFEffectCode::FF_RUMBLE);
    let stick = AbsInfo::new(0, -32768, 32767, 16, 128, 0);
    let mut builder = VirtualDevice::builder()
        .expect("open /dev/uinput")
        .name("danstick test slow rumbling pad")
        .input_id(InputId::new(BusType::BUS_USB, 0x045E, 0x028E, 0x0110))
        .with_keys(&keys)
        .expect("keys")
        .with_ff(&ff)
        .expect("ff")
        .with_ff_effects_max(4);
    for axis in [AbsoluteAxisCode::ABS_X, AbsoluteAxisCode::ABS_Y] {
        builder = builder
            .with_absolute_axis(&UinputAbsSetup::new(axis, stick))
            .expect("stick");
    }
    let mut device = builder.build().expect("build the pad");
    std::thread::sleep(Duration::from_millis(500));
    let wanted: Vec<String> = device
        .enumerate_dev_nodes_blocking()
        .expect("its nodes")
        .filter_map(Result::ok)
        .map(|node| node.display().to_string())
        .collect();
    let found = pad::discover(pad::Filter::default())
        .expect("discover")
        .into_iter()
        .find(|found| wanted.contains(&found.path.display().to_string()))
        .expect("the pad discovered");
    clone::nonblocking(&device).expect("non-blocking");
    let mover: std::fs::File = device
        .as_fd()
        .try_clone_to_owned()
        .expect("a second handle")
        .into();
    let driver = Arc::new(Driver::default());
    let counts = driver.clone();
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let Ok(events) = device.fetch_events() else {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            };
            let events: Vec<InputEvent> = events.collect();
            for event in events {
                match event.destructure() {
                    evdev::EventSummary::UInput(request, evdev::UInputCode::UI_FF_UPLOAD, _) => {
                        let mut upload = device.process_ff_upload(request).expect("an upload");
                        std::thread::sleep(slow);
                        counts.uploads.fetch_add(1, Ordering::Relaxed);
                        upload.set_retval(0);
                    }
                    evdev::EventSummary::UInput(request, evdev::UInputCode::UI_FF_ERASE, _) => {
                        let mut erase = device.process_ff_erase(request).expect("an erase");
                        counts.erases.fetch_add(1, Ordering::Relaxed);
                        erase.set_retval(0);
                    }
                    _ => {}
                }
            }
        }
    });
    (found, mover, driver)
}

/// The pad's stick moved `rate` times a second, written on its uinput side as its driver would.
fn stick_mover(
    mut mover: std::fs::File,
    rate: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut x = 0i16;
        while !stop.load(Ordering::Relaxed) {
            let per_second = rate.load(Ordering::Relaxed);
            if per_second == 0 {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            x = x.wrapping_add(7919);
            let mut bytes = Vec::with_capacity(48);
            for (kind, code, value) in [(EventType::ABSOLUTE.0, 0u16, i32::from(x)), (0, 0, 0)] {
                bytes.extend_from_slice(&[0; 16]);
                bytes.extend_from_slice(&kind.to_ne_bytes());
                bytes.extend_from_slice(&code.to_ne_bytes());
                bytes.extend_from_slice(&value.to_ne_bytes());
            }
            let _ = mover.write_all(&bytes);
            std::thread::sleep(Duration::from_micros(1_000_000 / per_second));
        }
    })
}

/// danstick#70: the same game on a seat whose pad's driver takes 8 ms over each
/// effect; and an update reaches that pad as an update, never an erase and upload.
#[test]
fn a_games_rumble_update_on_a_slow_evdev_pad_never_waits_a_millisecond() {
    needs_uinput!();
    let stop = Arc::new(AtomicBool::new(false));
    let (found, mover, driver) = slow_pad(Duration::from_millis(8), stop.clone());
    let mut vpad = clone::create(
        &found,
        1,
        clone::IdentityMode::Mirror,
        &std::collections::BTreeMap::new(),
        Tuning::default(),
        false,
        &danstick_core::profile::Mapping::default(),
    )
    .expect("a clone");
    vpad.source.set_nonblocking(true).expect("non-blocking");
    clone::nonblocking(&vpad.clone).expect("non-blocking");
    let node = vpad.node().expect("the clone's node");

    let rate = Arc::new(AtomicU64::new(0));
    let sticks = stick_mover(mover, rate.clone(), stop.clone());
    let daemon = serve(vec![vpad], stop.clone());
    let game = Game::start(node);
    let costs = costs(&game, &rate, &[0, 250, 1000]);
    let erased_while_playing = driver.erases.load(Ordering::Relaxed);
    game.end();
    std::thread::sleep(Duration::from_millis(300));
    stop.store(true, Ordering::Relaxed);
    let _pads = daemon.join().expect("the loop");
    sticks.join().expect("the sticks");
    let uploads = driver.uploads.load(Ordering::Relaxed);
    eprintln!(
        "FF UPLOAD evdev: the pad's driver took {uploads} uploads, {erased_while_playing} erases while the game played"
    );

    check("evdev", &costs);
    assert!(uploads > 0, "no rumble reached the pad");
    assert_eq!(
        erased_while_playing, 0,
        "an update of the game's one effect was made on the pad by erasing it"
    );
}
