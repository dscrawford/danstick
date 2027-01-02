//! Real daemon journey: DANSTICK_ONLY_DEVICE isolates the test, and signatures go to prompted
//! first.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, EventType, InputEvent, InputId, KeyCode,
    UinputAbsSetup,
};
use serde_json::Value;

const PAD_VID: u16 = 0x1209;
const FIRST_KEY: u16 = 0x130;
const KEY_COUNT: u16 = 16;

#[derive(Clone, Copy)]
struct PadId {
    name: &'static str,
    pid: u16,
    only: &'static str,
}

const JOURNEY: PadId = PadId {
    name: "DANSTICK RSTESTJOURNEY",
    pid: 0x0003,
    only: "RSTESTJOURNEY",
};
const HOSTILE: PadId = PadId {
    name: "DANSTICK RSTESTHOSTILE",
    pid: 0x0004,
    only: "RSTESTHOSTILE",
};
const SLEEPER: PadId = PadId {
    name: "DANSTICK RSTESTSLEEPER",
    pid: 0x0005,
    only: "RSTESTSLEEPER",
};
/// Its own name: two journeys sharing one saw each other's pad when they overlapped.
const NOSEAT: PadId = PadId {
    name: "DANSTICK RSTESTNOSEAT",
    pid: 0x10f4,
    only: "RSTESTNOSEAT",
};

const JOINER: PadId = PadId {
    name: "DANSTICK RSTESTSOLOSEAT",
    pid: 0x0006,
    only: "RSTESTSOLOSEAT",
};
const TUNER: PadId = PadId {
    name: "DANSTICK RSTESTTUNER",
    pid: 0x0007,
    only: "RSTESTTUNER",
};
const REBIND: PadId = PadId {
    name: "DANSTICK RSTESTREBIND one",
    pid: 0x0008,
    only: "RSTESTREBIND",
};
const MIRRORED: PadId = PadId {
    name: "DANSTICK RSTESTMIRROR pad",
    pid: 0x000a,
    only: "RSTESTMIRROR",
};
const UNSEATED: PadId = PadId {
    name: "DANSTICK RSTESTUNSEAT",
    pid: 0x000b,
    only: "RSTESTUNSEAT",
};
const FRESH: PadId = PadId {
    name: "DANSTICK RSTESTFRESH",
    pid: 0x000c,
    only: "RSTESTFRESH",
};
const KEYSEAT: PadId = PadId {
    name: "DANSTICK RSTESTKEYSEAT",
    pid: 0x000e,
    only: "RSTESTKEYSEAT",
};
/// Two pads behind one filter, so the second can appear after the session opens.
const LATE_FIRST: PadId = PadId {
    name: "DANSTICK RSTESTLATE one",
    pid: 0x000f,
    only: "RSTESTLATE",
};
const LATE_SECOND: PadId = PadId {
    name: "DANSTICK RSTESTLATE two",
    pid: 0x0010,
    only: "RSTESTLATE",
};
/// A seat claimed under a hold longer than the default.
const HOLDER: PadId = PadId {
    name: "DANSTICK RSTESTHOLD",
    pid: 0x0012,
    only: "RSTESTHOLD",
};
/// Two pads behind one filter, for two people holding at the same time.
const PAIR_FIRST: PadId = PadId {
    name: "DANSTICK RSTESTPAIR one",
    pid: 0x0013,
    only: "RSTESTPAIR",
};
const PAIR_SECOND: PadId = PadId {
    name: "DANSTICK RSTESTPAIR two",
    pid: 0x0014,
    only: "RSTESTPAIR",
};
/// Two more, for two holds that both run all the way to a claim.
const BOTH_FIRST: PadId = PadId {
    name: "DANSTICK RSTESTBOTH one",
    pid: 0x0015,
    only: "RSTESTBOTH",
};
const BOTH_SECOND: PadId = PadId {
    name: "DANSTICK RSTESTBOTH two",
    pid: 0x0016,
    only: "RSTESTBOTH",
};
/// And two for somebody joining while somebody else is already playing.
const JOIN_FIRST: PadId = PadId {
    name: "DANSTICK RSTESTJOIN one",
    pid: 0x001d,
    only: "RSTESTJOIN",
};
const JOIN_SECOND: PadId = PadId {
    name: "DANSTICK RSTESTJOIN two",
    pid: 0x001e,
    only: "RSTESTJOIN",
};
/// And two for the last seat going to one of two holds that finished together.
const LAST_FIRST: PadId = PadId {
    name: "DANSTICK RSTESTLAST one",
    pid: 0x001b,
    only: "RSTESTLAST",
};
const LAST_SECOND: PadId = PadId {
    name: "DANSTICK RSTESTLAST two",
    pid: 0x001c,
    only: "RSTESTLAST",
};
/// And two for a pad arriving while another is already holding.
const ARRIVE_FIRST: PadId = PadId {
    name: "DANSTICK RSTESTCOME one",
    pid: 0x0019,
    only: "RSTESTCOME",
};
const ARRIVE_SECOND: PadId = PadId {
    name: "DANSTICK RSTESTCOME two",
    pid: 0x001a,
    only: "RSTESTCOME",
};
/// Two stream pads arriving: one nobody holds, then one somebody presses.
const SILENT_ARRIVAL: PadId = PadId {
    name: "DANSTICK RSTESTSILENT one",
    pid: 0x0039,
    only: "RSTESTSILENT",
};
const PRESSED_ARRIVAL: PadId = PadId {
    name: "DANSTICK RSTESTSILENT two",
    pid: 0x003a,
    only: "RSTESTSILENT",
};
/// And two for two holds that finish inside one tick.
const TICK_FIRST: PadId = PadId {
    name: "DANSTICK RSTESTTICK one",
    pid: 0x0017,
    only: "RSTESTTICK",
};
const TICK_SECOND: PadId = PadId {
    name: "DANSTICK RSTESTTICK two",
    pid: 0x0018,
    only: "RSTESTTICK",
};
const BINDER: PadId = PadId {
    name: "DANSTICK RSTESTBIND",
    pid: 0x0011,
    only: "RSTESTBIND",
};
/// A pad with a Deck's keys: xpad's buttons, the d-pad as keys, and hid-steam's four grips.
const GRIPPER: PadId = PadId {
    name: "DANSTICK RSTESTGRIP",
    pid: 0x0038,
    only: "RSTESTGRIP",
};
/// A Valve-vendor pad beside a Valve-vendor keyboard, the Puck's lizard shape.
const SIBLING: PadId = PadId {
    name: "DANSTICK RSTESTSIB pad",
    pid: 0x0f00,
    only: "RSTESTSIB",
};
const SIBLING_KEYBOARD_NAME: &str = "DANSTICK RSTESTSIB keyboard";
/// The same shape, for a space bar already held on the lizard keyboard when its pad appears.
const LIZARD: PadId = PadId {
    name: "DANSTICK RSTESTLIZARD pad",
    pid: 0x0f04,
    only: "RSTESTLIZARD",
};
const LIZARD_KEYBOARD_NAME: &str = "DANSTICK RSTESTLIZARD keyboard";
/// A keyboard with no pad anywhere near it: the desk's own.
const DESK: PadId = PadId {
    name: "DANSTICK RSTESTDESK pad",
    pid: 0x0f02,
    only: "RSTESTDESK",
};
const DESK_KEYBOARD_NAME: &str = "DANSTICK RSTESTDESK keyboard";
/// Four pads for the seated-player latency measurement.
const LATENCY: PadId = PadId {
    name: "DANSTICK RSTESTPRESSTIME a",
    pid: 0x0f10,
    only: "RSTESTPRESSTIME",
};
/// Four pads for a press made during somebody else's claim.
const MIDCLAIM: PadId = PadId {
    name: "DANSTICK RSTESTMIDCLAIM a",
    pid: 0x0f20,
    only: "RSTESTMIDCLAIM",
};
/// Four pads for the order a seat is announced in.
const STATEFIRST: PadId = PadId {
    name: "DANSTICK RSTESTSTATEFIRST a",
    pid: 0x0f30,
    only: "RSTESTSTATEFIRST",
};

/// A pad whose daemon changes identity under it.
const SWITCH: PadId = PadId {
    name: "DANSTICK RSTESTSWITCH",
    pid: 0x0f40,
    only: "RSTESTSWITCH",
};

/// Four pads held one after another, for how late each claim lands.
const PROMPT: PadId = PadId {
    name: "DANSTICK RSTESTPROMPT a",
    pid: 0x0f60,
    only: "RSTESTPROMPT",
};

/// A seated pad in the picker, then a launch that reserves the rest.
const EXEC_RESERVE: PadId = PadId {
    name: "DANSTICK RSTESTEXECRES",
    pid: 0x0f50,
    only: "RSTESTEXECRES",
};

/// Fixed slots, standing before anybody holds a button.
const FIXED: PadId = PadId {
    name: "DANSTICK RSTESTFIXED",
    pid: 0x0f70,
    only: "RSTESTFIXED",
};

/// Slots chosen on a running daemon, and a slot destroyed as its player leaves.
const SLOTSWITCH: PadId = PadId {
    name: "DANSTICK RSTESTSLOTSWITCH",
    pid: 0x0f80,
    only: "RSTESTSLOTSWITCH",
};

/// A Nintendo-labelled pad (its name says Pro Controller), kept by label.
const LABELLED: PadId = PadId {
    name: "DANSTICK RSTESTLABELLED Pro Controller",
    pid: 0x0f90,
    only: "RSTESTLABELLED",
};

/// Four distinct pads under one test's own filter, so tests running beside it
/// cannot see them.
fn four_pads(id: PadId) -> Vec<TestPad> {
    ["a", "b", "c", "d"]
        .iter()
        .enumerate()
        .map(|(at, letter)| {
            TestPad::with_id(
                &format!("DANSTICK {} {letter}", id.only),
                0x1209,
                id.pid + at as u16,
            )
        })
        .collect()
}

/// What the keyboard's seat calls itself, in `claim` and in `state`.
const KEYBOARD_SEAT_NAME: &str = "Keyboard and Mouse";
/// No pad is made for this one; the daemon under test only needs a filter.
const FOLLOWER: PadId = PadId {
    name: "DANSTICK RSTESTFOLLOW",
    pid: 0x000d,
    only: "RSTESTFOLLOW",
};
/// Steam's virtual gamepad, by id; the name only has to pass the test filter.
const MIRROR_NAME: &str = "DANSTICK RSTESTMIRROR X-Box 360 pad 0";
const MIRROR_VID: u16 = 0x28de;
const MIRROR_PID: u16 = 0x11ff;

fn signature(id: PadId) -> String {
    format!("{PAD_VID:04x}:{:04x}:{}", id.pid, id.name)
}

/// Whether a journey can run; under DANSTICK_REQUIRE_UINPUT=1 (CI) a skip is a failure.
/// A journey that can arms a 60 s watchdog.
fn uinput_writable() -> bool {
    let writable = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .is_ok();
    assert!(
        writable || std::env::var("DANSTICK_REQUIRE_UINPUT").as_deref() != Ok("1"),
        "/dev/uinput is not writable and DANSTICK_REQUIRE_UINPUT=1: the journeys would not run"
    );
    if writable {
        watchdog(Duration::from_secs(60));
    }
    writable
}

/// Abort the run, naming the test (libtest's name for its thread), if it outlives `budget`.
fn watchdog(budget: Duration) {
    use std::io::Write;
    use std::sync::mpsc;
    thread_local!(static ARMED: std::cell::RefCell<Option<mpsc::Sender<()>>> = const { std::cell::RefCell::new(None) });
    let name = std::thread::current()
        .name()
        .unwrap_or("a journey")
        .to_owned();
    let (armed, disarmed) = mpsc::channel();
    std::thread::spawn(move || {
        if disarmed.recv_timeout(budget) == Err(mpsc::RecvTimeoutError::Timeout) {
            // Not eprintln!: that is captured with the test, and lost with the abort.
            let _ = writeln!(
                std::io::stderr(),
                "HUNG: {name} ran past {}s; aborting the run",
                budget.as_secs()
            );
            std::process::abort();
        }
    });
    ARMED.with(|slot| *slot.borrow_mut() = Some(armed));
}

struct LiveGuard {
    path: PathBuf,
    added: bool,
    signature: String,
}

impl LiveGuard {
    fn new(id: PadId) -> LiveGuard {
        LiveGuard::for_signature(signature(id))
    }

    fn for_signature(signature: String) -> LiveGuard {
        let base = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_owned());
        let path = Path::new(&base).join("danstick").join("prompted");
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        let mut added = false;
        if !existing.lines().any(|line| line.trim() == signature) {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if std::fs::write(&path, format!("{existing}{signature}\n")).is_ok() {
                added = true;
            }
        }
        LiveGuard {
            path,
            added,
            signature,
        }
    }
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        if !self.added {
            return;
        }
        let Ok(existing) = std::fs::read_to_string(&self.path) else {
            return;
        };
        let kept: String = existing
            .lines()
            .filter(|line| !line.trim().is_empty() && line.trim() != self.signature)
            .map(|line| format!("{line}\n"))
            .collect();
        let _ = std::fs::write(&self.path, kept);
    }
}

struct TestPad {
    device: VirtualDevice,
}

impl TestPad {
    fn new(id: PadId) -> TestPad {
        TestPad::with_id(id.name, PAD_VID, id.pid)
    }

    /// A Deck's keys, its back buttons on hid-steam's grip codes 0x224..0x227.
    fn with_grips(id: PadId) -> TestPad {
        let codes = (FIRST_KEY..FIRST_KEY + KEY_COUNT).chain(0x220..0x228);
        TestPad::with_keys(id.name, PAD_VID, id.pid, codes)
    }

    fn with_id(name: &str, vid: u16, pid: u16) -> TestPad {
        TestPad::with_keys(name, vid, pid, FIRST_KEY..FIRST_KEY + KEY_COUNT)
    }

    fn with_keys(name: &str, vid: u16, pid: u16, codes: impl Iterator<Item = u16>) -> TestPad {
        TestPad::build(name, vid, pid, codes, false)
    }

    /// A pad with rumble motors; whoever holds it answers its driver's side with [`Self::answer_ff`].
    fn rumbling(name: &str, vid: u16, pid: u16) -> TestPad {
        let pad = TestPad::build(name, vid, pid, FIRST_KEY..FIRST_KEY + KEY_COUNT, true);
        danstick_input::clone::nonblocking(&pad.device).expect("non-blocking");
        pad
    }

    /// Play the pad's driver: take every effect upload and erase waiting; how many there were.
    fn answer_ff(&mut self) -> usize {
        let Ok(events) = self.device.fetch_events() else {
            return 0;
        };
        let events: Vec<InputEvent> = events.collect();
        let mut answered = 0;
        for event in events {
            if let evdev::EventSummary::UInput(request, code, _) = event.destructure() {
                match code {
                    evdev::UInputCode::UI_FF_UPLOAD => {
                        if let Ok(mut upload) = self.device.process_ff_upload(request) {
                            upload.set_retval(0);
                            answered += 1;
                        }
                    }
                    evdev::UInputCode::UI_FF_ERASE => {
                        if let Ok(mut erase) = self.device.process_ff_erase(request) {
                            erase.set_retval(0);
                        }
                    }
                    _ => {}
                }
            }
        }
        answered
    }

    /// Both sticks somewhere else, as one frame.
    fn jitter(&mut self, seed: &mut u32) {
        let mut frame = Vec::with_capacity(5);
        for axis in [
            AbsoluteAxisCode::ABS_X,
            AbsoluteAxisCode::ABS_Y,
            AbsoluteAxisCode::ABS_RX,
            AbsoluteAxisCode::ABS_RY,
        ] {
            *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            frame.push(InputEvent::new(
                EventType::ABSOLUTE.0,
                axis.0,
                (*seed >> 16) as i32 & 0xFF,
            ));
        }
        frame.push(InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0));
        self.device.emit(&frame).expect("emit");
    }

    fn build(
        name: &str,
        vid: u16,
        pid: u16,
        codes: impl Iterator<Item = u16>,
        rumbles: bool,
    ) -> TestPad {
        let mut keys = AttributeSet::<KeyCode>::new();
        for code in codes {
            keys.insert(KeyCode::new(code));
        }
        let stick = AbsInfo::new(128, 0, 255, 0, 0, 0);
        let hat = AbsInfo::new(0, -1, 1, 0, 0, 0);
        let builder = VirtualDevice::builder()
            .expect("uinput")
            .name(name)
            .input_id(InputId::new(BusType::BUS_USB, vid, pid, 1))
            .with_keys(&keys)
            .expect("keys")
            .with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode::ABS_X, stick))
            .expect("x")
            .with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode::ABS_Y, stick))
            .expect("y")
            .with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode::ABS_RX, stick))
            .expect("rx")
            .with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode::ABS_RY, stick))
            .expect("ry")
            .with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode::ABS_HAT0X, hat))
            .expect("hat x")
            .with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode::ABS_HAT0Y, hat))
            .expect("hat y");
        let builder = if rumbles {
            let mut ff = AttributeSet::<evdev::FFEffectCode>::new();
            ff.insert(evdev::FFEffectCode::FF_RUMBLE);
            builder.with_ff(&ff).expect("ff").with_ff_effects_max(4)
        } else {
            builder
        };
        let device = builder.build().expect("a virtual pad");
        std::thread::sleep(Duration::from_millis(500));
        TestPad { device }
    }

    fn emit(&mut self, kind: u16, code: u16, value: i32) {
        let events = [
            InputEvent::new(kind, code, value),
            InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
        ];
        self.device.emit(&events).expect("emit");
    }

    fn hold(&mut self, code: u16, seconds: f64) {
        self.emit(EventType::KEY.0, code, 1);
        std::thread::sleep(Duration::from_secs_f64(seconds));
        self.emit(EventType::KEY.0, code, 0);
    }

    fn tap(&mut self, code: u16) {
        self.hold(code, 0.1);
    }

    fn push_hat_right(&mut self) {
        self.emit(EventType::ABSOLUTE.0, 0x10, 1);
        std::thread::sleep(Duration::from_millis(150));
        self.emit(EventType::ABSOLUTE.0, 0x10, 0);
        std::thread::sleep(Duration::from_millis(150));
    }
}

struct Daemon {
    child: Child,
    sock: UnixStream,
    events: Vec<Value>,
    buffer: Vec<u8>,
    runtime: PathBuf,
    profiles: PathBuf,
}

impl Daemon {
    fn start(root: &Path, id: PadId) -> Daemon {
        Daemon::start_with(root, id, &[])
    }

    fn start_with(root: &Path, id: PadId, extra: &[&str]) -> Daemon {
        Daemon::start_with_env(root, id, extra, &[])
    }

    /// The daemon's own log, in this test's root, where a made clone is said out loud.
    fn start_logging(root: &Path, id: PadId) -> Daemon {
        Daemon::spawn(root, id, &[], &[], Some(&root.join("daemon.log")))
    }

    fn start_with_env(root: &Path, id: PadId, extra: &[&str], env: &[(&str, &str)]) -> Daemon {
        Daemon::spawn(root, id, extra, env, None)
    }

    fn spawn(
        root: &Path,
        id: PadId,
        extra: &[&str],
        env: &[(&str, &str)],
        log: Option<&Path>,
    ) -> Daemon {
        let runtime = root.join("run");
        let config = root.join("config");
        let profiles = root.join("devices");
        for dir in [&runtime, &config, &profiles] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        let child = Command::new(env!("CARGO_BIN_EXE_danstick-rs"))
            .arg("serve")
            .args(extra)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_DATA_HOME", root.join("data"))
            .env("DANSTICK_PROFILE_DIR", &profiles)
            .env("DANSTICK_SDL_DB", root.join("sdl_controllers.txt"))
            .env("DANSTICK_ONLY_DEVICE", id.only)
            .env("DANSTICK_NO_AUTOSETUP", "1")
            .env("DANSTICK_DSU_PORT", "0")
            .env("DANSTICK_CEMU_DIR", root.join("cemu"))
            .env("DANSTICK_ARES_SETTINGS", root.join("nowhere/ares.bml"))
            .env("DANSTICK_RYUJINX_CONFIG", root.join("nowhere/Config.json"))
            .env("RUST_LOG", "info,danstick_daemon=debug")
            .envs(env.iter().copied())
            .stdout(Stdio::null())
            .stderr(match log {
                Some(path) => Stdio::from(std::fs::File::create(path).expect("a log")),
                None => Stdio::inherit(),
            })
            .spawn()
            .expect("spawn the daemon");
        let socket = runtime.join("danstick").join("danstick.sock");
        let mut sock = None;
        for _ in 0..50 {
            if let Ok(stream) = UnixStream::connect(&socket) {
                sock = Some(stream);
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let sock = sock.expect("the daemon never came up");
        sock.set_read_timeout(Some(Duration::from_millis(100)))
            .expect("timeout");
        let mut daemon = Daemon {
            child,
            sock,
            events: Vec::new(),
            buffer: Vec::new(),
            runtime,
            profiles,
        };
        daemon.pump(0.5);
        daemon
    }

    fn pump(&mut self, seconds: f64) {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds);
        let mut chunk = [0u8; 65536];
        while Instant::now() < deadline {
            match self.sock.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => self.buffer.extend_from_slice(&chunk[..count]),
                Err(_) => continue,
            }
            while let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                if let Ok(value) = serde_json::from_slice::<Value>(&line[..line.len() - 1]) {
                    self.events.push(value);
                }
            }
        }
    }

    fn send(&mut self, message: Value) {
        let mut bytes = serde_json::to_vec(&message).expect("json");
        bytes.push(b'\n');
        self.sock.write_all(&bytes).expect("send");
        self.pump(0.4);
    }

    fn last(&self, name: &str) -> Option<&Value> {
        self.events
            .iter()
            .rev()
            .find(|event| event["event"] == name)
    }

    fn wait_for(
        &mut self,
        name: &str,
        predicate: impl Fn(&Value) -> bool,
        seconds: f64,
    ) -> Option<Value> {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds);
        while Instant::now() < deadline {
            self.pump(0.2);
            if let Some(found) = self
                .events
                .iter()
                .rev()
                .find(|e| e["event"] == name && predicate(e))
            {
                return Some(found.clone());
            }
        }
        None
    }
}

impl Daemon {
    /// Taps until the wizard says it bound something, retrying a tap the capture gap ignored.
    fn tap_until_bound(&mut self, pad: &mut TestPad, code: u16, index: u64) -> Value {
        for attempt in 0..4 {
            pad.tap(code);
            if let Some(event) = self.wait_for("mapping", |e| e["index"] == index, 3.0) {
                return event;
            }
            eprintln!("tap {attempt} bound nothing; tapping again");
            std::thread::sleep(Duration::from_millis(600));
        }
        panic!("tapping never bound control {index}");
    }

    /// Holds until a `claim` matching `wanted` arrives, retrying since Steam may briefly grab a
    /// freshly made pad.
    fn hold_until_claimed(&mut self, pad: &mut TestPad, wanted: impl Fn(&Value) -> bool) -> Value {
        for attempt in 0..4 {
            pad.hold(FIRST_KEY, 0.6);
            if let Some(claim) = self.wait_for("claim", &wanted, 3.0) {
                return claim;
            }
            eprintln!("hold {attempt} claimed nothing; holding again");
            std::thread::sleep(Duration::from_millis(700));
        }
        panic!("holding a button never took a seat");
    }

    /// Open seating and hold a button until the pad is `player` and published.
    fn seat_by_hold_as(&mut self, pad: &mut TestPad, player: u64) {
        self.pump(1.5);
        self.events.clear();
        self.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));
        let claim = self.hold_until_claimed(pad, |e| e["name"] != KEYBOARD_SEAT_NAME);
        assert_eq!(claim["player"], player);
        self.wait_for("state", |e| e["state"] == "ready", 5.0)
            .expect("ready after the seat was taken");
    }

    /// Opens seating and holds until the pad is player 1 and published, allowing for Steam's
    /// brief grab on a freshly attached pad.
    fn seat_by_hold(&mut self, pad: &mut TestPad) {
        self.pump(1.5);
        self.events.clear();
        self.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));
        let claim = self.hold_until_claimed(pad, |_| true);
        assert_eq!(claim["player"], 1);
        let ready = self
            .wait_for("state", |e| e["state"] == "ready", 5.0)
            .expect("ready after the seat was taken");
        assert_eq!(ready["players"][0]["published"], true);
    }

    /// Whether the daemon process has exited within `seconds`.
    fn exited_within(&mut self, seconds: f64) -> bool {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
    }
}

#[test]
fn a_session_claims_confirms_and_writes_what_a_launch_reads() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(JOURNEY);
    let root = std::env::temp_dir().join(format!("danstick-daemon-journey-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pad = TestPad::new(JOURNEY);
    let mut daemon = Daemon::start(&root, JOURNEY);

    let state = daemon
        .last("state")
        .expect("a state event on connect")
        .clone();
    assert_eq!(state["state"], "idle");
    assert_eq!(state["identity"], "mirror");
    assert!(state["pid"].as_u64().is_some());

    daemon.send(serde_json::json!({"cmd": "begin", "players": 2}));
    let pads = daemon.wait_for("pads", |_| true, 5.0).expect("pads");
    assert_eq!(pads["count"], 1);
    daemon
        .wait_for("state", |e| e["state"] == "assigning", 5.0)
        .expect("assigning");

    pad.tap(FIRST_KEY);
    daemon.pump(0.6);
    assert!(daemon.last("claim").is_none(), "a tap claimed a slot");
    pad.hold(FIRST_KEY, 0.6);
    let claim = daemon
        .wait_for("claim", |_| true, 5.0)
        .expect("a hold claims the first slot");
    assert_eq!(claim["player"], 1);
    assert_eq!(claim["configured"], false);
    assert_eq!(claim["name"], JOURNEY.name);

    pad.hold(FIRST_KEY + 1, 1.1);
    let accepted = daemon
        .wait_for("accepted", |_| true, 5.0)
        .expect("a second hold confirms");
    assert_eq!(accepted["players"][0]["player"], 1);
    let ready = daemon
        .wait_for("state", |e| e["state"] == "ready", 5.0)
        .expect("ready after accept");
    assert_eq!(ready["players"][0]["name"], JOURNEY.name);

    let state_dir = daemon.runtime.join("danstick");
    let assignments: Value = serde_json::from_str(
        &std::fs::read_to_string(state_dir.join("assignments.json")).expect("assignments"),
    )
    .expect("json");
    assert_eq!(assignments[0]["player"], 1);
    assert_eq!(assignments[0]["name"], JOURNEY.name);
    for program_specific in ["launch.cfg", "launch.args", "autoconfig"] {
        assert!(
            !state_dir.join(program_specific).exists(),
            "{program_specific} was written for one program"
        );
    }
    let sdl = std::fs::read_to_string(root.join("sdl_controllers.txt")).expect("the SDL database");
    assert!(sdl.contains("danstick Player 1"), "{sdl}");
    let mapping = daemon.last("sdl_mapping").expect("sdl_mapping");
    assert_eq!(mapping["lines"].as_array().map(Vec::len), Some(1));

    let listed = Command::new(env!("CARGO_BIN_EXE_danstick-rs"))
        .args(["list", "--json"])
        .env("XDG_RUNTIME_DIR", &daemon.runtime)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("DANSTICK_PROFILE_DIR", &daemon.profiles)
        .env("DANSTICK_ONLY_DEVICE", JOURNEY.only)
        .output()
        .expect("list --json");
    assert!(listed.status.success(), "{listed:?}");
    let entries: Value = serde_json::from_slice(&listed.stdout).expect("valid JSON");
    let entries = entries.as_array().expect("an array");
    assert_eq!(entries.len(), 1, "{entries:?}");
    let seated = &entries[0];
    assert_eq!(seated["player"], 1);
    assert_eq!(seated["controller"]["name"], JOURNEY.name);
    assert_eq!(seated["controller"]["configured"], false, "not mapped yet");
    let node = seated["virtual"]["node"]
        .as_str()
        .expect("the clone's node")
        .to_owned();
    assert!(node.starts_with("/dev/input/event"), "{node}");
    let guid = seated["virtual"]["guid"].as_str().expect("guid");
    assert!(
        mapping["lines"][0]
            .as_str()
            .expect("line")
            .starts_with(guid),
        "list says {guid}, the SDL line says {}",
        mapping["lines"][0]
    );
    assert_eq!(seated["controller"]["motion"], false);
    assert!(seated["controller"]["motion_node"].is_null());
    let clones: BTreeSet<String> = std::fs::read_dir("/sys/class/input")
        .expect("sysfs")
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("name")).ok())
        .map(|name| name.trim().to_owned())
        .collect();
    assert!(
        clones.contains("danstick Player 1"),
        "no clone among {clones:?}"
    );

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "begin", "players": 2}));
    daemon
        .wait_for("state", |e| e["state"] == "assigning", 5.0)
        .expect("assigning");
    pad.hold(FIRST_KEY, 0.6);
    let claim = daemon
        .wait_for("claim", |e| e["configured"] == false, 5.0)
        .expect("claimed again");
    assert_eq!(claim["player"], 1);
    daemon.send(serde_json::json!({"cmd": "choose_layout", "player": 1}));
    let choice = daemon.last("layout_choice").expect("the picker").clone();
    assert_eq!(choice["active"], true);
    assert_eq!(choice["kind"], "layout");
    let choices: Vec<String> = choice["choices"]
        .as_array()
        .expect("choices")
        .iter()
        .map(|c| c["id"].as_str().expect("id").to_owned())
        .collect();
    assert!(choices.contains(&"snes".to_owned()), "{choices:?}");
    let target = choices.iter().position(|id| id == "snes").expect("snes");
    let start = choice["index"].as_u64().expect("index") as usize;
    let steps = (target + choices.len() - start) % choices.len();
    for _ in 0..steps {
        pad.push_hat_right();
        daemon.pump(0.2);
    }
    assert_eq!(
        daemon.last("layout_choice").expect("moved")["chosen"],
        "snes"
    );
    pad.hold(FIRST_KEY + 2, 1.1);
    let walking = daemon
        .wait_for("mapping", |e| e["done"] == false, 5.0)
        .expect("the wizard opened");
    assert_eq!(walking["layout"]["id"], "snes");
    let total = walking["total"].as_u64().expect("total") as u16;
    for step in 0..total {
        std::thread::sleep(Duration::from_millis(450));
        pad.tap(FIRST_KEY + step % KEY_COUNT);
        daemon.pump(0.2);
    }
    let finished = daemon
        .wait_for("mapping", |e| e["done"] == true, 5.0)
        .expect("the wizard finished");
    assert_eq!(finished["stored"], true, "{finished}");
    let stored: Value = serde_json::from_str(
        &std::fs::read_to_string(
            std::fs::read_dir(&daemon.profiles)
                .expect("profiles")
                .flatten()
                .next()
                .expect("a profile")
                .path(),
        )
        .expect("read"),
    )
    .expect("json");
    let buttons = &stored["mappings"][""]["buttons"];
    assert!(buttons.get("a").is_some(), "{stored}");
    assert_eq!(stored["mappings"][""]["layout"], "snes");

    daemon.send(serde_json::json!({"cmd": "status"}));
    let state = daemon.last("state").expect("state").clone();
    assert_eq!(state["players"][0]["configured"], true, "{state}");
    assert_eq!(state["players"][0]["mappings"], serde_json::json!([""]));

    daemon.send(serde_json::json!({"cmd": "cancel"}));
    let state = daemon
        .wait_for("state", |e| e["state"] == "ready", 5.0)
        .expect("ready after cancel");
    assert_eq!(state["state"], "ready");

    drop(daemon);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_malformed_command_is_answered_not_fatal() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(HOSTILE);
    let root = std::env::temp_dir().join(format!("danstick-daemon-hostile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let _pad = TestPad::new(HOSTILE);
    let mut daemon = Daemon::start(&root, HOSTILE);

    daemon.send(serde_json::json!({"cmd": "begin", "players": "lots"}));
    let error = daemon
        .wait_for(
            "error",
            |e| e["message"].as_str().is_some_and(|m| m.contains("begin")),
            3.0,
        )
        .expect("an error reply naming the command");
    assert!(
        error["message"]
            .as_str()
            .expect("message")
            .contains("not a number"),
        "{error}"
    );
    daemon.send(serde_json::json!({"cmd": "nonsense"}));
    daemon
        .wait_for(
            "error",
            |e| {
                e["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("unknown command"))
            },
            3.0,
        )
        .expect("unknown command refused");
    daemon.sock.write_all(b"this is not json\n").expect("send");
    let poison = format!("{}{}\n", "[".repeat(100_000), "]".repeat(100_000));
    daemon.sock.write_all(poison.as_bytes()).expect("send");
    let before = daemon
        .events
        .iter()
        .filter(|e| e["event"] == "state")
        .count();
    daemon.send(serde_json::json!({"cmd": "status"}));
    daemon
        .wait_for("state", |_| true, 5.0)
        .expect("still answering");
    let states = daemon
        .events
        .iter()
        .filter(|e| e["event"] == "state")
        .count();
    assert!(
        states > before,
        "the daemon stopped answering: {} state events",
        states
    );
    assert!(
        matches!(daemon.child.try_wait(), Ok(None)),
        "the daemon exited"
    );

    drop(daemon);
    let _ = std::fs::remove_dir_all(&root);
}

/// One controller that is switched off must not cost the others theirs.
#[test]
fn a_sleeping_pad_does_not_unpublish_the_others() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(SLEEPER);
    let root = std::env::temp_dir().join(format!("danstick-sleeper-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("run/danstick")).expect("mkdir");
    let pad = TestPad::new(SLEEPER);
    let present = std::fs::read_dir("/sys/class/input")
        .expect("sysfs")
        .flatten()
        .find(|entry| {
            std::fs::read_to_string(entry.path().join("device/name"))
                .map(|name| name.trim() == SLEEPER.name)
                .unwrap_or(false)
        })
        .map(|entry| format!("/dev/input/{}", entry.file_name().to_string_lossy()))
        .expect("the test pad has a node");

    let assignments = serde_json::json!([
        {"player": 1, "path": present, "name": SLEEPER.name,
         "phys": "", "vid": PAD_VID, "pid": SLEEPER.pid},
        {"player": 2, "path": "/dev/input/event9999", "name": "Xbox Wireless Controller",
         "phys": "50:2e:91:08:d7:d1", "vid": 1118, "pid": 654}
    ]);
    std::fs::write(
        root.join("run/danstick/assignments.json"),
        serde_json::to_string_pretty(&assignments).expect("json"),
    )
    .expect("seed the assignments");

    let mut daemon = Daemon::start(&root, SLEEPER);
    let state = daemon
        .wait_for("state", |e| e["state"] == "ready", 10.0)
        .unwrap_or_else(|| {
            panic!(
                "the daemon never went ready; one sleeping pad took the roster down: {:?}",
                daemon.last("state")
            )
        });

    daemon.send(serde_json::json!({"cmd": "status"}));
    daemon.pump(0.5);
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("run/danstick/assignments.json")).expect("assignments"),
    )
    .expect("json");
    let seats: Vec<u64> = saved
        .as_array()
        .expect("array")
        .iter()
        .map(|entry| entry["player"].as_u64().expect("player"))
        .collect();
    assert_eq!(seats, vec![1, 2], "the sleeping pad lost its seat: {saved}");

    let players = state["players"].as_array().expect("players");
    let seats: Vec<u64> = players
        .iter()
        .map(|p| p["player"].as_u64().expect("player"))
        .collect();
    assert_eq!(seats, vec![1], "only live seats are drawn from claims");

    assert_eq!(players[0]["published"], true, "{state}");
    let clones: BTreeSet<String> = std::fs::read_dir("/sys/class/input")
        .expect("sysfs")
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("name")).ok())
        .map(|name| name.trim().to_owned())
        .collect();
    assert!(
        clones.contains("danstick Player 1"),
        "player 1 was not republished because player 2 was asleep: {clones:?}"
    );

    drop(daemon);
    drop(pad);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_pad_can_take_a_free_seat_without_a_session() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(JOINER);
    let root = std::env::temp_dir().join(format!("danstick-seating-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pad = TestPad::new(JOINER);
    let mut daemon = Daemon::start(&root, JOINER);

    let state = daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    assert_eq!(state["state"], "idle");
    assert_eq!(state["players"].as_array().map(Vec::len), Some(0));

    pad.hold(FIRST_KEY, 0.6);
    daemon.pump(0.8);
    assert!(
        daemon.last("claim").is_none(),
        "a seat was taken while seating was closed"
    );

    // A freshly made pad may still be inside Steam's brief grab on arrival.
    daemon.pump(1.5);
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));
    let claim = daemon.hold_until_claimed(&mut pad, |_| true);
    assert_eq!(claim["player"], 1);
    assert_eq!(claim["name"], JOINER.name);

    assert!(
        !daemon
            .events
            .iter()
            .any(|event| event["event"] == "state" && event["state"] == "assigning"),
        "a session was opened behind the scenes"
    );

    let ready = daemon
        .wait_for("state", |e| e["state"] == "ready", 5.0)
        .expect("ready after the seat was taken");
    assert_eq!(ready["players"][0]["player"], 1);
    assert_eq!(ready["players"][0]["published"], true);
    let clones: BTreeSet<String> = std::fs::read_dir("/sys/class/input")
        .expect("sysfs")
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("name")).ok())
        .map(|name| name.trim().to_owned())
        .collect();
    assert!(clones.contains("danstick Player 1"), "{clones:?}");
    let state_dir = daemon.runtime.join("danstick");
    assert!(state_dir.join("assignments.json").is_file());
    let sdl = std::fs::read_to_string(root.join("sdl_controllers.txt")).expect("the SDL database");
    assert!(sdl.contains("danstick Player 1"), "{sdl}");

    daemon.events.clear();
    pad.hold(FIRST_KEY + 1, 0.8);
    daemon.pump(1.0);
    assert!(
        daemon.last("claim").is_none(),
        "a pad that already held a seat claimed another"
    );

    daemon.send(serde_json::json!({"cmd": "seating", "open": false}));
    daemon.events.clear();
    pad.hold(FIRST_KEY, 0.6);
    daemon.pump(0.8);
    assert!(daemon.last("claim").is_none());

    drop(daemon);
    drop(pad);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn how_long_a_hold_takes_to_claim_a_seat_can_be_set() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(HOLDER);
    let root = std::env::temp_dir().join(format!("danstick-hold-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pad = TestPad::new(HOLDER);
    let mut daemon =
        Daemon::start_with_env(&root, HOLDER, &[], &[("DANSTICK_HOLD_SECONDS", "1.5")]);
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");

    // A freshly made pad is grabbed by Steam for a moment (see seat_by_hold).
    daemon.pump(1.5);
    daemon.events.clear();
    // No `hold` field: the length is the environment's, unchanged by asking for seating.
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));

    pad.hold(FIRST_KEY, 1.0);
    daemon.pump(0.5);
    let seen: Vec<f64> = daemon
        .events
        .iter()
        .filter(|event| event["event"] == "progress")
        .filter_map(|event| event["frac"].as_f64())
        .collect();
    assert!(!seen.is_empty(), "the daemon never saw the hold at all");
    assert!(
        daemon.last("claim").is_none(),
        "a second took a seat under a hold of one and a half"
    );
    let highest = seen.iter().copied().fold(0.0_f64, f64::max);
    let lowest = seen.iter().copied().fold(1.0_f64, f64::min);
    assert!(
        highest < 1.0,
        "progress reached {highest} in a second of a 1.5s hold"
    );
    assert!(highest > lowest, "the fill never moved: {seen:?}");

    daemon.events.clear();
    daemon.send(serde_json::json!({
        "cmd": "seating", "open": true, "players": 4, "hold": 0.25
    }));
    let claim = daemon.hold_until_claimed(&mut pad, |_| true);
    assert_eq!(claim["player"], 1);
    assert_eq!(claim["name"], HOLDER.name);
    daemon
        .wait_for("state", |e| e["state"] == "ready", 5.0)
        .expect("ready after the seat was taken");

    drop(daemon);
    drop(pad);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn two_people_pairing_at_once_are_two_fills_in_the_order_they_pressed() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _first = LiveGuard::new(PAIR_FIRST);
    let _second = LiveGuard::new(PAIR_SECOND);
    let root = std::env::temp_dir().join(format!("danstick-pair-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut one = TestPad::new(PAIR_FIRST);
    let mut two = TestPad::new(PAIR_SECOND);
    let mut daemon = Daemon::start(&root, PAIR_FIRST);
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");

    // A button already held when seating opens is not a hold: the daemon never saw it start.
    daemon.pump(2.5);
    daemon.events.clear();
    one.emit(EventType::KEY.0, FIRST_KEY, 1);
    daemon.pump(0.3);
    daemon.send(serde_json::json!({
        "cmd": "seating", "open": true, "players": 4, "hold": 3.0
    }));
    daemon.pump(0.6);
    assert!(
        !daemon
            .events
            .iter()
            .any(|event| event["event"] == "progress"),
        "a button held across the open started filling: {:?}",
        daemon.events
    );
    one.emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);
    daemon.events.clear();

    // Held until it takes: a pad Steam grabbed on arrival is not readable at once.
    let mut fills: Vec<Value> = Vec::new();
    for attempt in 0..4 {
        daemon.events.clear();
        two.emit(EventType::KEY.0, FIRST_KEY, 1);
        std::thread::sleep(Duration::from_millis(250));
        one.emit(EventType::KEY.0, FIRST_KEY, 1);
        daemon.pump(0.8);
        fills = daemon
            .events
            .iter()
            .filter(|event| event["event"] == "progress")
            .cloned()
            .collect();
        let nodes: BTreeSet<&str> = fills.iter().filter_map(|e| e["node"].as_str()).collect();
        if nodes.len() == 2 {
            // Cleared and repumped: a release from a previous attempt could still land here.
            daemon.events.clear();
            daemon.pump(0.4);
            fills = daemon
                .events
                .iter()
                .filter(|event| event["event"] == "progress")
                .cloned()
                .collect();
            break;
        }
        eprintln!("attempt {attempt}: {} pad(s) filling; again", nodes.len());
        two.emit(EventType::KEY.0, FIRST_KEY, 0);
        one.emit(EventType::KEY.0, FIRST_KEY, 0);
        daemon.pump(0.8);
    }

    let nodes: BTreeSet<&str> = fills.iter().filter_map(|e| e["node"].as_str()).collect();
    assert_eq!(nodes.len(), 2, "two holds came out as one fill: {fills:?}");
    for event in &fills {
        assert!(event["name"].is_string(), "a fill with no pad: {event}");
    }

    // Which press the daemon saw first cannot be asserted: a Steam-grabbed pad is read late.
    let latest = |name: &str| {
        fills
            .iter()
            .rev()
            .find(|event| event["name"] == name)
            .unwrap_or_else(|| panic!("no fill for {name}"))
    };
    let one_fill = latest(PAIR_FIRST.name);
    let two_fill = latest(PAIR_SECOND.name);
    let (ahead, behind) = if one_fill["player"] == 1 {
        (one_fill, two_fill)
    } else {
        (two_fill, one_fill)
    };
    assert_eq!(ahead["player"], 1, "nobody was filling towards seat one");
    assert_eq!(behind["player"], 2, "{behind}");
    // Not strictly ahead: two presses read in the same tick start together, and
    // the ordering under a tie is pinned in assign.rs where the clock is ours.
    assert!(
        ahead["frac"].as_f64() >= behind["frac"].as_f64(),
        "the one filling towards seat one is behind: {ahead} {behind}"
    );
    let leader = ahead["name"].as_str().expect("a name").to_owned();
    let next = behind["name"].as_str().expect("a name").to_owned();

    daemon.events.clear();
    if leader == PAIR_FIRST.name {
        one.emit(EventType::KEY.0, FIRST_KEY, 0);
    } else {
        two.emit(EventType::KEY.0, FIRST_KEY, 0);
    }
    let released = daemon
        .wait_for(
            "progress",
            |event| event["name"] == leader && event["frac"] == 0.0,
            3.0,
        )
        .expect("the release was never said out loud");
    assert!(
        released.get("player").is_none(),
        "a released fill still names a seat: {released}"
    );

    let promoted = daemon
        .wait_for(
            "progress",
            |event| event["name"] == next && event["player"] == 1,
            3.0,
        )
        .expect("the next in line was not moved up");
    assert!(promoted["frac"].as_f64().unwrap_or(0.0) > 0.0, "{promoted}");

    let claim = daemon
        .wait_for("claim", |event| event["name"] == next, 6.0)
        .expect("the pad that kept holding took a seat");
    assert_eq!(claim["player"], 1, "letting go did not lose the place");

    one.emit(EventType::KEY.0, FIRST_KEY, 0);
    two.emit(EventType::KEY.0, FIRST_KEY, 0);
    drop(daemon);
    drop(one);
    drop(two);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn one_person_taking_a_seat_leaves_the_next_person_still_holding() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _first = LiveGuard::new(BOTH_FIRST);
    let _second = LiveGuard::new(BOTH_SECOND);
    let root = std::env::temp_dir().join(format!("danstick-both-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut one = TestPad::new(BOTH_FIRST);
    let mut two = TestPad::new(BOTH_SECOND);
    let mut daemon = Daemon::start(&root, BOTH_FIRST);
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    daemon.pump(2.5);

    // Pressed after the open: a button already held when seating opens is not a hold.
    daemon.send(serde_json::json!({
        "cmd": "seating", "open": true, "players": 4, "hold": 2.0
    }));

    // Held until it takes: a pad Steam grabbed on arrival is not readable at once.
    let mut filling = 0;
    for attempt in 0..4 {
        daemon.events.clear();
        one.emit(EventType::KEY.0, FIRST_KEY, 1);
        std::thread::sleep(Duration::from_millis(300));
        two.emit(EventType::KEY.0, FIRST_KEY, 1);
        daemon.pump(0.8);
        let nodes: BTreeSet<&str> = daemon
            .events
            .iter()
            .filter(|event| event["event"] == "progress")
            .filter_map(|event| event["node"].as_str())
            .collect();
        filling = nodes.len();
        if filling == 2 {
            break;
        }
        eprintln!("attempt {attempt}: {filling} pad(s) filling; again");
        one.emit(EventType::KEY.0, FIRST_KEY, 0);
        two.emit(EventType::KEY.0, FIRST_KEY, 0);
        daemon.pump(0.8);
    }
    assert_eq!(filling, 2, "two holds never ran at once");

    let first_claim = daemon
        .wait_for("claim", |_| true, 6.0)
        .expect("nobody took a seat");
    let first_name = first_claim["name"].as_str().expect("a name").to_owned();
    let second_claim = daemon
        .wait_for("claim", |event| event["name"] != first_name.as_str(), 6.0)
        .expect("the second hold was thrown away by the first claim");

    let mut players = [
        first_claim["player"].as_u64().expect("a player"),
        second_claim["player"].as_u64().expect("a player"),
    ];
    players.sort_unstable();
    assert_eq!(players, [1, 2], "two claims, one seat each: {players:?}");
    let second_name = second_claim["name"].as_str().expect("a name");
    assert_ne!(first_name.as_str(), second_name, "one pad claimed twice");

    one.emit(EventType::KEY.0, FIRST_KEY, 0);
    two.emit(EventType::KEY.0, FIRST_KEY, 0);
    drop(daemon);
    drop(one);
    drop(two);
    let _ = std::fs::remove_dir_all(&root);
}

/// One, for seats published before anybody takes them.
const SEATS_FIRST: PadId = PadId {
    name: "DANSTICK RSTESTSEATS one",
    pid: 0x0036,
    only: "RSTESTSEATS",
};
const SEATS_SECOND: PadId = PadId {
    name: "DANSTICK RSTESTSEATS two",
    pid: 0x0037,
    only: "RSTESTSEATS",
};

/// A launch binds `/dev/input` once and nothing can be added, so a seat must exist and keep
/// its node before the game does.
#[test]
fn a_seat_reserved_for_a_launch_keeps_its_node_when_somebody_takes_it() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(SEATS_FIRST);
    let _second = LiveGuard::new(SEATS_SECOND);
    let root = std::env::temp_dir().join(format!("danstick-seats-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pad = TestPad::new(SEATS_FIRST);
    let mut joiner = TestPad::new(SEATS_SECOND);
    // The 360 identity: a reserved seat's layout has to be known before its pad.
    let mut daemon = Daemon::start_with_env(
        &root,
        SEATS_FIRST,
        &[],
        &[("DANSTICK_PAD_IDENTITY", "xbox360")],
    );
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    daemon.pump(2.0);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "reserve", "players": 4}));
    let state = daemon
        .wait_for(
            "state",
            |event| {
                event["reserved"]
                    .as_array()
                    .is_some_and(|seats| !seats.is_empty())
            },
            6.0,
        )
        .expect("the seats were never reserved");
    let seats = state["reserved"].as_array().expect("reserved").clone();
    assert_eq!(seats.len(), 4, "four seats were asked for: {state}");
    for (index, seat) in seats.iter().enumerate() {
        let player = index as u64 + 1;
        assert_eq!(seat["player"], player);
        assert_eq!(seat["name"], format!("danstick Player {player}"));
        assert!(
            seat["guid"].as_str().is_some_and(|guid| guid.len() == 32),
            "a seat with no GUID for a launch to bind: {seat}"
        );
        let node = seat["node"].as_str().expect("a node");
        assert!(
            std::path::Path::new(node).exists(),
            "the seat was announced but its node is not there: {seat}"
        );
    }
    // Every seat's mapping is written: a game bound to port 3 needs SDL to know what port 3 is.
    let sdl = std::fs::read_to_string(root.join("sdl_controllers.txt")).expect("the SDL database");
    for player in 1..=4 {
        assert!(
            sdl.contains(&format!("danstick Player {player}")),
            "seat {player} has no mapping for a launch to bind:\n{sdl}"
        );
    }
    for seat in &seats {
        let guid = seat["guid"].as_str().expect("a guid");
        assert!(
            sdl.contains(guid),
            "the GUID announced for {seat} is not the one written:\n{sdl}"
        );
    }

    let reserved_one = seats[0]["node"].as_str().expect("a node").to_owned();
    // Held open the way a running game holds it: the kernel reuses event numbers, so only this
    // fd proves it stays the same device.
    let mut bound = evdev::Device::open(&reserved_one).expect("a launch opens the seat");
    bound.set_nonblocking(true).expect("nonblocking");

    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));
    daemon.events.clear();
    daemon.hold_until_claimed(&mut pad, |event| event["name"] == SEATS_FIRST.name);
    let seated = daemon
        .wait_for("state", |event| event["state"] == "ready", 10.0)
        .expect("ready after the seat was taken");
    let left: Vec<u64> = seated["reserved"]
        .as_array()
        .expect("reserved")
        .iter()
        .filter_map(|seat| seat["player"].as_u64())
        .collect();
    assert_eq!(
        left,
        vec![2, 3, 4],
        "seat one is taken, not reserved: {seated}"
    );

    assert!(
        presses_reach(&mut bound, &mut pad),
        "the seat was taken and the device the launch held went silent"
    );

    // Every waiting seat is opened first: which one the joiner takes is the daemon's to decide.
    let mut waiting: Vec<(u64, evdev::Device)> = seated["reserved"]
        .as_array()
        .expect("reserved")
        .iter()
        .filter_map(|seat| {
            let player = seat["player"].as_u64()?;
            let device = evdev::Device::open(seat["node"].as_str()?).ok()?;
            device.set_nonblocking(true).ok()?;
            Some((player, device))
        })
        .collect();
    assert!(
        !waiting.is_empty(),
        "no seat was left to join into: {seated}"
    );

    daemon.events.clear();
    let joined = daemon.hold_until_claimed(&mut joiner, |event| event["name"] == SEATS_SECOND.name);
    daemon
        .wait_for("state", |event| event["state"] == "ready", 10.0)
        .expect("ready after the join");
    let took = joined["player"].as_u64().expect("a player");
    let (_, bound_joined) = waiting
        .iter_mut()
        .find(|(player, _)| *player == took)
        .unwrap_or_else(|| panic!("the joiner took seat {took}, which was never reserved"));
    assert!(
        presses_reach(bound_joined, &mut joiner),
        "somebody joined and the seat the game was bound to went silent"
    );

    // Nought gives the seats back, which is how a launch ends.
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "reserve", "players": 0}));
    let after = daemon
        .wait_for(
            "state",
            |event| {
                event["reserved"]
                    .as_array()
                    .is_some_and(|seats| seats.is_empty())
            },
            6.0,
        )
        .expect("the seats were never given back");
    assert!(after["reserved"].as_array().expect("reserved").is_empty());

    drop(daemon);
    drop(pad);
    drop(joiner);
    let _ = std::fs::remove_dir_all(&root);
}

/// Whether a press on `pad` comes out of a device already open.
fn presses_reach(device: &mut evdev::Device, pad: &mut TestPad) -> bool {
    for _ in 0..40 {
        pad.emit(EventType::KEY.0, FIRST_KEY, 1);
        pad.emit(EventType::KEY.0, FIRST_KEY, 0);
        std::thread::sleep(Duration::from_millis(100));
        if let Ok(events) = device.fetch_events() {
            if events
                .filter(|event| event.event_type() == EventType::KEY)
                .any(|event| event.value() == 1)
            {
                return true;
            }
        }
    }
    false
}

/// Two for a capture that must survive somebody else joining.
const KEEP_FIRST: PadId = PadId {
    name: "DANSTICK RSTESTKEEP one",
    pid: 0x0034,
    only: "RSTESTKEEP",
};
const KEEP_SECOND: PadId = PadId {
    name: "DANSTICK RSTESTKEEP two",
    pid: 0x0035,
    only: "RSTESTKEEP",
};

/// A room of four, for a join that must not cost more the fuller the room.
const ROOM: [PadId; 4] = [
    PadId {
        name: "DANSTICK RSTESTROOM one",
        pid: 0x0030,
        only: "RSTESTROOM",
    },
    PadId {
        name: "DANSTICK RSTESTROOM two",
        pid: 0x0031,
        only: "RSTESTROOM",
    },
    PadId {
        name: "DANSTICK RSTESTROOM three",
        pid: 0x0032,
        only: "RSTESTROOM",
    },
    PadId {
        name: "DANSTICK RSTESTROOM four",
        pid: 0x0033,
        only: "RSTESTROOM",
    },
];

#[test]
fn a_join_does_not_work_the_rest_of_the_room_out_again() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guards: Vec<LiveGuard> = ROOM.iter().map(|id| LiveGuard::new(*id)).collect();
    let root = std::env::temp_dir().join(format!("danstick-room-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pads: Vec<TestPad> = ROOM.iter().map(|id| TestPad::new(*id)).collect();
    let mut daemon = Daemon::start_logging(&root, ROOM[0]);
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    daemon.pump(2.5);
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));

    for (index, pad) in pads.iter_mut().enumerate() {
        seat_by_holding(&mut daemon, pad, ROOM[index].name);
        daemon
            .wait_for("state", |event| event["state"] == "ready", 10.0)
            .expect("ready after a seat was taken");
        daemon.pump(0.4);
    }

    // Counted rather than timed: what's promised is once per join, not how fast.
    for player in 1..=4 {
        let times = worked_out(&root, player);
        assert_eq!(
            times, 1,
            "player {player}'s files were worked out {times} times, once per join after it"
        );
    }

    drop(daemon);
    drop(pads);
    let _ = std::fs::remove_dir_all(&root);
}

/// Caching what a player's files were worked out from has to notice a capture, or the next
/// join keeps the guess it made before.
#[test]
fn a_capture_is_not_lost_when_the_next_person_joins() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _first = LiveGuard::new(KEEP_FIRST);
    let _second = LiveGuard::new(KEEP_SECOND);
    let root = std::env::temp_dir().join(format!("danstick-keep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut one = TestPad::new(KEEP_FIRST);
    let mut two = TestPad::new(KEEP_SECOND);
    let mut daemon = Daemon::start_logging(&root, KEEP_FIRST);
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    daemon.pump(2.5);
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));
    daemon.events.clear();
    daemon.hold_until_claimed(&mut one, |event| event["name"] == KEEP_FIRST.name);
    daemon
        .wait_for("state", |event| event["state"] == "ready", 10.0)
        .expect("ready after the first seat");
    daemon.pump(0.6);

    // Written straight to the profile store: `danstick map` from a terminal is another process.
    let before = worked_out(&root, 1);
    let stored = serde_json::json!({
        "signature": format!("1209:{:04x}:{}", KEEP_FIRST.pid, KEEP_FIRST.name),
        "name": KEEP_FIRST.name,
        "mappings": {"": {"layout": "snes", "buttons": {
            "a": {"kind": "button", "index": 4}, "b": {"kind": "button", "index": 1},
            "dpup": {"kind": "button", "index": 12}, "dpdown": {"kind": "button", "index": 13},
            "dpleft": {"kind": "button", "index": 14}, "dpright": {"kind": "button", "index": 15},
        }}}
    });
    std::fs::write(
        root.join("devices").join(profile_filename(KEEP_FIRST)),
        serde_json::to_string_pretty(&stored).expect("json"),
    )
    .expect("store a mapping");

    daemon.events.clear();
    daemon.hold_until_claimed(&mut two, |event| event["name"] == KEEP_SECOND.name);
    daemon
        .wait_for("state", |event| event["state"] == "ready", 10.0)
        .expect("ready after the second seat");
    daemon.pump(0.8);
    assert!(
        worked_out(&root, 1) > before,
        "the join reused what player one's files said before its capture"
    );

    drop(daemon);
    drop(one);
    drop(two);
    let _ = std::fs::remove_dir_all(&root);
}

/// Holds a button until this pad takes a seat, clearing the buffer first so an earlier
/// seat's claim cannot answer for this one.
fn seat_by_holding(daemon: &mut Daemon, pad: &mut TestPad, name: &'static str) {
    for attempt in 0..5 {
        daemon.events.clear();
        pad.emit(EventType::KEY.0, FIRST_KEY, 1);
        let claimed = daemon
            .wait_for("claim", |event| event["name"] == name, 5.0)
            .is_some();
        pad.emit(EventType::KEY.0, FIRST_KEY, 0);
        if claimed {
            return;
        }
        eprintln!("attempt {attempt}: {name} claimed nothing; holding again");
        daemon.pump(0.8);
    }
    panic!("{name} never took a seat");
}

/// The profile store's filename for a pad, as `danstick-core::profile` makes it.
fn profile_filename(id: PadId) -> String {
    let signature = format!("{PAD_VID:04x}:{:04x}:{}", id.pid, id.name);
    let mut out = String::new();
    let mut in_run = false;
    for character in signature.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
            out.push(character);
            in_run = false;
        } else if !in_run {
            out.push('_');
            in_run = true;
        }
    }
    format!("{}.json", out.chars().take(120).collect::<String>())
}

/// How many times this player's files were worked out to completion.
fn worked_out(root: &Path, player: u32) -> usize {
    let log = std::fs::read_to_string(root.join("daemon.log")).unwrap_or_default();
    let done = format!("player {player}: worked out its files");
    log.lines()
        .filter(|line| line.trim_end().ends_with(&done))
        .count()
}

#[test]
fn a_join_leaves_the_players_already_in_the_game_plugged_in() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _first = LiveGuard::new(JOIN_FIRST);
    let _second = LiveGuard::new(JOIN_SECOND);
    let root = std::env::temp_dir().join(format!("danstick-join-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut one = TestPad::new(JOIN_FIRST);
    let mut two = TestPad::new(JOIN_SECOND);
    let mut daemon = Daemon::start_logging(&root, JOIN_FIRST);
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    daemon.pump(2.5);
    // The default hold, which is what `hold_until_claimed` holds for.
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));

    // Player one sits down and is republished: one clone, made once. Held until
    // it takes rather than once, since a pad grabbed on arrival is read late.
    daemon.events.clear();
    daemon.hold_until_claimed(&mut one, |event| event["name"] == JOIN_FIRST.name);
    daemon
        .wait_for("state", |event| event["state"] == "ready", 5.0)
        .expect("ready after the first seat");
    daemon.pump(1.0);
    let clones_before = clone_lines(&root, 1);
    assert_eq!(clones_before.len(), 1, "{clones_before:?}");

    daemon.events.clear();
    daemon.hold_until_claimed(&mut two, |event| event["name"] == JOIN_SECOND.name);
    daemon.pump(1.0);

    let clones_after = clone_lines(&root, 1);
    assert_eq!(
        clones_after, clones_before,
        "player one's clone was made again by somebody else joining"
    );
    let joined = clone_lines(&root, 2);
    assert_eq!(
        joined.len(),
        1,
        "player two got no clone, or several: {joined:?}"
    );

    daemon.pump(1.0);
    assert_eq!(
        clone_lines(&root, 1),
        clones_before,
        "player one's clone was replaced after the join"
    );

    drop(daemon);
    drop(one);
    drop(two);
    let _ = std::fs::remove_dir_all(&root);
}

/// Every line the daemon wrote when it made this player a clone.
fn clone_lines(root: &Path, player: u32) -> Vec<String> {
    let log = std::fs::read_to_string(root.join("daemon.log")).unwrap_or_default();
    log.lines()
        .filter(|line| line.contains(&format!("player {player}: event")))
        .filter(|line| line.contains("-> danstick Player"))
        .map(str::to_owned)
        .collect()
}

/// A stream client's pad nobody holds gives its seat to an arriving pad somebody presses,
/// and an arrival with every seat taken is logged as an error.
#[test]
fn a_silent_arrival_gives_its_seat_to_a_pressed_one() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _silent = LiveGuard::new(SILENT_ARRIVAL);
    let _pressed = LiveGuard::new(PRESSED_ARRIVAL);
    let root = std::env::temp_dir().join(format!("danstick-silent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut daemon = Daemon::start_logging(&root, SILENT_ARRIVAL);
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    daemon.send(serde_json::json!({
        "cmd": "seating", "open": true, "players": 1, "arrive": ["DANSTICK RSTESTSILENT"]
    }));
    daemon.pump(0.5);

    let silent = TestPad::new(SILENT_ARRIVAL);
    let first = daemon
        .wait_for("claim", |_| true, 5.0)
        .expect("the first arrival was not seated");
    assert_eq!(first["name"], SILENT_ARRIVAL.name, "{first}");
    assert_eq!(first["player"], 1, "{first}");

    daemon.events.clear();
    let mut pressed = TestPad::new(PRESSED_ARRIVAL);
    daemon.pump(1.5);
    assert!(
        !daemon.events.iter().any(|event| event["event"] == "claim"),
        "the second arrival took a seat nobody gave up: {:?}",
        daemon.events
    );
    let log = std::fs::read_to_string(root.join("daemon.log")).unwrap_or_default();
    assert!(
        log.lines().any(|line| line.contains("ERROR")
            && line.contains("more pads arrived than there are seats")),
        "the overflowing arrival was not logged as an error:\n{log}"
    );

    pressed.emit(EventType::KEY.0, FIRST_KEY, 1);
    pressed.emit(EventType::KEY.0, FIRST_KEY, 0);
    let second = daemon
        .wait_for("claim", |event| event["name"] == PRESSED_ARRIVAL.name, 5.0)
        .expect("the pressed arrival never took the silent one's seat");
    assert_eq!(second["player"], 1, "{second}");

    drop(daemon);
    drop(pressed);
    drop(silent);
    let _ = std::fs::remove_dir_all(&root);
}

/// A pad arriving rebuilds the watched set, which could cancel a hold already running.
#[test]
fn a_pad_switched_on_does_not_cancel_the_hold_already_running() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _first = LiveGuard::new(ARRIVE_FIRST);
    let _second = LiveGuard::new(ARRIVE_SECOND);
    let root = std::env::temp_dir().join(format!("danstick-arrive-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut holder = TestPad::new(ARRIVE_FIRST);
    let mut daemon = Daemon::start(&root, ARRIVE_FIRST);
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    daemon.pump(2.5);
    daemon.send(serde_json::json!({
        "cmd": "seating", "open": true, "players": 4, "hold": 3.0
    }));

    daemon.events.clear();
    holder.emit(EventType::KEY.0, FIRST_KEY, 1);
    let started = daemon
        .wait_for("progress", |event| event["frac"].as_f64() > Some(0.0), 3.0)
        .expect("the hold never started");
    let before = started["frac"].as_f64().expect("a fraction");

    let arriving = TestPad::new(ARRIVE_SECOND);
    daemon.pump(1.0);

    // A release is a fill at zero naming no seat; the hold's own first tick can read 0.0 too,
    // but names a seat.
    assert!(
        !daemon
            .events
            .iter()
            .any(|event| event["event"] == "progress"
                && event["frac"] == 0.0
                && event.get("player").is_none()),
        "the arriving pad cancelled the hold: {:?}",
        daemon.events
    );
    let climbed = daemon
        .events
        .iter()
        .filter(|event| event["event"] == "progress")
        .filter_map(|event| event["frac"].as_f64())
        .fold(0.0f64, f64::max);
    assert!(climbed > before, "the fill stalled: {climbed} <= {before}");

    let claim = daemon
        .wait_for("claim", |_| true, 6.0)
        .expect("the hold that carried on never claimed");
    assert_eq!(claim["name"], ARRIVE_FIRST.name, "{claim}");

    holder.emit(EventType::KEY.0, FIRST_KEY, 0);
    drop(daemon);
    drop(arriving);
    drop(holder);
    let _ = std::fs::remove_dir_all(&root);
}

/// Two holds finishing in the same tick index into a pad list the first claim rebuilds.
#[test]
fn two_people_pressing_on_go_are_two_seats_not_one() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _first = LiveGuard::new(TICK_FIRST);
    let _second = LiveGuard::new(TICK_SECOND);
    let root = std::env::temp_dir().join(format!("danstick-tick-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut one = TestPad::new(TICK_FIRST);
    let mut two = TestPad::new(TICK_SECOND);
    let mut daemon = Daemon::start(&root, TICK_FIRST);
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    daemon.pump(2.5);
    daemon.send(serde_json::json!({
        "cmd": "seating", "open": true, "players": 4, "hold": 1.0
    }));

    let mut claims: Vec<Value> = Vec::new();
    for attempt in 0..4 {
        daemon.events.clear();
        // As close to one tick as two writes get: no sleep between them.
        one.emit(EventType::KEY.0, FIRST_KEY, 1);
        two.emit(EventType::KEY.0, FIRST_KEY, 1);
        daemon.pump(2.5);
        claims = daemon
            .events
            .iter()
            .filter(|event| event["event"] == "claim")
            .cloned()
            .collect();
        if claims.len() >= 2 {
            break;
        }
        eprintln!("attempt {attempt}: {} claim(s); again", claims.len());
        one.emit(EventType::KEY.0, FIRST_KEY, 0);
        two.emit(EventType::KEY.0, FIRST_KEY, 0);
        daemon.pump(0.8);
        daemon.send(serde_json::json!({"cmd": "unseat"}));
        daemon.send(serde_json::json!({
            "cmd": "seating", "open": true, "players": 4, "hold": 1.0
        }));
    }

    let names: BTreeSet<&str> = claims.iter().filter_map(|c| c["name"].as_str()).collect();
    assert_eq!(names.len(), 2, "two pads pressed, these claims: {claims:?}");
    let seats: BTreeSet<u64> = claims.iter().filter_map(|c| c["player"].as_u64()).collect();
    assert_eq!(seats.len(), 2, "both pads took the same seat: {claims:?}");

    one.emit(EventType::KEY.0, FIRST_KEY, 0);
    two.emit(EventType::KEY.0, FIRST_KEY, 0);
    drop(daemon);
    drop(one);
    drop(two);
    let _ = std::fs::remove_dir_all(&root);
}

/// One of two holds that finished together takes the last seat; the other is
/// told the room is full, once, its hold dropped by path rather than stale index.
#[test]
fn the_last_seat_goes_to_one_of_two_and_the_other_is_told_the_room_is_full() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _first = LiveGuard::new(LAST_FIRST);
    let _second = LiveGuard::new(LAST_SECOND);
    let root = std::env::temp_dir().join(format!("danstick-last-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut one = TestPad::new(LAST_FIRST);
    let mut two = TestPad::new(LAST_SECOND);
    let mut daemon = Daemon::start(&root, LAST_FIRST);
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    daemon.pump(2.5);
    daemon.send(serde_json::json!({
        "cmd": "seating", "open": true, "players": 1, "hold": 1.0
    }));

    // Pressed together and held until read: a pad grabbed on arrival is read late.
    let mut full = None;
    for attempt in 0..4 {
        daemon.events.clear();
        one.emit(EventType::KEY.0, FIRST_KEY, 1);
        two.emit(EventType::KEY.0, FIRST_KEY, 1);
        if daemon.wait_for("claim", |_| true, 6.0).is_some() {
            full = daemon.wait_for("full", |_| true, 6.0);
            if full.is_some() {
                break;
            }
        }
        eprintln!("attempt {attempt}: the last seat went to nobody; again");
        one.emit(EventType::KEY.0, FIRST_KEY, 0);
        two.emit(EventType::KEY.0, FIRST_KEY, 0);
        daemon.pump(1.2);
        daemon.send(serde_json::json!({"cmd": "unseat"}));
        daemon.send(serde_json::json!({
            "cmd": "seating", "open": true, "players": 1, "hold": 1.0
        }));
    }
    let full = full.expect("one seat, two holds, and nobody was told anything");

    let claims: Vec<&Value> = daemon
        .events
        .iter()
        .filter(|event| event["event"] == "claim")
        .collect();
    assert_eq!(claims.len(), 1, "one seat, these claims: {claims:?}");
    let fulls = [&full];
    assert_ne!(
        fulls[0]["name"], claims[0]["name"],
        "the pad that took the seat was told the room was full"
    );

    let refused = fulls[0]["name"].as_str().expect("a name").to_owned();
    one.emit(EventType::KEY.0, FIRST_KEY, 0);
    two.emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.5);
    daemon.send(serde_json::json!({
        "cmd": "seating", "open": true, "players": 2, "hold": 1.0
    }));
    daemon.events.clear();
    if refused == LAST_FIRST.name {
        one.emit(EventType::KEY.0, FIRST_KEY, 1);
    } else {
        two.emit(EventType::KEY.0, FIRST_KEY, 1);
    }
    let second = daemon
        .wait_for("claim", |event| event["name"] == refused.as_str(), 6.0)
        .expect("the pad refused a seat could never take one");
    assert_eq!(second["player"], 2, "{second}");

    one.emit(EventType::KEY.0, FIRST_KEY, 0);
    two.emit(EventType::KEY.0, FIRST_KEY, 0);
    drop(daemon);
    drop(one);
    drop(two);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_pad_cannot_take_a_seat_that_does_not_exist() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(NOSEAT);
    let root = std::env::temp_dir().join(format!("danstick-seating-full-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("run/danstick")).expect("mkdir");
    let mut pad = TestPad::new(NOSEAT);

    let assignments = serde_json::json!([
        {"player": 1, "path": "/dev/input/event9998", "name": "Someone Else",
         "phys": "elsewhere", "vid": 1, "pid": 2}
    ]);
    std::fs::write(
        root.join("run/danstick/assignments.json"),
        serde_json::to_string_pretty(&assignments).expect("json"),
    )
    .expect("seed");

    let mut daemon = Daemon::start(&root, NOSEAT);
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 1}));
    daemon.events.clear();
    pad.hold(FIRST_KEY, 0.8);
    daemon.pump(1.2);
    assert!(
        daemon.last("claim").is_none(),
        "a pad took a seat that was already held by an absent controller"
    );

    // A mirror identity's layout comes from the pad behind the clone, so there is nothing to
    // reserve a seat with.
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "reserve", "players": 4}));
    daemon.pump(0.8);
    let refused = daemon.last("error").expect("reserving said nothing at all");
    assert!(
        refused["message"]
            .as_str()
            .is_some_and(|why| why.contains("xbox360")),
        "the refusal does not say what would make it work: {refused}"
    );
    assert!(
        !daemon.events.iter().any(|event| {
            event["reserved"]
                .as_array()
                .is_some_and(|seats| !seats.is_empty())
        }),
        "a seat was published under an identity that cannot describe it: {:?}",
        daemon.events
    );

    drop(daemon);
    drop(pad);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_tune_command_is_saved_and_applied_live() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(TUNER);
    let root = std::env::temp_dir().join(format!("danstick-tune-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pad = TestPad::new(TUNER);
    let mut daemon = Daemon::start(&root, TUNER);

    daemon.events.clear();
    daemon.send(serde_json::json!({
        "cmd": "tune", "signature": signature(TUNER), "deadzone": 0.25, "debounce_ms": 30
    }));
    let tuned = daemon
        .wait_for("tuned", |_| true, 5.0)
        .expect("a tuned event");
    assert_eq!(tuned["player"], 0, "not seated yet");
    assert_eq!(tuned["signature"], signature(TUNER));
    assert_eq!(tuned["tuning"]["deadzone"]["0"], 0.25);
    assert_eq!(tuned["tuning"]["deadzone"]["1"], 0.25);
    assert!(tuned["tuning"]["deadzone"].get("16").is_none(), "{tuned}");
    assert_eq!(tuned["tuning"]["debounce_ms"], 30);

    let profiles = root.join("devices");
    let stored: Vec<Value> = std::fs::read_dir(&profiles)
        .expect("profiles dir")
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter_map(|text| serde_json::from_str(&text).ok())
        .collect();
    let mine = stored
        .iter()
        .find(|profile| profile["signature"] == signature(TUNER))
        .expect("a profile for the tuned pad");
    assert_eq!(mine["tuning"]["debounce_ms"], 30, "{mine}");

    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));
    pad.hold(FIRST_KEY, 0.6);
    daemon
        .wait_for("state", |e| e["state"] == "ready", 5.0)
        .expect("seated and published");
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "tune", "player": 1, "reset": true, "debounce_ms": 10}));
    let tuned = daemon
        .wait_for("tuned", |_| true, 5.0)
        .expect("a second tuned event");
    assert_eq!(tuned["player"], 1);
    assert!(
        tuned["tuning"].get("deadzone").is_none(),
        "reset dropped it: {tuned}"
    );
    assert_eq!(tuned["tuning"]["debounce_ms"], 10);
    assert!(
        !daemon
            .events
            .iter()
            .any(|e| e["event"] == "controller" && e["action"] == "removed"),
        "tuning a seated pad took it off the air"
    );
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "status"}));
    let state = daemon.wait_for("state", |_| true, 3.0).expect("a state");
    assert_eq!(state["state"], "ready");
    assert_eq!(state["players"][0]["published"], true);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "tune", "player": 1, "deadzone": "lots"}));
    let error = daemon.wait_for("error", |_| true, 3.0).expect("a refusal");
    assert!(
        error["message"].as_str().unwrap_or("").contains("deadzone"),
        "{error}"
    );
    daemon.send(serde_json::json!({"cmd": "tune", "player": 3, "debounce_ms": 5}));
    let error = daemon
        .wait_for(
            "error",
            |e| e["message"].as_str().unwrap_or("").contains("player 3"),
            3.0,
        )
        .expect("no such player");
    assert!(error["message"]
        .as_str()
        .unwrap_or("")
        .contains("no controller"));

    drop(daemon);
    drop(pad);
    let _ = std::fs::remove_dir_all(&root);
}

// Request: finishing a rebind from the pad, and doing it with no session open.
#[test]
#[ignore = "flaky on CI: dscrawford/danstick#53"]
fn a_seated_pad_is_rebound_and_finished_from_the_pad_with_no_session() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(REBIND);
    let root = std::env::temp_dir().join(format!("danstick-rebind-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pad = TestPad::new(REBIND);
    let mut daemon = Daemon::start(&root, REBIND);

    // Seated through a session then accepted: the daemon grabs and keeps it once closed.
    daemon.send(serde_json::json!({"cmd": "begin", "players": 1}));
    daemon
        .wait_for("state", |e| e["state"] == "assigning", 6.0)
        .expect("assigning");
    pad.hold(FIRST_KEY, 0.6);
    daemon
        .wait_for("claim", |e| e["player"] == 1, 6.0)
        .expect("a hold claims the seat");
    pad.hold(FIRST_KEY + 1, 1.1);
    daemon
        .wait_for("accepted", |_| true, 6.0)
        .expect("a second hold confirms and closes the session");
    daemon
        .wait_for("state", |e| e["state"] == "ready", 6.0)
        .expect("ready, and no session open");
    std::thread::sleep(Duration::from_millis(300));

    // Rebinding needs no session: map is legal with the daemon idle-but-ready.
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "map", "player": 1, "layout": "snes"}));
    let walking = daemon
        .wait_for("mapping", |e| e["done"] == false, 6.0)
        .expect("the wizard opened without a session");
    assert_eq!(walking["player"], 1);
    assert_eq!(walking["layout"]["id"], "snes");
    assert_eq!(
        walking["captured"],
        serde_json::json!({}),
        "nothing stored yet"
    );
    assert!(
        !daemon
            .events
            .iter()
            .any(|e| e["event"] == "state" && e["state"] == "assigning"),
        "a session was opened behind the scenes"
    );
    assert!(
        daemon.last("pads").is_none(),
        "a session announced its pads"
    );

    // Each press is reported as it happens, press and release, in the profile's own terms.
    daemon.events.clear();
    daemon.tap_until_bound(&mut pad, FIRST_KEY + 4, 1);
    let inputs: Vec<&Value> = daemon
        .events
        .iter()
        .filter(|e| e["event"] == "input")
        .collect();
    assert!(
        inputs
            .iter()
            .any(|e| e["kind"] == "button" && e["index"] == 4 && e["value"] == 1),
        "the press was not reported: {inputs:?}"
    );
    assert!(
        inputs
            .iter()
            .any(|e| e["kind"] == "button" && e["index"] == 4 && e["value"] == 0),
        "the release was not reported: {inputs:?}"
    );
    assert_eq!(inputs[0]["player"], 1);
    let two = daemon.tap_until_bound(&mut pad, FIRST_KEY + 5, 2);
    assert_eq!(two["captured"].as_object().map(|c| c.len()), Some(2));
    std::thread::sleep(Duration::from_millis(400));

    // Long-hold A: the finish ring fills, and holding on ends the run with no release.
    // Two controls cannot drive a menu, so this early finish keeps nothing.
    daemon.events.clear();
    pad.emit(EventType::KEY.0, FIRST_KEY + 2, 1);
    daemon.pump(1.2);
    let filling = daemon
        .last("finish")
        .expect("a finish ring is drawn")
        .clone();
    let fraction = filling["frac"].as_f64().expect("frac");
    assert!(
        fraction > 0.2 && fraction < 0.95,
        "half-filled ring, got {filling}"
    );
    assert_eq!(filling["player"], 1);
    let finished = daemon
        .wait_for("mapping", |e| e["done"] == true, 6.0)
        .expect("the hold finished the wizard without a release");
    assert_eq!(
        finished["stored"], false,
        "two controls were saved: {finished}"
    );
    assert!(
        daemon
            .events
            .iter()
            .any(|e| e["event"] == "finish" && e["frac"] == 1.0),
        "the ring is shown full before the wizard closes"
    );
    pad.emit(EventType::KEY.0, FIRST_KEY + 2, 0);
    daemon.pump(0.3);
    let walked = std::fs::read_dir(&daemon.profiles)
        .expect("profiles")
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().contains("one"))
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter_map(|text| serde_json::from_str::<Value>(&text).ok())
        .find(|stored| stored["mappings"][""]["buttons"].is_object());
    assert!(
        walked.is_none(),
        "a two-control walk reached the profile store: {walked:?}"
    );

    // Walked as far as A, B and the d-pad, an early finish keeps it.
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "map", "player": 1, "layout": "snes"}));
    daemon
        .wait_for("mapping", |e| e["done"] == false, 6.0)
        .expect("the wizard opened again");
    for step in 0..8u16 {
        daemon.tap_until_bound(&mut pad, FIRST_KEY + 4 + step, u64::from(step) + 1);
        std::thread::sleep(Duration::from_millis(400));
    }
    daemon.events.clear();
    pad.emit(EventType::KEY.0, FIRST_KEY + 2, 1);
    let finished = daemon
        .wait_for("mapping", |e| e["done"] == true, 6.0)
        .expect("the hold finished the wizard");
    assert_eq!(finished["stored"], true, "{finished}");
    pad.emit(EventType::KEY.0, FIRST_KEY + 2, 0);
    daemon.pump(0.3);

    let stored: Value = serde_json::from_str(
        &std::fs::read_to_string(
            std::fs::read_dir(&daemon.profiles)
                .expect("profiles")
                .flatten()
                .find(|entry| entry.file_name().to_string_lossy().contains("one"))
                .expect("player 1's profile")
                .path(),
        )
        .expect("read"),
    )
    .expect("json");
    let buttons = stored["mappings"][""]["buttons"]
        .as_object()
        .expect("buttons");
    assert_eq!(
        buttons.len(),
        8,
        "an early finish keeps what was bound: {stored}"
    );
    let state = daemon.last("state").expect("state").clone();
    assert_eq!(state["state"], "ready", "no session was ever opened");
    assert_eq!(state["players"][0]["configured"], true);

    // A second run is seeded from the stored capture and guards it.
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "map", "player": 1, "layout": "snes"}));
    let seeded = daemon
        .wait_for("mapping", |e| e["done"] == false, 6.0)
        .expect("the wizard opened again");
    assert_eq!(
        seeded["captured"].as_object().map(|c| c.len()),
        Some(8),
        "the run is seeded from the stored capture: {seeded}"
    );
    pad.tap(FIRST_KEY + 5);
    let conflict = daemon
        .wait_for("mapping", |e| e["conflict"] != "", 6.0)
        .expect("the second control's stored input is named across runs");
    assert_eq!(
        conflict["index"], 1,
        "a shared press is a capture and advances"
    );
    daemon.send(serde_json::json!({"cmd": "cancel"}));
    daemon
        .wait_for("mapping", |e| e["done"] == true, 6.0)
        .expect("cancel closes the wizard");
    daemon
        .wait_for("state", |e| e["state"] == "ready", 6.0)
        .expect("still ready, still no session");

    drop(daemon);
    drop(pad);
    let _ = std::fs::remove_dir_all(&root);
}

// Request: one physical controller is one pad -- Steam's mirror is dropped, and said so.
#[test]
fn steams_mirror_is_listed_as_dropped_beside_the_pad_it_mirrors() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guards = (
        LiveGuard::new(MIRRORED),
        LiveGuard::for_signature(format!("{MIRROR_VID:04x}:{MIRROR_PID:04x}:{MIRROR_NAME}")),
    );
    let root = std::env::temp_dir().join(format!("danstick-mirror-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let list = |json: bool| -> String {
        let mut args = vec!["list"];
        if json {
            args.push("--json");
        }
        let output = Command::new(env!("CARGO_BIN_EXE_danstick-rs"))
            .args(&args)
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("DANSTICK_PROFILE_DIR", root.join("devices"))
            .env("DANSTICK_ONLY_DEVICE", MIRRORED.only)
            .output()
            .expect("list");
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    let mirror = TestPad::with_id(MIRROR_NAME, MIRROR_VID, MIRROR_PID);
    let real = TestPad::new(MIRRORED);
    std::thread::sleep(Duration::from_millis(300));

    let entries: Value = serde_json::from_str(&list(true)).expect("valid JSON");
    let entries = entries.as_array().expect("an array");
    assert_eq!(entries.len(), 2, "{entries:?}");
    let kept: Vec<&Value> = entries.iter().filter(|e| e["dropped"].is_null()).collect();
    assert_eq!(kept.len(), 1, "only the real pad is offered: {entries:?}");
    assert_eq!(kept[0]["controller"]["name"], MIRRORED.name);
    let dropped = entries
        .iter()
        .find(|e| !e["dropped"].is_null())
        .expect("the mirror is listed, not vanished");
    assert_eq!(dropped["controller"]["name"], MIRROR_NAME);
    assert_eq!(dropped["controller"]["vid"], "28de");
    assert_eq!(dropped["controller"]["pid"], "11ff");
    assert!(dropped["player"].is_null() && dropped["virtual"].is_null());
    assert!(
        dropped["dropped"]
            .as_str()
            .expect("a reason")
            .contains("mirrors"),
        "{dropped}"
    );
    let prose = list(false);
    assert!(prose.contains("Left out, on purpose:"), "{prose}");
    assert!(prose.contains(MIRROR_NAME), "{prose}");

    drop(real);
    std::thread::sleep(Duration::from_millis(500));
    let entries: Value = serde_json::from_str(&list(true)).expect("valid JSON");
    let entries = entries.as_array().expect("an array");
    assert_eq!(
        entries.len(),
        1,
        "alone, the mirror is a controller: {entries:?}"
    );
    assert!(entries[0]["dropped"].is_null());
    assert_eq!(entries[0]["controller"]["name"], MIRROR_NAME);
    assert!(
        !list(false).contains("Left out"),
        "nothing dropped when nothing is mirrored"
    );

    drop(mirror);
    let _ = std::fs::remove_dir_all(&root);
}

/// `unseat` frees the seat, stops the clone and forgets the seat on disk --
/// and leaves seating open, so the same hold takes the seat straight back.
#[test]
fn unseat_drops_the_seat_and_the_next_hold_takes_it_again() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(UNSEATED);
    let root = std::env::temp_dir().join(format!("danstick-unseat-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pad = TestPad::new(UNSEATED);
    let mut daemon = Daemon::start(&root, UNSEATED);
    daemon.seat_by_hold(&mut pad);
    let state_dir = daemon.runtime.join("danstick");
    let sdl_db = root.join("sdl_controllers.txt");
    assert_eq!(sdl_mappings_in(&sdl_db), Some(1), "one clone published");

    // Unseating a player nobody holds is an error, not a silent no-op.
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "unseat", "player": 3}));
    assert!(
        daemon.last("error").is_some(),
        "unseating an empty seat was accepted"
    );

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "unseat", "player": 1}));
    let state = daemon
        .wait_for(
            "state",
            |e| e["players"].as_array().map(Vec::len) == Some(0),
            5.0,
        )
        .expect("a state with nobody seated");
    assert_eq!(state["state"], "idle");
    assert!(
        daemon
            .events
            .iter()
            .any(|e| e["event"] == "controller" && e["action"] == "removed" && e["player"] == 1),
        "no removal was announced for player 1"
    );
    assert!(
        !daemon
            .events
            .iter()
            .any(|event| event["event"] == "state" && event["state"] == "assigning"),
        "unseat opened a session"
    );
    let saved = std::fs::read_to_string(state_dir.join("assignments.json")).expect("saved");
    let saved: Value = serde_json::from_str(&saved).expect("json");
    assert_eq!(
        saved.as_array().map(Vec::len),
        Some(0),
        "the seat survived on disk"
    );
    // Other journeys publish a "danstick Player 1" of their own, so this reads consumer files.
    assert_eq!(
        sdl_mappings_in(&sdl_db),
        Some(0),
        "the clone outlived the seat"
    );

    // Seating was not closed by any of that: the next hold is player 1 again.
    daemon.events.clear();
    let claim = daemon.hold_until_claimed(&mut pad, |_| true);
    assert_eq!(claim["player"], 1);
    daemon
        .wait_for("state", |e| e["state"] == "ready", 5.0)
        .expect("ready again");

    // And with no player named, everybody goes.
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "unseat"}));
    let state = daemon
        .wait_for(
            "state",
            |e| e["players"].as_array().map(Vec::len) == Some(0),
            5.0,
        )
        .expect("nobody seated after unseat with no player");
    assert_eq!(state["state"], "idle");

    drop(daemon);
    drop(pad);
    let _ = std::fs::remove_dir_all(&root);
}

/// The same daemon, restarted: plain brings yesterday's seat back, `--fresh` does not.
#[test]
fn a_fresh_daemon_starts_with_nobody_seated() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(FRESH);
    let root = std::env::temp_dir().join(format!("danstick-fresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pad = TestPad::new(FRESH);

    let mut daemon = Daemon::start(&root, FRESH);
    daemon.seat_by_hold(&mut pad);
    drop(daemon);

    // Restoring a real pad republishes it before the first client is greeted.
    let mut daemon = Daemon::start(&root, FRESH);
    let state = daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    assert_eq!(
        state["players"].as_array().map(Vec::len),
        Some(1),
        "a plain restart forgot the seat: {state}"
    );
    assert_eq!(state["following"], Value::Null);
    drop(daemon);

    let mut daemon = Daemon::start_with(&root, FRESH, &["--fresh"]);
    let state = daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    assert_eq!(
        state["players"].as_array().map(Vec::len),
        Some(0),
        "--fresh restored the seat: {state}"
    );
    assert_eq!(state["state"], "idle");
    drop(daemon);
    drop(pad);
    let _ = std::fs::remove_dir_all(&root);
}

/// `--follow PID` ends the daemon when that pid is gone, and says so in `state`.
#[test]
fn a_daemon_that_follows_a_pid_ends_when_it_does() {
    let root = std::env::temp_dir().join(format!("danstick-follow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut leader = Command::new("sleep")
        .arg("60")
        .stdout(Stdio::null())
        .spawn()
        .expect("a process to follow");
    let pid = leader.id().to_string();

    let mut daemon = Daemon::start_with(&root, FOLLOWER, &["--follow", &pid]);
    let state = daemon.last("state").expect("a greeting").clone();
    assert_eq!(state["following"], leader.id());
    // Seating open and no client connected: the shape of a game in progress.
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));
    assert!(
        !daemon.exited_within(1.0),
        "the daemon ended while its pid was alive"
    );

    leader.kill().expect("kill");
    let _ = leader.wait();
    assert!(
        daemon.exited_within(3.0),
        "the daemon outlived the pid it follows"
    );
    assert!(
        !daemon
            .runtime
            .join("danstick")
            .join("danstick.sock")
            .exists(),
        "the socket was left behind"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A pid that is already gone at startup is not waited for.
#[test]
fn following_a_pid_that_is_already_gone_ends_at_once() {
    let root = std::env::temp_dir().join(format!("danstick-follow-gone-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut gone = Command::new("true").spawn().expect("a short process");
    let pid = gone.id().to_string();
    let _ = gone.wait();

    let mut daemon = Daemon::start_with(&root, FOLLOWER, &["--follow", &pid]);
    assert!(
        daemon.exited_within(3.0),
        "the daemon waited for a pid that never existed"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Mapping lines in an SDL controller db, header comments aside.
fn sdl_mappings_in(path: &Path) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(
        text.lines()
            .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
            .count(),
    )
}

/// `seat_keyboard` seats the keyboard as the next player with no device behind
/// it; a pad seated after it takes the seat after, and every consumer says so.
#[test]
fn the_keyboard_takes_a_seat_by_command_and_a_pad_sits_after_it() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(KEYSEAT);
    let root = std::env::temp_dir().join(format!("danstick-keyseat-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pad = TestPad::new(KEYSEAT);
    let mut daemon = Daemon::start(&root, KEYSEAT);
    let state_dir = daemon.runtime.join("danstick");
    let gcpad = root.join("config/dolphin-emu/GCPadNew.ini");

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "seat_keyboard"}));
    let claim = daemon
        .wait_for("claim", |e| e["name"] == KEYBOARD_SEAT_NAME, 5.0)
        .expect("the keyboard took a seat");
    assert_eq!(claim["player"], 1);
    assert_eq!(claim["icon"], "keyboard-mouse");
    let state = daemon
        .wait_for(
            "state",
            |e| e["players"].as_array().map(Vec::len) == Some(1),
            5.0,
        )
        .expect("a state with the keyboard seated");
    assert_eq!(state["players"][0]["player"], 1);
    assert_eq!(state["players"][0]["keyboard"], true);
    assert_eq!(
        state["players"][0]["mouse"], true,
        "the desk's mouse belongs to this seat too"
    );
    assert_eq!(state["players"][0]["name"], KEYBOARD_SEAT_NAME);
    assert_eq!(state["players"][0]["icon"], "keyboard-mouse");
    let saved = std::fs::read_to_string(state_dir.join("assignments.json")).expect("saved");
    assert!(
        saved.contains("\"keyboard\""),
        "the seat was not saved: {saved}"
    );
    let ini = std::fs::read_to_string(&gcpad).expect("Dolphin config");
    assert!(
        ini.contains("[GCPad1]\nDevice = XInput2/0/Virtual core pointer\n"),
        "{ini}"
    );

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "seat_keyboard"}));
    assert!(
        daemon.last("error").is_some(),
        "the keyboard was seated twice"
    );

    // A pad seated after the keyboard is player 2.
    daemon.seat_by_hold_as(&mut pad, 2);
    let state = daemon.last("state").expect("state").clone();
    let players = state["players"].as_array().expect("players");
    assert_eq!(players.len(), 2, "{state}");
    assert_eq!(players[0]["keyboard"], true);
    assert_eq!(players[1]["player"], 2);
    assert_eq!(players[1]["published"], true);
    let ini = std::fs::read_to_string(&gcpad).expect("Dolphin config");
    assert!(
        ini.contains("[GCPad1]\nDevice = XInput2/0/Virtual core pointer\n"),
        "{ini}"
    );
    assert!(
        ini.contains("[GCPad2]\nDevice = SDL/0/danstick Player 2\n"),
        "{ini}"
    );

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "unseat", "player": 1}));
    let state = daemon
        .wait_for(
            "state",
            |e| e["players"].as_array().map(Vec::len) == Some(1),
            5.0,
        )
        .expect("one player left");
    assert_eq!(state["players"][0]["player"], 2);
    let saved = std::fs::read_to_string(state_dir.join("assignments.json")).expect("saved");
    assert!(
        !saved.contains("\"keyboard\""),
        "the keyboard seat survived on disk"
    );

    drop(daemon);
    drop(pad);
    let _ = std::fs::remove_dir_all(&root);
}

/// A pad switched on during a session joins it: `pads` says so, a hold on it
/// claims a seat, and when it goes away `pads` says that too.
#[test]
fn a_pad_switched_on_during_a_session_can_take_a_seat() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _first = LiveGuard::new(LATE_FIRST);
    let _second = LiveGuard::new(LATE_SECOND);
    let root = std::env::temp_dir().join(format!("danstick-late-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let _one = TestPad::new(LATE_FIRST);
    let mut daemon = Daemon::start(&root, LATE_FIRST);
    daemon.pump(1.5);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "begin", "players": 2}));
    daemon
        .wait_for("state", |e| e["state"] == "assigning", 6.0)
        .expect("a session");
    assert_eq!(
        daemon.last("pads").map(|e| e["count"].clone()),
        Some(1.into())
    );

    let mut two = TestPad::new(LATE_SECOND);
    daemon
        .wait_for("pads", |e| e["count"] == 2, 6.0)
        .expect("the late pad was admitted to the session");
    daemon.pump(1.5);
    let claim = daemon.hold_until_claimed(&mut two, |e| e["name"] == LATE_SECOND.name);
    assert_eq!(claim["player"], 1);

    daemon.events.clear();
    drop(two);
    daemon
        .wait_for("pads", |e| e["count"] == 1, 6.0)
        .expect("the departed pad was counted out");
    daemon.send(serde_json::json!({"cmd": "cancel"}));
    daemon
        .wait_for("state", |e| e["state"] != "assigning", 6.0)
        .expect("the session ended cleanly");

    drop(daemon);
    let _ = std::fs::remove_dir_all(&root);
}

/// A uinput keyboard: letters and Enter, so it classifies as one.
fn test_keyboard(name: &str, vid: u16) -> VirtualDevice {
    let mut keys = AttributeSet::<KeyCode>::new();
    for code in KeyCode::KEY_Q.0..=KeyCode::KEY_M.0 {
        keys.insert(KeyCode::new(code));
    }
    keys.insert(KeyCode::KEY_A);
    keys.insert(KeyCode::KEY_ENTER);
    keys.insert(KeyCode::KEY_SPACE);
    let device = VirtualDevice::builder()
        .expect("uinput")
        .name(name)
        .input_id(InputId::new(BusType::BUS_USB, vid, 0x0f01, 1))
        .with_keys(&keys)
        .expect("keys")
        .build()
        .expect("a virtual keyboard");
    std::thread::sleep(Duration::from_millis(500));
    device
}

/// Whether the node can be grabbed by us, i.e. nobody else holds it.
fn grabbable(path: &Path) -> bool {
    let Ok(mut device) = evdev::Device::open(path) else {
        return false;
    };
    let ok = device.grab().is_ok();
    let _ = device.ungrab();
    ok
}

/// A seated pad's keyboard sibling is held by danstick, and released with the seat.
#[test]
fn a_seated_pads_keyboard_sibling_is_held_and_released_with_the_seat() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::for_signature(format!(
        "{:04x}:{:04x}:{}",
        danstick_input::siblings::VALVE_VID,
        SIBLING.pid,
        SIBLING.name
    ));
    let root = std::env::temp_dir().join(format!("danstick-sibling-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut keyboard = test_keyboard(SIBLING_KEYBOARD_NAME, danstick_input::siblings::VALVE_VID);
    let keyboard_node = keyboard
        .enumerate_dev_nodes_blocking()
        .expect("nodes")
        .flatten()
        .find(|path| path.to_string_lossy().contains("/dev/input/event"))
        .expect("the keyboard's node");
    let mut pad = TestPad::with_id(
        SIBLING.name,
        danstick_input::siblings::VALVE_VID,
        SIBLING.pid,
    );
    let mut daemon = Daemon::start(&root, SIBLING);
    daemon.pump(1.5);
    assert!(
        grabbable(&keyboard_node),
        "nobody should hold the keyboard yet"
    );

    // Seating open: the pad is a candidate, so its keyboard is already held.
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));
    daemon.pump(1.5);
    assert!(
        !grabbable(&keyboard_node),
        "the candidate pad's keyboard is not held"
    );

    daemon.hold_until_claimed(&mut pad, |_| true);
    daemon.send(serde_json::json!({"cmd": "seating", "open": false}));
    daemon.pump(1.0);
    assert!(
        !grabbable(&keyboard_node),
        "the seated pad's keyboard is not held"
    );

    daemon.send(serde_json::json!({"cmd": "unseat"}));
    daemon
        .wait_for(
            "state",
            |e| e["players"].as_array().map(Vec::len) == Some(0),
            5.0,
        )
        .expect("unseated");
    // Waited for rather than pumped for: the promise is only that it comes back, not how fast.
    let released = (0..40).any(|_| {
        daemon.pump(0.2);
        grabbable(&keyboard_node)
    });
    assert!(released, "the keyboard was not released with the seat");

    drop(daemon);
    drop(pad);
    drop(keyboard);
    let _ = std::fs::remove_dir_all(&root);
}

/// The only profile the daemon wrote, as JSON.
fn only_profile(dir: &Path) -> Value {
    let path = std::fs::read_dir(dir)
        .expect("the profile directory")
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .expect("a profile was written");
    serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json")
}

/// `bind` captures one press onto one control; with `add`, beside the binding
/// it already has, which is stored as a list whose first entry is unchanged.
#[test]
fn one_control_is_bound_on_its_own_and_can_take_a_second_input() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(BINDER);
    let root = std::env::temp_dir().join(format!("danstick-bind-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pad = TestPad::new(BINDER);
    let mut daemon = Daemon::start(&root, BINDER);
    daemon.seat_by_hold(&mut pad);

    // A control nobody has heard of is refused, not guessed at.
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "bind", "player": 1, "control": "nonsense"}));
    assert!(
        daemon.last("error").is_some(),
        "an unknown control was accepted"
    );

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "bind", "player": 1, "control": "b"}));
    daemon
        .wait_for(
            "mapping",
            |e| e["done"] == false && e["control"] == "b",
            5.0,
        )
        .expect("the wizard asked for b alone");
    pad.tap(FIRST_KEY + 1);
    daemon
        .wait_for("mapping", |e| e["done"] == true, 5.0)
        .expect("one press ended the run");
    let profile = only_profile(&daemon.profiles);
    let first = profile["buttons"]["b"].clone();
    assert_eq!(
        first["kind"], "button",
        "one input is one object: {profile}"
    );
    assert!(!first.is_array());

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "bind", "player": 1, "control": "b", "add": true}));
    daemon
        .wait_for(
            "mapping",
            |e| e["done"] == false && e["control"] == "b",
            5.0,
        )
        .expect("the wizard asked for b again");
    pad.tap(FIRST_KEY + 3);
    daemon
        .wait_for("mapping", |e| e["done"] == true, 5.0)
        .expect("the second press ended the run");
    let profile = only_profile(&daemon.profiles);
    let listed = profile["buttons"]["b"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| panic!("b should now be a list: {profile}"));
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0], first, "the first input is exactly what it was");
    assert_ne!(listed[1], first, "and the second is a different input");

    drop(daemon);
    drop(pad);
    let _ = std::fs::remove_dir_all(&root);
}

/// Whether `clone` reports `code` at `value` within `seconds`.
fn clone_reports(clone: &mut evdev::Device, code: u16, value: i32, seconds: f64) -> bool {
    let deadline = Instant::now() + Duration::from_secs_f64(seconds);
    while Instant::now() < deadline {
        if let Ok(events) = clone.fetch_events() {
            if events
                .filter(|e| e.event_type() == EventType::KEY)
                .any(|e| e.code() == code && e.value() == value)
            {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// danstick#9: a back button added to A presses A on the clone, is named in the
/// `mapping` that ends the run, and goes again with `forget`.
#[test]
fn a_back_button_added_to_a_presses_a_until_it_is_forgotten() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    const R4: u16 = 0x225;
    let _guard = LiveGuard::new(GRIPPER);
    let root = std::env::temp_dir().join(format!("danstick-grip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pad = TestPad::with_grips(GRIPPER);
    // Fixed slots: this daemon's own clone node, not another journey's Player 1.
    let mut daemon = Daemon::start_with_env(&root, GRIPPER, &[], &[("DANSTICK_SLOTS", "fixed")]);
    let before = daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    daemon.seat_by_hold_as(&mut pad, 1);
    pad.emit(EventType::KEY.0, FIRST_KEY, 0);
    let mut clone = evdev::Device::open(&standing(&before)[&1]).expect("player 1's clone");
    clone.set_nonblocking(true).expect("nonblocking");
    daemon.pump(0.5);
    while clone.fetch_events().is_ok_and(|mut e| e.next().is_some()) {}

    pad.emit(EventType::KEY.0, R4, 1);
    assert!(
        !clone_reports(&mut clone, FIRST_KEY, 1, 0.5),
        "R4 pressed A before anything was bound"
    );
    pad.emit(EventType::KEY.0, R4, 0);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "bind", "player": 1, "control": "a", "add": true}));
    daemon
        .wait_for(
            "mapping",
            |e| e["done"] == false && e["control"] == "a",
            5.0,
        )
        .expect("the wizard asked for a");
    pad.tap(R4);
    let done = daemon
        .wait_for("mapping", |e| e["done"] == true, 5.0)
        .expect("R4 ended the run")
        .clone();
    assert_eq!(done["input"], "paddle1", "the run names R4: {done}");
    let profile = only_profile(&daemon.profiles);
    assert!(
        profile["buttons"]["a"].is_array(),
        "R4 is A's second input: {profile}"
    );
    assert!(
        profile["buttons"]["b"].is_object(),
        "the pad's own controls stay beside R4, not R4 alone: {profile}"
    );
    // A second input is the game's: the picker's clone stays the pad's own (UI controls are fixed).
    daemon.pump(0.5);
    while clone.fetch_events().is_ok_and(|mut e| e.next().is_some()) {}
    pad.emit(EventType::KEY.0, R4, 1);
    assert!(
        !clone_reports(&mut clone, FIRST_KEY, 1, 0.5),
        "R4 pressed A in the picker: a walk reached the UI"
    );
    pad.emit(EventType::KEY.0, R4, 0);
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "scope", "console": "snes"}));
    daemon
        .wait_for("state", |e| e["scope"]["console"] == "snes", 5.0)
        .expect("the scope never took");
    daemon.pump(0.5);

    while clone.fetch_events().is_ok_and(|mut e| e.next().is_some()) {}
    pad.emit(EventType::KEY.0, R4, 1);
    assert!(
        clone_reports(&mut clone, FIRST_KEY, 1, 1.0),
        "R4 did not press A"
    );
    pad.emit(EventType::KEY.0, R4, 0);
    assert!(
        clone_reports(&mut clone, FIRST_KEY, 0, 1.0),
        "A stayed down"
    );
    for code in [FIRST_KEY, FIRST_KEY + 1] {
        pad.emit(EventType::KEY.0, code, 1);
        assert!(
            clone_reports(&mut clone, code, 1, 1.0),
            "{code:#x} went dead when R4 joined A"
        );
        pad.emit(EventType::KEY.0, code, 0);
        assert!(
            clone_reports(&mut clone, code, 0, 1.0),
            "{code:#x} stayed down"
        );
    }

    // A pad whose layout has no back buttons cannot walk one alone.
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "bind", "player": 1, "control": "paddle1"}));
    daemon
        .wait_for("error", |_| true, 5.0)
        .expect("the generic layout has no paddle1");

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "forget", "player": 1, "scope": "", "control": "a"}));
    daemon
        .wait_for("state", |_| true, 5.0)
        .expect("forget is answered by state");
    assert!(daemon.last("error").is_none(), "{:?}", daemon.last("error"));
    daemon.pump(0.5);
    while clone.fetch_events().is_ok_and(|mut e| e.next().is_some()) {}
    pad.emit(EventType::KEY.0, R4, 1);
    assert!(
        !clone_reports(&mut clone, FIRST_KEY, 1, 0.5),
        "R4 still pressed A after forget"
    );
    pad.emit(EventType::KEY.0, R4, 0);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "forget", "player": 1, "scope": "", "control": "a"}));
    daemon
        .wait_for("error", |_| true, 5.0)
        .expect("nothing is left to forget");

    drop(daemon);
    drop(pad);
    let _ = std::fs::remove_dir_all(&root);
}

/// Emit a key press or release on a uinput keyboard.
fn key(device: &mut VirtualDevice, code: u16, value: i32) {
    device
        .emit(&[evdev::InputEvent::new(evdev::EventType::KEY.0, code, value)])
        .expect("emit");
}

/// A held space bar seats the keyboard mid-game, reported like a pad's hold,
/// and the key still reaches whoever has focus.
#[test]
fn a_held_space_bar_seats_the_keyboard_and_is_never_grabbed() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-desk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");

    let mut keyboard = test_keyboard(DESK_KEYBOARD_NAME, 0x1209);
    let node = keyboard
        .enumerate_dev_nodes_blocking()
        .expect("nodes")
        .flatten()
        .find(|path| path.to_string_lossy().contains("/dev/input/event"))
        .expect("the keyboard's node");

    let mut daemon = Daemon::start(&root, DESK);
    daemon.pump(1.0);
    // Seating open with a hold GOTG's length, so the fill is worth watching.
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4, "hold": 1.5}));
    daemon.pump(1.5);

    // Read, not grabbed: the space bar still reaches the game and the desktop.
    assert!(
        grabbable(&node),
        "danstick grabbed the desk's keyboard: {}",
        node.display()
    );

    daemon.events.clear();
    key(&mut keyboard, KeyCode::KEY_SPACE.0, 1);
    daemon.pump(0.6);
    let climbing = daemon
        .last("progress")
        .cloned()
        .expect("a held space bar filled nothing");
    assert_eq!(climbing["name"], KEYBOARD_SEAT_NAME, "{climbing}");
    assert_eq!(climbing["node"], "", "the keyboard has no node of its own");
    assert_eq!(climbing["player"], 1, "{climbing}");
    assert!(
        climbing["frac"]
            .as_f64()
            .is_some_and(|f| f > 0.0 && f < 1.0),
        "a fill that was already finished or empty: {climbing}"
    );
    key(&mut keyboard, KeyCode::KEY_SPACE.0, 0);
    daemon.pump(0.6);
    assert_eq!(
        daemon.last("progress").map(|e| e["frac"].clone()),
        Some(serde_json::json!(0.0)),
        "letting go did not stop the fill"
    );
    assert!(daemon.last("claim").is_none(), "a half hold took a seat");

    daemon.events.clear();
    key(&mut keyboard, KeyCode::KEY_SPACE.0, 1);
    let claim = daemon
        .wait_for("claim", |e| e["name"] == KEYBOARD_SEAT_NAME, 6.0)
        .expect("a full hold took no seat");
    assert_eq!(claim["player"], 1, "{claim}");
    assert_eq!(claim["icon"], "keyboard-mouse", "{claim}");
    let event = node
        .file_name()
        .expect("eventN")
        .to_string_lossy()
        .into_owned();
    assert_eq!(claim["keyboards"], serde_json::json!([event]), "{claim}");
    let state = daemon
        .wait_for("state", |e| e["players"][0]["keyboard"] == true, 5.0)
        .expect("no state with the keyboard seated");
    assert_eq!(state["players"][0]["player"], 1, "{state}");
    assert_eq!(
        state["players"][0]["keyboards"],
        serde_json::json!([event]),
        "the seat does not say which keyboard took it: {state}"
    );
    assert_eq!(state["players"][0]["mouse"], true, "{state}");

    daemon.events.clear();
    key(&mut keyboard, KeyCode::KEY_SPACE.0, 0);
    daemon.pump(0.3);
    daemon.events.clear();
    key(&mut keyboard, KeyCode::KEY_SPACE.0, 1);
    daemon.pump(2.5);
    key(&mut keyboard, KeyCode::KEY_SPACE.0, 0);
    assert!(
        daemon.last("progress").is_none(),
        "a seated keyboard filled again: {:?}",
        daemon.last("progress")
    );
    assert!(
        daemon.last("claim").is_none(),
        "the keyboard took a second seat"
    );
    assert!(
        grabbable(&node),
        "danstick grabbed the keyboard once it was seated"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A space bar held on a pad's own keyboard, before or after the pad is known, seats nobody (#60).
#[test]
fn a_pads_own_keyboard_never_takes_the_keyboard_seat() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::for_signature(format!(
        "{:04x}:{:04x}:{}",
        danstick_input::siblings::VALVE_VID,
        LIZARD.pid,
        LIZARD.name
    ));
    let root = std::env::temp_dir().join(format!("danstick-lizard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut keyboard = test_keyboard(LIZARD_KEYBOARD_NAME, danstick_input::siblings::VALVE_VID);
    let mut daemon = Daemon::start(&root, LIZARD);
    daemon.pump(1.0);
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4, "hold": 1.5}));
    daemon.pump(1.0);

    // Down before the pad exists, so it is read as a desk keyboard.
    daemon.events.clear();
    key(&mut keyboard, KeyCode::KEY_SPACE.0, 1);
    daemon.pump(0.4);
    assert!(
        daemon.last("progress").is_some(),
        "the keyboard was not read before its pad came: the test proves nothing"
    );
    let mut pad = TestPad::with_id(LIZARD.name, danstick_input::siblings::VALVE_VID, LIZARD.pid);
    daemon.pump(3.5);
    assert!(
        daemon.last("claim").is_none(),
        "a space bar on the pad's own keyboard took a seat: {:?}",
        daemon.last("claim")
    );
    key(&mut keyboard, KeyCode::KEY_SPACE.0, 0);

    // Seated, the pad's keyboard holding space is still nobody. `hold_until_claimed` holds 0.6 s.
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4, "hold": 0.25}));
    daemon.pump(0.5);
    let claim = daemon.hold_until_claimed(&mut pad, |e| e["name"] != KEYBOARD_SEAT_NAME);
    assert_eq!(claim["player"], 1, "{claim}");
    daemon.events.clear();
    key(&mut keyboard, KeyCode::KEY_SPACE.0, 1);
    daemon.pump(3.0);
    key(&mut keyboard, KeyCode::KEY_SPACE.0, 0);
    assert!(
        daemon.last("claim").is_none(),
        "a seated pad's keyboard took the keyboard seat: {:?}",
        daemon.last("claim")
    );

    drop(daemon);
    drop(pad);
    drop(keyboard);
    let _ = std::fs::remove_dir_all(&root);
}

/// Percentile of an already-sorted sample.
fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let at = ((sorted.len() - 1) as f64 * fraction).round() as usize;
    sorted[at]
}

/// A seated player's presses, timed from write to clone read while three more join; a
/// measurement, not a promise, so it is ignored and prints.
///
///     cargo test -p danstick-rs --test daemon_journey -- --ignored --nocapture seated_player
#[test]
#[ignore]
fn a_seated_players_presses_while_others_hold_to_join() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-latency-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");

    let mut seated = TestPad::with_id(LATENCY.name, 0x1209, LATENCY.pid);
    let mut joiners: Vec<TestPad> = ["b", "c", "d"]
        .iter()
        .enumerate()
        .map(|(at, letter)| {
            TestPad::with_id(
                &format!("DANSTICK RSTESTPRESSTIME {letter}"),
                0x1209,
                LATENCY.pid + 1 + at as u16,
            )
        })
        .collect();
    let mut daemon = Daemon::start_logging(&root, LATENCY);
    daemon.pump(1.5);
    daemon.seat_by_hold_as(&mut seated, 1);
    let state = daemon.last("state").expect("state").clone();
    let node = format!(
        "/dev/input/{}",
        state["players"][0]["node"]
            .as_str()
            .expect("player 1's node")
    );
    // The clone, not the source: `node` is the physical pad.
    let clone_path = danstick_input::pad::clone_nodes()
        .get("danstick Player 1")
        .cloned()
        .unwrap_or_else(|| PathBuf::from(&node));
    let mut clone = evdev::Device::open(&clone_path).expect("player 1's clone");
    clone.set_nonblocking(true).expect("nonblocking");
    while clone.fetch_events().is_ok_and(|mut e| e.next().is_some()) {}

    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4, "hold": 1.0}));
    daemon.pump(0.5);

    let mut quiet: Vec<f64> = Vec::new();
    let mut busy: Vec<f64> = Vec::new();
    let start = Instant::now();
    let mut next_join = 0usize;
    let mut value = 0;
    let mut lost = 0usize;
    while start.elapsed() < Duration::from_secs_f64(4.0) {
        let t = start.elapsed().as_secs_f64();
        // Three people pick up pads 0.3s apart, a second into the run.
        if next_join < joiners.len() && t >= 1.0 + 0.3 * next_join as f64 {
            joiners[next_join].emit(EventType::KEY.0, FIRST_KEY, 1);
            next_join += 1;
        }
        value = 1 - value;
        let wrote = Instant::now();
        seated.emit(EventType::KEY.0, FIRST_KEY, value);
        let mut seen = None;
        while wrote.elapsed() < Duration::from_millis(200) {
            if let Ok(events) = clone.fetch_events() {
                if events
                    .filter(|e| e.event_type() == EventType::KEY)
                    .any(|e| e.value() == value)
                {
                    seen = Some(wrote.elapsed().as_secs_f64() * 1000.0);
                    break;
                }
            }
            std::hint::spin_loop();
        }
        // A press that never arrived counts as the deadline, the worst case, not a missing one.
        let ms = seen.unwrap_or(200.0);
        if seen.is_none() {
            lost += 1;
        }
        if t < 1.0 {
            quiet.push(ms)
        } else {
            busy.push(ms)
        }
        daemon.pump(0.0);
        std::thread::sleep(Duration::from_millis(15));
    }
    for pad in &mut joiners {
        pad.emit(EventType::KEY.0, FIRST_KEY, 0);
    }
    daemon.pump(0.5);

    quiet.sort_by(f64::total_cmp);
    busy.sort_by(f64::total_cmp);
    let claims = daemon
        .events
        .iter()
        .filter(|e| e["event"] == "claim")
        .count();
    eprintln!(
        "LATENCY quiet n={} p50={:.2} p95={:.2} | three holding n={} p50={:.2} p95={:.2} max={:.2} | late>200ms={lost} | claims={claims}",
        quiet.len(),
        percentile(&quiet, 0.5),
        percentile(&quiet, 0.95),
        busy.len(),
        percentile(&busy, 0.5),
        percentile(&busy, 0.95),
        busy.last().copied().unwrap_or(f64::NAN),
    );
    let log = std::fs::read_to_string(root.join("daemon.log")).unwrap_or_default();
    for line in log.lines().filter(|l| l.contains("PHASE")) {
        eprintln!("{line}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_press_made_while_a_claim_is_handled_still_takes_a_seat() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-midclaim-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");

    let mut pads = four_pads(MIDCLAIM);
    let mut daemon = Daemon::start(&root, MIDCLAIM);
    daemon.pump(1.5);
    daemon.seat_by_hold_as(&mut pads[0], 1);
    daemon.seat_by_hold_as(&mut pads[1], 2);
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4, "hold": 0.5}));
    daemon.pump(0.5);

    // The fourth presses the moment the third's claim is announced, while it is still handled.
    daemon.events.clear();
    pads[2].emit(EventType::KEY.0, FIRST_KEY, 1);
    daemon
        .wait_for("claim", |e| e["player"] == 3, 5.0)
        .expect("the third pad never claimed");
    pads[3].emit(EventType::KEY.0, FIRST_KEY, 1);
    pads[2].emit(EventType::KEY.0, FIRST_KEY, 0);

    let claim = daemon.wait_for("claim", |e| e["player"] == 4, 6.0);
    pads[3].emit(EventType::KEY.0, FIRST_KEY, 0);
    assert!(
        claim.is_some(),
        "a press made during another claim was lost: that one hold never took a seat"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A seat's `state` goes out before its files are written, however full the room, and the
/// `controller` `added` announcement follows with them.
#[test]
fn a_seats_state_comes_before_its_files_however_full_the_room() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-statefirst-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");

    let mut pads = four_pads(STATEFIRST);
    let mut daemon = Daemon::start(&root, STATEFIRST);
    daemon.pump(1.5);

    for (at, pad) in pads.iter_mut().enumerate() {
        let player = at as u64 + 1;
        daemon.seat_by_hold_as(pad, player);
        daemon
            .wait_for(
                "controller",
                |e| e["action"] == "added" && e["player"] == player,
                5.0,
            )
            .expect("the seat's files were never announced");
        let seated = daemon
            .events
            .iter()
            .position(|e| {
                e["event"] == "state"
                    && e["players"]
                        .as_array()
                        .is_some_and(|players| players.iter().any(|p| p["player"] == player))
            })
            .expect("no state with the new seat");
        let announced = daemon
            .events
            .iter()
            .position(|e| e["event"] == "controller" && e["player"] == player)
            .expect("no announcement");
        assert!(
            seated < announced,
            "player {player}'s state waited for its files (state at {seated}, files at {announced})"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// The 360's GUID fragment -- vendor 045e, product 028e -- in an SDL line.
const XBOX360_GUID: &str = "5e0400008e02";

/// A daemon asked for another identity republishes every clone under it and
/// keeps every seat: nobody seated has to sit down again.
#[test]
fn switching_identity_keeps_every_seat() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-switch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let sdl = root.join("sdl_controllers.txt");

    let mut pad = TestPad::new(SWITCH);
    let mut daemon =
        Daemon::start_with_env(&root, SWITCH, &[], &[("DANSTICK_PAD_IDENTITY", "mirror")]);
    daemon.pump(1.5);
    daemon.seat_by_hold_as(&mut pad, 1);
    assert_eq!(daemon.last("state").expect("state")["identity"], "mirror");
    let before = std::fs::read_to_string(&sdl).unwrap_or_default();
    assert!(
        !before.contains(XBOX360_GUID),
        "a mirror clone is not a 360: {before}"
    );

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "identity", "mode": "xbox360"}));
    let state = daemon
        .wait_for("state", |e| e["identity"] == "xbox360", 8.0)
        .expect("the identity never changed");
    assert_eq!(state["players"][0]["player"], 1, "{state}");
    assert_eq!(
        state["players"][0]["published"], true,
        "the seat's clone did not come back: {state}"
    );
    let after = std::fs::read_to_string(&sdl).expect("the SDL database");
    assert!(
        after.contains(XBOX360_GUID),
        "player 1's clone is not the 360 now: {after}"
    );

    // The numbered 360 is the same pad with player 1's number in its version.
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "identity", "mode": "xbox360-numbered"}));
    let state = daemon
        .wait_for("state", |e| e["identity"] == "xbox360-numbered", 8.0)
        .expect("the numbered identity was never taken");
    assert_eq!(state["players"][0]["published"], true, "{state}");
    let numbered = std::fs::read_to_string(&sdl).expect("the SDL database");
    assert!(
        numbered.contains(&format!("{XBOX360_GUID}00000100")),
        "player 1's clone does not carry its number: {numbered}"
    );
    assert!(
        !numbered.contains(&format!("{XBOX360_GUID}00001001")),
        "player 1's clone still wears the shared 360 version: {numbered}"
    );

    // A name that is no identity is refused, with nothing changed.
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "identity", "mode": "xbox"}));
    assert!(
        daemon.last("error").is_some(),
        "an unknown identity was taken"
    );

    daemon.send(serde_json::json!({"cmd": "identity", "mode": "mirror"}));
    let state = daemon
        .wait_for("state", |e| e["identity"] == "mirror", 8.0)
        .expect("the identity never came back");
    assert_eq!(state["players"][0]["player"], 1, "{state}");
    let _ = std::fs::remove_dir_all(&root);
}

/// `danstick-rs exec`, pointed at the daemon under `root` the way a launch is.
fn exec_under(root: &Path, id: PadId, args: &[&str]) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_danstick-rs"))
        .arg("exec")
        .args(args)
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("DANSTICK_PROFILE_DIR", root.join("profiles"))
        .env("DANSTICK_ONLY_DEVICE", id.only)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("danstick-rs exec")
}

const STEAMCOPY: PadId = PadId {
    name: "DANSTICK RSTESTSTEAMCOPY",
    pid: 0x1094,
    only: "RSTESTSTEAMCOPY",
};

/// A game under `exec` reads danstick's clones, never Steam's copy of a pad:
/// a copy grabbed by a seat taken mid-game keeps whatever it last said.
#[test]
fn a_game_under_exec_cannot_open_steams_copy_of_a_pad() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-steamcopy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let seen = root.join("seen");

    // A pad danstick reads itself makes discovery drop the copy, as a Steam Controller on hidraw does.
    let _pad = TestPad::new(STEAMCOPY);
    let mut copy = steam_pad(STEAMCOPY, 0);
    let copy_node = copy.event();
    let mut daemon = Daemon::start_with_env(&root, STEAMCOPY, &[], &[("DANSTICK_SLOTS", "fixed")]);
    let state = daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    let clone_node = Path::new(&standing(&state)[&1])
        .file_name()
        .and_then(|name| name.to_str())
        .expect("slot 1's node")
        .to_owned();

    let probe = format!("ls /dev/input > {}", seen.display());
    let mut exec = exec_under(&root, STEAMCOPY, &["--", "sh", "-c", &probe]);
    let status = exec.wait().expect("exec ran");
    assert!(status.success(), "the probe failed: {status}");
    let visible = std::fs::read_to_string(&seen).expect("what the game saw");
    let visible: Vec<&str> = visible.lines().collect();
    assert!(
        visible.contains(&clone_node.as_str()),
        "the game cannot see slot 1's clone {clone_node}: {visible:?}"
    );
    assert!(
        !visible.contains(&copy_node.as_str()),
        "the game can open Steam's copy {copy_node}: {visible:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A launch that wants N seats makes them exist before it builds its bind
/// plan -- the seated player kept, the rest reserved, the daemon on the 360
/// identity for it -- and gives all of it back when the game ends.
#[test]
fn exec_reserves_the_seats_a_launch_wants_and_gives_them_back() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-execres-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let seen = root.join("seen");

    let mut pad = TestPad::new(EXEC_RESERVE);
    let mut daemon = Daemon::start_with_env(
        &root,
        EXEC_RESERVE,
        &[],
        &[("DANSTICK_PAD_IDENTITY", "mirror")],
    );
    daemon.pump(1.5);
    daemon.seat_by_hold_as(&mut pad, 1);
    assert_eq!(daemon.last("state").expect("state")["identity"], "mirror");

    // The probe records what it sees in /dev/input and stays up a moment.
    daemon.events.clear();
    let probe = format!("ls /dev/input > {}; sleep 3", seen.display());
    let mut exec = exec_under(
        &root,
        EXEC_RESERVE,
        &["--reserve", "2", "--", "sh", "-c", &probe],
    );

    let during = daemon
        .wait_for(
            "state",
            |e| {
                e["identity"] == "xbox360"
                    && e["reserved"]
                        .as_array()
                        .is_some_and(|seats| seats.iter().any(|seat| seat["player"] == 2))
            },
            20.0,
        )
        .expect("the launch never had a second seat");
    assert_eq!(
        during["players"][0]["player"], 1,
        "the seated player lost their seat: {during}"
    );
    let reserved_node = during["reserved"][0]["node"]
        .as_str()
        .expect("the reserved seat's node")
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned();

    let status = exec.wait().expect("exec ran");
    assert!(status.success(), "the game's own exit is exec's: {status}");
    let listed = std::fs::read_to_string(&seen).expect("the probe ran");
    assert!(
        listed.lines().any(|line| line.trim() == reserved_node),
        "the reserved seat {reserved_node} was not there when the game started: {listed}"
    );

    // Handed back: nothing reserved, the identity it found.
    let after = daemon
        .wait_for(
            "state",
            |e| {
                e["identity"] == "mirror"
                    && e["reserved"]
                        .as_array()
                        .is_none_or(|seats| seats.is_empty())
            },
            20.0,
        )
        .expect("the launch kept what it borrowed");
    assert_eq!(after["players"][0]["player"], 1, "{after}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Four pads held one after another, timed from the end of each hold to its `claim`; a
/// measurement, not a promise, so it is ignored and prints.
///
///     tools/cluster-test -p danstick-rs --test daemon_journey -- --ignored --nocapture claims_land
#[test]
#[ignore]
fn claims_land_at_their_holds_length() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-prompt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let hold = 0.5;
    let mut pads = four_pads(PROMPT);
    let mut daemon = Daemon::start(&root, PROMPT);
    daemon.pump(1.5);
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4, "hold": hold}));
    daemon.pump(0.5);

    let mut late: Vec<f64> = Vec::new();
    for (at, pad) in pads.iter_mut().enumerate() {
        let player = at as u64 + 1;
        daemon.events.clear();
        let pressed = Instant::now();
        pad.emit(EventType::KEY.0, FIRST_KEY, 1);
        let mut claimed = None;
        while pressed.elapsed() < Duration::from_secs(5) {
            daemon.pump(0.003);
            if daemon
                .events
                .iter()
                .any(|e| e["event"] == "claim" && e["player"] == player)
            {
                claimed = Some(pressed.elapsed().as_secs_f64());
                break;
            }
        }
        pad.emit(EventType::KEY.0, FIRST_KEY, 0);
        let took = claimed.expect("the hold never claimed");
        late.push((took - hold) * 1000.0);
    }
    let mut sorted = late.clone();
    sorted.sort_by(f64::total_cmp);
    eprintln!(
        "PROMPT hold end -> claim, seats 1-4: {:.0} {:.0} {:.0} {:.0} ms; median {:.0} ms",
        late[0],
        late[1],
        late[2],
        late[3],
        (sorted[1] + sorted[2]) / 2.0
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A reader on one clone's node, opened the way a game opens it: it is the
/// evidence that a seat drives the device that was already there.
struct Watcher {
    device: evdev::Device,
}

impl Watcher {
    fn open(node: &str) -> Watcher {
        let device = evdev::Device::open(node).unwrap_or_else(|error| panic!("{node}: {error}"));
        device.set_nonblocking(true).expect("nonblocking");
        Watcher { device }
    }

    /// Whether `code` goes down on this node within `seconds`.
    fn sees_press(&mut self, daemon: &mut Daemon, code: u16, seconds: f64) -> bool {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds);
        while Instant::now() < deadline {
            if let Ok(events) = self.device.fetch_events() {
                if events
                    .into_iter()
                    .any(|e| e.event_type() == EventType::KEY && e.code() == code && e.value() == 1)
                {
                    return true;
                }
            }
            daemon.pump(0.02);
        }
        false
    }

    /// Whether the node is still the device it was: a destroyed one reads ENODEV.
    fn still_there(&mut self) -> bool {
        match self.device.fetch_events() {
            Ok(_) => true,
            Err(error) => error.kind() == std::io::ErrorKind::WouldBlock,
        }
    }
}

/// Each standing slot's node, by player.
fn standing(state: &Value) -> std::collections::BTreeMap<u64, String> {
    state["reserved"]
        .as_array()
        .map(|seats| {
            seats
                .iter()
                .filter_map(|seat| {
                    Some((seat["player"].as_u64()?, seat["node"].as_str()?.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Under `DANSTICK_SLOTS=fixed`, four 360 clones stand before anybody holds a button.
#[test]
fn fixed_slots_stand_before_anybody_and_outlive_their_players() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-fixed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");

    let mut pads = four_pads(FIXED);
    let mut daemon = Daemon::start_with_env(&root, FIXED, &[], &[("DANSTICK_SLOTS", "fixed")]);
    let before = daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    assert_eq!(before["identity"], "xbox360-numbered", "{before}");
    assert_eq!(before["slot_mode"], "fixed", "{before}");
    assert!(
        before["players"].as_array().is_some_and(Vec::is_empty),
        "{before}"
    );
    let guids: BTreeSet<&str> = before["reserved"]
        .as_array()
        .expect("reserved")
        .iter()
        .filter_map(|seat| seat["guid"].as_str())
        .collect();
    assert_eq!(guids.len(), 4, "every slot is its own pad: {before}");
    let nodes = standing(&before);
    let mut slot_one = Watcher::open(&nodes[&1]);

    daemon.seat_by_hold_as(&mut pads[0], 1);
    let seated = daemon.last("state").expect("state");
    let rest = standing(seated);
    assert!(!rest.contains_key(&1), "slot 1 is taken: {seated}");
    for player in 2..=4 {
        assert_eq!(
            rest.get(&player),
            nodes.get(&player),
            "slot {player} moved: {seated}"
        );
    }
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slot_one.sees_press(&mut daemon, FIRST_KEY, 3.0),
        "the seated pad does not drive slot 1's clone"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "unseat", "player": 1}));
    let left = daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("slot 1 did not stand again");
    assert_eq!(standing(&left), nodes, "a leave moved a slot: {left}");
    assert!(slot_one.still_there(), "slot 1's clone was destroyed");

    daemon.seat_by_hold_as(&mut pads[1], 1);
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slot_one.sees_press(&mut daemon, FIRST_KEY, 3.0),
        "the next pad does not drive the slot its player left"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// `slots` changes a running daemon: fixed makes the slots at once, on a
/// 360 identity; `destroy` makes a left slot again at a new node; on-demand
/// gives back every slot nobody sits in.
#[test]
fn slots_are_chosen_on_a_running_daemon() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-slotswitch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");

    let mut pad = TestPad::new(SLOTSWITCH);
    let mut daemon = Daemon::start_with_env(
        &root,
        SLOTSWITCH,
        &[],
        &[("DANSTICK_PAD_IDENTITY", "mirror")],
    );
    let idle = daemon.wait_for("state", |_| true, 5.0).expect("state");
    assert_eq!(idle["slot_mode"], "on-demand", "{idle}");
    assert!(
        standing(&idle).is_empty(),
        "nothing stands on demand: {idle}"
    );

    // Past sixteen is refused whole: nothing stands after it.
    daemon.send(serde_json::json!({"cmd": "slots", "mode": "fixed", "count": 17}));
    assert!(
        daemon.wait_for("error", |_| true, 3.0).is_some(),
        "seventeen slots were taken"
    );
    daemon.events.clear();

    daemon.send(
        serde_json::json!({"cmd": "slots", "mode": "fixed", "count": 2, "on_leave": "destroy"}),
    );
    let fixed = daemon
        .wait_for(
            "state",
            |e| e["slot_mode"] == "fixed" && standing(e).len() == 2,
            8.0,
        )
        .expect("fixed slots never stood");
    assert_eq!(fixed["identity"], "xbox360-numbered", "{fixed}");
    assert_eq!(fixed["on_leave"], "destroy", "{fixed}");
    let nodes = standing(&fixed);
    let mut slot_one = Watcher::open(&nodes[&1]);

    daemon.send(serde_json::json!({"cmd": "identity", "mode": "mirror"}));
    assert!(
        daemon.wait_for("error", |_| true, 3.0).is_some(),
        "a fixed slot cannot mirror a pad nobody holds yet"
    );

    daemon.seat_by_hold_as(&mut pad, 1);
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "unseat", "player": 1}));
    let left = daemon
        .wait_for("state", |e| standing(e).len() == 2, 8.0)
        .expect("slot 1 was not made again");
    // The kernel may hand the new clone the old node's number; the old device is gone.
    daemon.pump(0.3);
    assert!(
        !slot_one.still_there(),
        "destroy kept slot 1's clone: {left}"
    );
    assert_eq!(
        standing(&left).get(&2),
        nodes.get(&2),
        "a slot nobody left moved: {left}"
    );

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "slots", "mode": "on-demand"}));
    let back = daemon
        .wait_for("state", |e| e["slot_mode"] == "on-demand", 8.0)
        .expect("on-demand never came back");
    assert!(
        standing(&back).is_empty(),
        "on demand keeps no empty slot: {back}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Under `DANSTICK_LAYOUT=label` a Nintendo pad's A -- the right face button --
/// presses the 360's A, and its B the 360's B; `slots` puts it back by
/// position on a running daemon.
#[test]
fn a_pad_kept_by_label_presses_what_its_labels_say() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-labelled-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let (south, east) = (FIRST_KEY, FIRST_KEY + 1);

    let mut pad = TestPad::new(LABELLED);
    let mut daemon = Daemon::start_with_env(
        &root,
        LABELLED,
        &[],
        &[("DANSTICK_SLOTS", "fixed"), ("DANSTICK_LAYOUT", "label")],
    );
    let before = daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("the slots never stood");
    assert_eq!(before["layout"], "label", "{before}");
    let mut slot_one = Watcher::open(&standing(&before)[&1]);
    daemon.seat_by_hold_as(&mut pad, 1);
    pad.emit(EventType::KEY.0, south, 0);
    daemon.pump(0.3);

    pad.emit(EventType::KEY.0, east, 1);
    assert!(
        slot_one.sees_press(&mut daemon, south, 3.0),
        "the button labelled A did not press the 360's A"
    );
    pad.emit(EventType::KEY.0, east, 0);
    pad.emit(EventType::KEY.0, south, 1);
    assert!(
        slot_one.sees_press(&mut daemon, east, 3.0),
        "the button labelled B did not press the 360's B"
    );
    pad.emit(EventType::KEY.0, south, 0);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "slots", "layout": "position"}));
    daemon
        .wait_for("state", |e| e["layout"] == "position", 8.0)
        .expect("the layout never changed");
    daemon.pump(0.3);
    pad.emit(EventType::KEY.0, east, 1);
    assert!(
        slot_one.sees_press(&mut daemon, east, 3.0),
        "by position the right button is the 360's right button"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A controller Steam Input drives, fixed slots Steam wraps, and the Deck.
const STEAMLOOP: PadId = PadId {
    name: "DANSTICK RSTESTSTEAMLOOP Xbox Wireless Controller",
    pid: 0x0fa0,
    only: "RSTESTSTEAMLOOP",
};

/// Steam's virtual gamepad for slot `slot`, named inside `id`'s filter.
fn steam_pad(id: PadId, slot: u32) -> TestPad {
    TestPad::with_id(
        &format!("DANSTICK {} X-Box 360 pad {slot}", id.only),
        MIRROR_VID,
        MIRROR_PID,
    )
}

impl TestPad {
    /// The pad's `eventN`, as `claim` names it.
    fn event(&mut self) -> String {
        self.device
            .enumerate_dev_nodes_blocking()
            .expect("nodes")
            .flatten()
            .find_map(|path| {
                let name = path.file_name()?.to_str()?.to_owned();
                name.starts_with("event").then_some(name)
            })
            .expect("the pad's event node")
    }
}

/// One physical controller as Steam Input leaves it: its raw node, and
/// Steam's pad repeating each press a moment later -- from the hidraw, so a
/// grab on the raw node does not stop it.
struct SteamDriven {
    raw: TestPad,
    steam: TestPad,
}

impl SteamDriven {
    fn press(&mut self, value: i32) {
        self.raw.emit(EventType::KEY.0, FIRST_KEY, value);
        std::thread::sleep(Duration::from_millis(3));
        self.steam.emit(EventType::KEY.0, FIRST_KEY, value);
    }

    fn hold(&mut self, seconds: f64) {
        self.press(1);
        std::thread::sleep(Duration::from_secs_f64(seconds));
        self.press(0);
    }
}

/// Steam wrapping danstick's own clones: a Steam pad per clone, made after
/// it, repeating every button the clone presses.
struct SteamWrap {
    /// Each clone's Steam pad's `eventN`, in the order of the clones.
    events: Vec<String>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    echoed: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SteamWrap {
    fn around(clones: &[String], id: PadId, first_slot: u32) -> SteamWrap {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let mut pairs: Vec<(evdev::Device, TestPad)> = clones
            .iter()
            .zip(first_slot..)
            .map(|(node, slot)| {
                let clone = evdev::Device::open(node).unwrap_or_else(|e| panic!("{node}: {e}"));
                clone.set_nonblocking(true).expect("nonblocking");
                (clone, steam_pad(id, slot))
            })
            .collect();
        let events = pairs.iter_mut().map(|(_, steam)| steam.event()).collect();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let echoed = std::sync::Arc::new(AtomicUsize::new(0));
        let thread = {
            let (stop, echoed) = (stop.clone(), echoed.clone());
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    for (clone, steam) in &mut pairs {
                        let Ok(events) = clone.fetch_events() else {
                            continue;
                        };
                        let keys: Vec<(u16, i32)> = events
                            .filter(|e| e.event_type() == EventType::KEY)
                            .map(|e| (e.code(), e.value()))
                            .collect();
                        for (code, value) in keys {
                            steam.emit(EventType::KEY.0, code, value);
                            if value == 1 {
                                echoed.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            })
        };
        SteamWrap {
            events,
            stop,
            echoed,
            thread: Some(thread),
        }
    }

    fn echoed(&self) -> usize {
        self.echoed.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Drop for SteamWrap {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The Deck in Game Mode with fixed slots: Steam wraps each 360 clone and the
/// Xbox pad, and the Deck's own controls are reachable only through a Steam pad.
#[test]
fn under_steam_input_a_pad_sits_as_itself_and_a_clones_steam_pad_is_nobody() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-steamloop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");

    let mut daemon = Daemon::start_with_env(&root, STEAMLOOP, &[], &[("DANSTICK_SLOTS", "fixed")]);
    let before = daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    let clones: Vec<String> = standing(&before).into_values().collect();

    // Steam opened the Deck's controls first, then the Xbox pad, then the clones.
    let mut deck = steam_pad(STEAMLOOP, 0);
    let mut xbox = SteamDriven {
        raw: TestPad::new(STEAMLOOP),
        steam: steam_pad(STEAMLOOP, 1),
    };
    let wrap = SteamWrap::around(&clones, STEAMLOOP, 2);
    let (deck_node, xbox_node) = (deck.event(), xbox.raw.event());
    let xbox_steam = PathBuf::from("/dev/input").join(xbox.steam.event());
    let first_clones_steam = PathBuf::from("/dev/input").join(&wrap.events[0]);
    // So a node that could not even be opened cannot pass below as held.
    assert!(
        grabbable(&xbox_steam),
        "the Xbox pad's Steam pad starts held"
    );
    assert!(
        grabbable(&first_clones_steam),
        "a clone's Steam pad starts held"
    );

    daemon.pump(1.5);
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));
    let mut claim = None;
    for attempt in 0..4 {
        xbox.hold(0.6);
        claim = daemon.wait_for("claim", |_| true, 3.0);
        if claim.is_some() {
            break;
        }
        eprintln!("hold {attempt} claimed nothing; holding again");
        daemon.pump(0.7);
    }
    let claim = claim.expect("holding A on the Xbox pad never took a seat");
    daemon.pump(1.5);
    let claims: Vec<&Value> = daemon
        .events
        .iter()
        .filter(|e| e["event"] == "claim")
        .collect();
    assert_eq!(claims.len(), 1, "one hold, one seat: {claims:?}");
    assert_eq!(claim["player"], 1);
    assert_eq!(
        claim["node"], xbox_node,
        "seated on Steam's copy, not the pad itself: {claim}"
    );
    assert!(
        !grabbable(&xbox_steam),
        "Steam's copy of the seated pad is left for a game under Steam to read"
    );

    // Readying up at the door: slot 1's clone presses, and so its Steam pad does.
    daemon.events.clear();
    let echoed = wrap.echoed();
    xbox.hold(0.8);
    daemon.pump(1.5);
    assert!(
        wrap.echoed() > echoed,
        "the seat's clone never pressed, so its Steam pad was never tested"
    );
    assert!(
        daemon.last("claim").is_none(),
        "a seated player's hold seated somebody: {:?}",
        daemon.last("claim")
    );
    assert!(
        grabbable(&first_clones_steam),
        "the seat's clone's Steam pad was held: a game under Steam would lose the player"
    );

    // The Deck's controls, reachable only through Steam, still take a seat.
    let mut deck_claim = None;
    for attempt in 0..4 {
        deck.hold(FIRST_KEY, 0.6);
        deck_claim = daemon.wait_for("claim", |_| true, 3.0);
        if deck_claim.is_some() {
            break;
        }
        eprintln!("deck hold {attempt} claimed nothing; holding again");
        daemon.pump(0.7);
    }
    let deck_claim = deck_claim.expect("the Deck never took a seat");
    assert_eq!(deck_claim["player"], 2, "{deck_claim}");
    assert_eq!(deck_claim["node"], deck_node, "{deck_claim}");

    daemon.events.clear();
    let echoed = wrap.echoed();
    deck.hold(FIRST_KEY, 0.8);
    xbox.hold(0.8);
    daemon.pump(1.5);
    assert!(wrap.echoed() > echoed, "the seats' clones never pressed");
    assert!(
        daemon.last("claim").is_none(),
        "two seated players' holds seated somebody: {:?}",
        daemon.last("claim")
    );
    let state = daemon.last("state").cloned().unwrap_or_default();
    daemon.send(serde_json::json!({"cmd": "status"}));
    let state = daemon.last("state").cloned().unwrap_or(state);
    assert_eq!(
        state["players"].as_array().map(Vec::len),
        Some(2),
        "{state}"
    );

    daemon.send(serde_json::json!({"cmd": "unseat", "player": 1}));
    daemon.pump(1.0);
    assert!(
        grabbable(&xbox_steam),
        "Steam's copy stayed held after its seat was left"
    );
    drop(wrap);
    let _ = std::fs::remove_dir_all(&root);
}

/// A pad with a default walk and an N64 walk, for the clone to follow the console in play.
const PLAYED: PadId = PadId {
    name: "DANSTICK RSTESTPLAYED Xbox Wireless Controller",
    pid: 0x0fb0,
    only: "RSTESTPLAYED",
};

/// A stored profile: the first key is A by default and B when playing N64.
fn write_played_profile(dir: &Path) {
    let button = |index: u32| serde_json::json!({"kind": "button", "index": index});
    let profile = serde_json::json!({
        "signature": signature(PLAYED),
        "seeding": "generic",
        "mappings": {
            "": {"layout": "generic", "buttons": {"a": button(0), "b": button(1), "dpup": button(12), "dpdown": button(13), "dpleft": button(14), "dpright": button(15)}},
            "console:n64": {"layout": "n64", "buttons": {"b": button(0), "a": button(1), "dpup": button(12), "dpdown": button(13), "dpleft": button(14), "dpright": button(15)}},
        },
    });
    std::fs::create_dir_all(dir).expect("profiles dir");
    std::fs::write(
        dir.join(profile_filename(PLAYED)),
        serde_json::to_string_pretty(&profile).expect("json"),
    )
    .expect("a profile");
}

/// A clone is built from the walk for what is being played, `scope` changes
/// it in place, and a `bind` under that scope reaches the game at once.
#[test]
fn a_clone_is_driven_by_the_walk_for_the_console_being_played() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    const A: u16 = 0x130;
    const B: u16 = 0x131;
    let root = std::env::temp_dir().join(format!("danstick-played-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    write_played_profile(&root.join("devices"));
    let retroarch = root.join("config").join("retroarch");
    std::fs::create_dir_all(&retroarch).expect("RetroArch has run here");
    let profile = retroarch.join("autoconfig/udev/danstick Player 1.cfg");

    let mut pad = TestPad::new(PLAYED);
    // A pad with a stored walk seats itself on attach; the hold below is the seat here.
    let mut daemon = Daemon::start_with_env(
        &root,
        PLAYED,
        &[],
        &[("DANSTICK_SLOTS", "fixed"), ("DANSTICK_NO_AUTOATTACH", "1")],
    );
    let before = daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    assert_eq!(before["scope"]["console"], "", "{before}");
    let mut slot_one = Watcher::open(&standing(&before)[&1]);
    daemon.seat_by_hold_as(&mut pad, 1);
    pad.emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);

    pad.emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slot_one.sees_press(&mut daemon, A, 3.0),
        "by default the first key is A"
    );
    // A fixed slot is a 360 clone, so RetroArch reads the 360's buttons whatever the scope.
    let as_360 = std::fs::read_to_string(&profile).expect("a RetroArch profile");
    assert!(as_360.contains("input_b_btn = \"0\""), "{as_360}");
    pad.emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "scope", "console": "n64", "game": "n64/dk64"}));
    let playing = daemon
        .wait_for("state", |e| e["scope"]["console"] == "n64", 5.0)
        .expect("the daemon never said what is being played");
    assert_eq!(playing["scope"]["game"], "n64/dk64", "{playing}");
    daemon.pump(0.5);
    pad.emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slot_one.sees_press(&mut daemon, B, 3.0),
        "playing N64 the first key is B, on the node the game already reads"
    );
    let text = std::fs::read_to_string(&profile).expect("a RetroArch profile");
    assert_eq!(
        text, as_360,
        "the clone remaps; RetroArch's profile must not"
    );
    let pinning = std::fs::read_to_string(retroarch.join("danstick.cfg")).expect("pinning");
    assert!(
        pinning.contains("input_player1_reserved_device = \"danstick Player 1\""),
        "{pinning}"
    );
    pad.emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);

    // A rebind under the scope in play changes the game's controls, no relaunch.
    daemon.events.clear();
    daemon.send(serde_json::json!({
        "cmd": "bind", "player": 1, "control": "a", "scope": "console:n64"
    }));
    daemon
        .wait_for("mapping", |e| e["done"] == false, 6.0)
        .expect("bind opened");
    daemon.tap_until_bound(&mut pad, FIRST_KEY + 2, 1);
    let done = daemon
        .wait_for("mapping", |e| e["done"] == true, 6.0)
        .expect("one press binds the control");
    assert_eq!(done["stored"], true, "{done}");
    daemon.pump(0.8);
    assert!(
        slot_one.still_there(),
        "the rebind replaced the clone under the game"
    );
    pad.emit(EventType::KEY.0, FIRST_KEY + 2, 1);
    assert!(
        slot_one.sees_press(&mut daemon, A, 3.0),
        "the key just walked as N64's A does not reach the game as A"
    );
    pad.emit(EventType::KEY.0, FIRST_KEY + 2, 0);
    daemon.pump(0.3);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "scope"}));
    daemon
        .wait_for("state", |e| e["scope"]["console"] == "", 5.0)
        .expect("the scope never went back to the default");
    daemon.pump(0.5);
    pad.emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slot_one.sees_press(&mut daemon, A, 3.0),
        "back on the default the first key is A again"
    );
    pad.emit(EventType::KEY.0, FIRST_KEY, 0);
    let _ = std::fs::remove_dir_all(&root);
}

/// A second connection leasing the scope: the connection is the lease.
fn lease_scope(daemon: &Daemon, console: &str, game: &str) -> UnixStream {
    ask_on_a_connection(
        daemon,
        serde_json::json!({"cmd": "scope", "console": console, "game": game, "lease": true}),
        |state| state["scope"]["console"] == console && state["scope"]["game"] == game,
    )
}

/// A second connection that sends `command` and is kept once a `state`
/// satisfies `until`: what the command tied to it lasts as long as it does.
fn ask_on_a_connection(
    daemon: &Daemon,
    command: Value,
    until: impl Fn(&Value) -> bool,
) -> UnixStream {
    let socket = daemon.runtime.join("danstick").join("danstick.sock");
    let mut sock = UnixStream::connect(&socket).expect("a second connection");
    sock.set_read_timeout(Some(Duration::from_millis(200)))
        .expect("timeout");
    let mut line = serde_json::to_vec(&command).expect("json");
    line.push(b'\n');
    sock.write_all(&line).expect("send");
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 65536];
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match sock.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => buffer.extend_from_slice(&chunk[..count]),
            Err(_) => continue,
        }
        while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buffer.drain(..=end).collect();
            let Ok(value) = serde_json::from_slice::<Value>(&line[..line.len() - 1]) else {
                continue;
            };
            if value["event"] == "state" && until(&value) {
                return sock;
            }
        }
    }
    panic!("{command} was never acknowledged");
}

const NESTLEASE: PadId = PadId {
    name: "DANSTICK RSTESTNESTLEASE",
    pid: 0x0fc0,
    only: "RSTESTNESTLEASE",
};

/// Leases nest: the inner's end hands back to the outer, the outer's to what
/// was there before; a plain `scope` made under a lease is what the lease
/// put back over, not what it puts back.
#[test]
fn scope_leases_nest_and_each_puts_back_what_it_found() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-nestlease-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut daemon = Daemon::start(&root, NESTLEASE);
    let greeting = daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    assert_eq!(greeting["scope"]["console"], "", "{greeting}");

    let outer = lease_scope(&daemon, "n64", "n64/dk64");
    daemon
        .wait_for("state", |e| e["scope"]["console"] == "n64", 5.0)
        .expect("the outer lease never took");
    let inner = lease_scope(&daemon, "snes", "snes/yoshi");
    daemon
        .wait_for("state", |e| e["scope"]["console"] == "snes", 5.0)
        .expect("the inner lease never took");

    drop(inner);
    let after_inner = daemon
        .wait_for("state", |e| e["scope"]["console"] == "n64", 5.0)
        .expect("the inner lease's end did not hand back to the outer");
    assert_eq!(after_inner["scope"]["game"], "n64/dk64", "{after_inner}");

    // A plain change under the lease: the lease knows only what it found.
    daemon.send(serde_json::json!({"cmd": "scope", "console": "gamecube"}));
    daemon
        .wait_for("state", |e| e["scope"]["console"] == "gamecube", 5.0)
        .expect("the plain change never took");
    drop(outer);
    let after_outer = daemon
        .wait_for("state", |e| e["scope"]["console"] == "", 5.0)
        .expect("the outer lease's end did not put the default back");
    assert_eq!(after_outer["scope"]["game"], "", "{after_outer}");
    let _ = std::fs::remove_dir_all(&root);
}

const RECENT: PadId = PadId {
    name: "DANSTICK RSTESTRECENT",
    pid: 0x1093,
    only: "RSTESTRECENT",
};

/// A game a client names in `scope` is what the scope picker offers as recently played.
#[test]
fn a_game_named_in_scope_is_remembered_as_recently_played() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-recent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut daemon = Daemon::start(&root, RECENT);
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    let recent = daemon.runtime.join("danstick").join("lastgame.json");

    daemon.send(serde_json::json!({"cmd": "scope", "console": "n64"}));
    daemon
        .wait_for("state", |e| e["scope"]["console"] == "n64", 5.0)
        .expect("the console scope never took");
    assert!(!recent.exists(), "a console with no game was remembered");

    daemon.send(serde_json::json!({"cmd": "scope", "console": "n64", "game": "n64/dk64"}));
    daemon
        .wait_for("state", |e| e["scope"]["game"] == "n64/dk64", 5.0)
        .expect("the game scope never took");
    let lease = lease_scope(&daemon, "snes", "snes/yoshi");
    daemon
        .wait_for("state", |e| e["scope"]["game"] == "snes/yoshi", 5.0)
        .expect("the lease never took");
    drop(lease);
    daemon
        .wait_for("state", |e| e["scope"]["game"] == "n64/dk64", 5.0)
        .expect("the lease's end did not hand back");

    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&recent).expect("lastgame")).expect("json");
    let keys: Vec<&str> = saved["games"]
        .as_array()
        .expect("games")
        .iter()
        .map(|game| game["key"].as_str().expect("key"))
        .collect();
    assert_eq!(
        keys,
        ["snes/yoshi", "n64/dk64"],
        "a lease's hand-back is not a game played: {saved}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

const EXECKILL: PadId = PadId {
    name: "DANSTICK RSTESTEXECKILL",
    pid: 0x0fc3,
    only: "RSTESTEXECKILL",
};

/// A launch killed outright still gives back the scope it leased: the lease
/// is the socket exec holds, and a dead process holds nothing.
#[test]
fn a_launch_killed_outright_still_gives_back_the_scope_it_leased() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-execkill-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut daemon = Daemon::start(&root, EXECKILL);
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");

    daemon.events.clear();
    let mut exec = exec_under(
        &root,
        EXECKILL,
        &[
            "--console",
            "n64",
            "--game",
            "n64/dk64",
            "--",
            "sleep",
            "30",
        ],
    );
    daemon
        .wait_for(
            "state",
            |e| e["scope"]["console"] == "n64" && e["scope"]["game"] == "n64/dk64",
            20.0,
        )
        .expect("exec never leased the scope");
    exec.kill().expect("kill the launch");
    let _ = exec.wait();
    let after = daemon
        .wait_for("state", |e| e["scope"]["console"] == "", 20.0)
        .expect("a killed launch left its scope behind");
    assert_eq!(after["scope"]["game"], "", "{after}");
    let _ = std::fs::remove_dir_all(&root);
}

const TWINPAD: PadId = PadId {
    name: "DANSTICK RSTESTTWINPAD",
    pid: 0x0fc4,
    only: "RSTESTTWINPAD",
};

/// A pad whose A has one input by default and a second one when playing SNES.
fn write_twinpad_profile(dir: &Path) {
    let button = |index: u32| serde_json::json!({"kind": "button", "index": index});
    let profile = serde_json::json!({
        "signature": signature(TWINPAD),
        "seeding": "generic",
        "mappings": {
            "": {"layout": "generic", "buttons": {"a": button(0), "b": button(1), "dpup": button(12), "dpdown": button(13), "dpleft": button(14), "dpright": button(15)}},
            "console:snes": {
                "layout": "generic",
                "buttons": {"a": [button(0), button(2)], "b": button(1), "dpup": button(12), "dpdown": button(13), "dpleft": button(14), "dpright": button(15)}
            },
        },
    });
    std::fs::create_dir_all(dir).expect("profiles dir");
    std::fs::write(
        dir.join(profile_filename(TWINPAD)),
        serde_json::to_string_pretty(&profile).expect("json"),
    )
    .expect("a profile");
}

/// Under the danstick identity there is no translator: a control's second
/// input reaches the clone through its twins, which `scope` rebuilds in place.
#[test]
fn a_second_input_reaches_the_clone_once_its_scope_is_in_play_under_the_danstick_identity() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-twinpad-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    write_twinpad_profile(&root.join("devices"));
    let mut pad = TestPad::new(TWINPAD);
    let mut daemon = Daemon::start_with_env(
        &root,
        TWINPAD,
        &[],
        &[
            ("DANSTICK_PAD_IDENTITY", "danstick"),
            ("DANSTICK_NO_AUTOATTACH", "1"),
        ],
    );
    daemon.pump(0.5);
    daemon.seat_by_hold_as(&mut pad, 1);
    pad.emit(EventType::KEY.0, FIRST_KEY, 0);
    let added = daemon
        .wait_for(
            "controller",
            |e| e["action"] == "added" && e["player"] == 1,
            5.0,
        )
        .expect("player 1 announced");
    let node = added["changed"]["virtual"]["node"]
        .as_str()
        .expect("the clone's node")
        .to_owned();
    let mut clone = Watcher::open(&node);
    daemon.pump(0.3);

    pad.emit(EventType::KEY.0, FIRST_KEY + 2, 1);
    assert!(
        !clone.sees_press(&mut daemon, FIRST_KEY, 1.0),
        "the second input answered for A before its scope was in play"
    );
    pad.emit(EventType::KEY.0, FIRST_KEY + 2, 0);
    daemon.pump(0.3);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "scope", "console": "snes"}));
    daemon
        .wait_for("state", |e| e["scope"]["console"] == "snes", 5.0)
        .expect("the scope never took");
    daemon.pump(0.5);
    pad.emit(EventType::KEY.0, FIRST_KEY + 2, 1);
    assert!(
        clone.sees_press(&mut daemon, FIRST_KEY, 3.0),
        "A's second input under console:snes never reached the clone"
    );
    pad.emit(EventType::KEY.0, FIRST_KEY + 2, 0);
    daemon.pump(0.3);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "scope"}));
    daemon
        .wait_for("state", |e| e["scope"]["console"] == "", 5.0)
        .expect("the scope never went back");
    daemon.pump(0.5);
    pad.emit(EventType::KEY.0, FIRST_KEY + 2, 1);
    assert!(
        !clone.sees_press(&mut daemon, FIRST_KEY, 1.0),
        "the SNES twins outlived the scope that made them"
    );
    pad.emit(EventType::KEY.0, FIRST_KEY + 2, 0);
    let _ = std::fs::remove_dir_all(&root);
}

const MENU: PadId = PadId {
    name: "DANSTICK RSTESTMENU",
    pid: 0x0fd0,
    only: "RSTESTMENU",
};

/// Two pads seated in slots 1 and 2 under fixed slots, with a watcher on each clone.
fn two_seated(
    root: &Path,
    id: PadId,
    env: &[(&str, &str)],
) -> (Daemon, Vec<TestPad>, Vec<Watcher>) {
    let mut pads = four_pads(id);
    pads.truncate(2);
    let mut settings = vec![("DANSTICK_SLOTS", "fixed")];
    settings.extend_from_slice(env);
    let mut daemon = Daemon::start_with_env(root, id, &[], &settings);
    let before = daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    let nodes = standing(&before);
    let watchers = vec![Watcher::open(&nodes[&1]), Watcher::open(&nodes[&2])];
    daemon.seat_by_hold_as(&mut pads[0], 1);
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.seat_by_hold_as(&mut pads[1], 2);
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.5);
    (daemon, pads, watchers)
}

/// A menu holds one player's pad: the clone rests, the menu hears controls,
/// everyone else plays on, a button held when it closes is not pressed into
/// the game, and the menu dying lets the player go.
#[test]
fn a_focused_pad_is_heard_by_the_menu_and_not_by_the_game() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-menu-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let (mut daemon, mut pads, mut slots) = two_seated(&root, MENU, &[]);
    const A: u16 = 0x130;
    const B: u16 = 0x131;

    daemon.events.clear();
    let menu = ask_on_a_connection(
        &daemon,
        serde_json::json!({"cmd": "focus", "player": 1}),
        |state| state["focus"] == 1,
    );
    daemon
        .wait_for("state", |e| e["focus"] == 1, 5.0)
        .expect("the focus never opened");
    daemon.pump(0.3);

    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    let heard = daemon
        .wait_for("focus", |e| e["control"] == "a" && e["down"] == true, 3.0)
        .expect("the menu never heard A");
    assert_eq!(heard["player"], 1, "{heard}");
    assert!(
        !slots[0].sees_press(&mut daemon, A, 1.0),
        "the game heard the focused player's A"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon
        .wait_for("focus", |e| e["control"] == "a" && e["down"] == false, 3.0)
        .expect("the menu never heard A let go");
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slots[1].sees_press(&mut daemon, A, 3.0),
        "player 2 stopped reaching the game"
    );
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);

    // B held as the menu closes stays out of the game; the next press is in.
    pads[0].emit(EventType::KEY.0, FIRST_KEY + 1, 1);
    daemon.pump(0.3);
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "focus", "player": 1, "open": false}));
    daemon
        .wait_for("state", |e| e["focus"].is_null(), 5.0)
        .expect("the focus never closed");
    assert!(
        !slots[0].sees_press(&mut daemon, B, 1.0),
        "a button held as the menu closed was pressed into the game"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY + 1, 0);
    daemon.pump(0.3);
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slots[0].sees_press(&mut daemon, A, 3.0),
        "player 1 is not live again after the menu closed"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);

    // The menu dies with the focus open: the player is live again.
    drop(menu);
    let again = ask_on_a_connection(
        &daemon,
        serde_json::json!({"cmd": "focus", "player": 1}),
        |state| state["focus"] == 1,
    );
    daemon
        .wait_for("state", |e| e["focus"] == 1, 5.0)
        .expect("the focus never opened again");
    drop(again);
    daemon
        .wait_for("state", |e| e["focus"].is_null(), 5.0)
        .expect("the menu's death left the player held");
    daemon.pump(0.3);
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slots[0].sees_press(&mut daemon, A, 3.0),
        "player 1 was left dead in the game"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    let _ = std::fs::remove_dir_all(&root);
}

const SWAP: PadId = PadId {
    name: "DANSTICK RSTESTSWAP",
    pid: 0x0fe0,
    only: "RSTESTSWAP",
};

/// `move` swaps two seated pads under fixed slots: each clone stays where the
/// game opened it and is driven by the other pad; an empty seat is simply taken.
#[test]
fn a_moved_pad_drives_the_seat_it_was_dropped_on_without_the_game_noticing() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-swap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let (mut daemon, mut pads, mut slots) = two_seated(&root, SWAP, &[]);
    const A: u16 = 0x130;
    let name = |state: &Value, player: u64| -> String {
        state["players"]
            .as_array()
            .and_then(|players| players.iter().find(|p| p["player"] == player))
            .and_then(|p| p["name"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let before = daemon.last("state").expect("state").clone();
    let (first, second) = (name(&before, 1), name(&before, 2));
    assert_ne!(first, second);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "move", "player": 1, "to": 2}));
    let swapped = daemon
        .wait_for(
            "state",
            |e| e["players"].as_array().is_some_and(|p| p.len() == 2),
            8.0,
        )
        .expect("no state after the move");
    assert_eq!(name(&swapped, 1), second, "{swapped}");
    assert_eq!(name(&swapped, 2), first, "{swapped}");
    daemon.pump(0.5);
    assert!(
        slots[0].still_there() && slots[1].still_there(),
        "a clone was remade"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slots[1].sees_press(&mut daemon, A, 3.0),
        "the moved pad does not drive seat 2's clone"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slots[0].sees_press(&mut daemon, A, 3.0),
        "the pad swapped out does not drive seat 1's clone"
    );
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);

    // Into an empty seat: seat 2 is left empty, and seat 3's clone is the pad's.
    let mut slot_three = Watcher::open(&standing(&swapped)[&3]);
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "move", "player": 2, "to": 3}));
    let moved = daemon
        .wait_for("state", |e| !name(e, 3).is_empty(), 8.0)
        .expect("no state after the second move");
    assert_eq!(name(&moved, 3), first, "{moved}");
    assert!(name(&moved, 2).is_empty(), "{moved}");
    assert!(
        standing(&moved).contains_key(&2),
        "seat 2 does not stand empty: {moved}"
    );
    daemon.pump(0.5);
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slot_three.sees_press(&mut daemon, A, 3.0),
        "the pad moved to seat 3 does not drive its clone"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "move", "player": 3, "to": 9}));
    assert!(
        daemon.wait_for("error", |_| true, 3.0).is_some(),
        "seat 9 was taken"
    );
    daemon.send(serde_json::json!({"cmd": "move", "player": 4, "to": 1}));
    assert!(
        daemon.wait_for("error", |_| true, 3.0).is_some(),
        "nobody is player 4"
    );
    let _ = std::fs::remove_dir_all(&root);
}

const FOCUSMORE: PadId = PadId {
    name: "DANSTICK RSTESTFOCUSMORE",
    pid: 0x0ff0,
    only: "RSTESTFOCUSMORE",
};

/// A focus survives a `map` on its player, follows the pad through a `move`,
/// and is refused for a player nobody is.
#[test]
fn a_focus_outlives_a_map_on_its_player_and_follows_the_pad_to_another_seat() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-focusmore-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let (mut daemon, mut pads, mut slots) = two_seated(&root, FOCUSMORE, &[]);
    const A: u16 = 0x130;

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "focus", "player": 3}));
    assert!(
        daemon.wait_for("error", |_| true, 3.0).is_some(),
        "a player nobody is was focused"
    );

    let _menu = ask_on_a_connection(
        &daemon,
        serde_json::json!({"cmd": "focus", "player": 1}),
        |state| state["focus"] == 1,
    );
    daemon
        .wait_for("state", |e| e["focus"] == 1, 5.0)
        .expect("the focus never opened");

    // A map on the focused player hears the pad for its run; the focus has it back after.
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "map", "player": 1, "layout": "snes"}));
    daemon
        .wait_for("mapping", |e| e["done"] == false, 6.0)
        .expect("the wizard never opened on the focused player");
    daemon.tap_until_bound(&mut pads[0], FIRST_KEY + 4, 1);
    daemon.send(serde_json::json!({"cmd": "cancel"}));
    daemon
        .wait_for("mapping", |e| e["done"] == true, 6.0)
        .expect("cancel closes the wizard");
    let after = daemon.last("state").expect("state").clone();
    assert_eq!(
        after["focus"], 1,
        "the map ending closed the focus: {after}"
    );
    daemon.pump(0.5);
    daemon.events.clear();
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    daemon
        .wait_for("focus", |e| e["control"] == "a" && e["down"] == true, 3.0)
        .expect("the focus stopped hearing the pad after the map ended");
    assert!(
        !slots[0].sees_press(&mut daemon, A, 1.0),
        "the game heard the focused player after a map on it ended"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);

    // Moved to seat 2, the pad is still the one held and heard, as player 2.
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "move", "player": 1, "to": 2}));
    daemon
        .wait_for("state", |e| e["focus"] == 2, 8.0)
        .expect("the focus did not follow the pad to seat 2");
    daemon.pump(0.5);
    daemon.events.clear();
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    let heard = daemon
        .wait_for("focus", |e| e["control"] == "a" && e["down"] == true, 3.0)
        .expect("the moved pad is no longer heard");
    assert_eq!(heard["player"], 2, "{heard}");
    assert!(
        !slots[1].sees_press(&mut daemon, A, 1.0),
        "seat 2's clone heard the focused pad that moved into it"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slots[0].sees_press(&mut daemon, A, 3.0),
        "the pad swapped into seat 1 is not live there"
    );
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    let _ = std::fs::remove_dir_all(&root);
}

const KEYSWAP: PadId = PadId {
    name: "DANSTICK RSTESTKEYSWAP",
    pid: 0x1000,
    only: "RSTESTKEYSWAP",
};

/// The keyboard's seat moves like any other, named either way round.
#[test]
fn the_keyboard_seat_swaps_with_a_pad_by_move() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-keyswap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pad = TestPad::new(KEYSWAP);
    let mut daemon = Daemon::start_with_env(&root, KEYSWAP, &[], &[("DANSTICK_SLOTS", "fixed")]);
    daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    daemon.send(serde_json::json!({"cmd": "seat_keyboard"}));
    daemon
        .wait_for("claim", |e| e["name"] == KEYBOARD_SEAT_NAME, 5.0)
        .expect("the keyboard never took a seat");
    daemon.seat_by_hold_as(&mut pad, 2);
    pad.emit(EventType::KEY.0, FIRST_KEY, 0);
    let keyboard_at = |state: &Value| -> Option<u64> {
        state["players"]
            .as_array()?
            .iter()
            .find(|p| p["keyboard"] == true)
            .and_then(|p| p["player"].as_u64())
    };

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "move", "player": 2, "to": 1}));
    let swapped = daemon
        .wait_for("state", |e| keyboard_at(e) == Some(2), 8.0)
        .expect("the pad never took the keyboard's seat");
    assert_eq!(
        swapped["players"].as_array().map(Vec::len),
        Some(2),
        "{swapped}"
    );
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "move", "player": 2, "to": 1}));
    daemon
        .wait_for("state", |e| keyboard_at(e) == Some(1), 8.0)
        .expect("the keyboard, named as the player, did not move back");
    let _ = std::fs::remove_dir_all(&root);
}

const ODSWAP: PadId = PadId {
    name: "DANSTICK RSTESTODSWAP",
    pid: 0x1020,
    only: "RSTESTODSWAP",
};

/// Under on-demand slots a move swaps the seats too; the clones are made
/// again, as any rebuild makes them, so only the roster is promised.
#[test]
fn a_move_under_on_demand_slots_swaps_the_seats() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-odswap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pads = four_pads(ODSWAP);
    pads.truncate(2);
    let mut daemon = Daemon::start(&root, ODSWAP);
    daemon.seat_by_hold_as(&mut pads[0], 1);
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.seat_by_hold_as(&mut pads[1], 2);
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    let name = |state: &Value, player: u64| -> String {
        state["players"]
            .as_array()
            .and_then(|players| players.iter().find(|p| p["player"] == player))
            .and_then(|p| p["name"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let before = daemon.last("state").expect("state").clone();
    let (first, second) = (name(&before, 1), name(&before, 2));
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "move", "player": 1, "to": 2}));
    let swapped = daemon
        .wait_for(
            "state",
            |e| name(e, 1) == second && name(e, 2) == first,
            8.0,
        )
        .expect("the seats never swapped under on-demand slots");
    assert_eq!(swapped["state"], "ready", "{swapped}");
    let _ = std::fs::remove_dir_all(&root);
}

const OWN: PadId = PadId {
    name: "DANSTICK RSTESTOWN",
    pid: 0x1030,
    only: "RSTESTOWN",
};

/// The first pad's generic walk names the first key A; its N64 walk moves A
/// to the third key, which is the game's business only.
fn write_own_profile(dir: &Path) {
    let button = |index: u32| serde_json::json!({"kind": "button", "index": index});
    // Whole walks: a thinner one is passed over as unwalked.
    let walk = |layout: &str, a: u32| {
        serde_json::json!({"layout": layout, "buttons": {
            "a": button(a), "b": button(1),
            "dpup": button(12), "dpdown": button(13), "dpleft": button(14), "dpright": button(15),
        }})
    };
    let profile = serde_json::json!({
        "signature": format!("{PAD_VID:04x}:{:04x}:DANSTICK {} a", OWN.pid, OWN.only),
        "seeding": "generic",
        "mappings": {
            "": walk("generic", 0),
            "console:n64": walk("n64", 2),
            "level:ui": walk("generic", 3),
        },
    });
    std::fs::create_dir_all(dir).expect("profiles dir");
    let filename = profile_filename(PadId {
        name: "DANSTICK RSTESTOWN a",
        pid: OWN.pid,
        only: OWN.only,
    });
    std::fs::write(
        dir.join(filename),
        serde_json::to_string_pretty(&profile).expect("json"),
    )
    .expect("a profile");
}

/// The menu hears the pad's own A, not the walk's, and a watcher hears every
/// seated pad's chord controls while the game still gets every press.
#[test]
fn the_menu_hears_the_pads_own_controls_and_a_watcher_hears_every_pad() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-own-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    write_own_profile(&root.join("devices"));
    let (mut daemon, mut pads, mut slots) =
        two_seated(&root, OWN, &[("DANSTICK_NO_AUTOATTACH", "1")]);
    const A: u16 = 0x130;

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "scope", "console": "n64"}));
    daemon
        .wait_for("state", |e| e["scope"]["console"] == "n64", 5.0)
        .expect("the scope never took");
    daemon.pump(0.5);
    // The game reads the walk: the third key is A there.
    pads[0].emit(EventType::KEY.0, FIRST_KEY + 2, 1);
    assert!(
        slots[0].sees_press(&mut daemon, A, 3.0),
        "the N64 walk is not what the game reads"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY + 2, 0);
    daemon.pump(0.3);

    let _menu = ask_on_a_connection(
        &daemon,
        serde_json::json!({"cmd": "focus", "player": 1}),
        |state| state["focus"] == 1,
    );
    daemon
        .wait_for("state", |e| e["focus"] == 1, 5.0)
        .expect("the focus never opened");
    daemon.pump(0.3);
    daemon.events.clear();
    pads[0].emit(EventType::KEY.0, FIRST_KEY + 2, 1);
    assert!(
        daemon
            .wait_for("focus", |e| e["control"] == "a", 1.0)
            .is_none(),
        "the menu heard the game's A as its own"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY + 2, 0);
    daemon.pump(0.3);
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    daemon
        .wait_for("focus", |e| e["control"] == "a" && e["down"] == true, 3.0)
        .expect("the menu did not hear the pad's own A");
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);
    // The walk has no stick halves, so both sticks are the pad's own, the right included.
    daemon.events.clear();
    pads[0].emit(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_RX.0, 255);
    let right = daemon
        .wait_for("focus", |e| e["stick"] == "right", 3.0)
        .expect("the menu did not hear the pad's own right stick");
    assert!(right["x"].as_f64().unwrap_or(0.0) > 0.9, "{right}");
    pads[0].emit(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_RX.0, 128);
    daemon.pump(0.3);
    daemon.send(serde_json::json!({"cmd": "focus", "player": 1, "open": false}));
    daemon
        .wait_for("state", |e| e["focus"].is_null(), 5.0)
        .expect("the focus never closed");

    // A watcher hears player 2's chord controls while the game gets them.
    let watcher = ask_on_a_connection(&daemon, serde_json::json!({"cmd": "native"}), |state| {
        state["native"] == true
    });
    daemon
        .wait_for("state", |e| e["native"] == true, 5.0)
        .expect("the watch never opened");
    daemon.pump(0.3);
    daemon.events.clear();
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    let heard = daemon
        .wait_for("native", |e| e["control"] == "a" && e["down"] == true, 3.0)
        .expect("the watcher did not hear player 2's A");
    assert_eq!(heard["player"], 2, "{heard}");
    assert!(
        slots[1].sees_press(&mut daemon, A, 3.0),
        "watching took player 2's A from the game"
    );
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon
        .wait_for("native", |e| e["control"] == "a" && e["down"] == false, 3.0)
        .expect("the watcher did not hear A let go");
    daemon.events.clear();
    pads[1].emit(EventType::KEY.0, FIRST_KEY + 3, 1);
    assert!(
        daemon.wait_for("native", |_| true, 1.0).is_none(),
        "a control no chord uses was said"
    );
    pads[1].emit(EventType::KEY.0, FIRST_KEY + 3, 0);
    drop(watcher);
    daemon
        .wait_for("state", |e| e["native"].is_null(), 5.0)
        .expect("the watcher's death did not end the watch");

    // A level named on the watch: player 1 is heard through its walk there,
    // and player 2, with no walk at that level, as its own.
    let levelled = ask_on_a_connection(
        &daemon,
        serde_json::json!({"cmd": "native", "scope": "level:ui"}),
        |state| state["native"] == true,
    );
    daemon
        .wait_for("state", |e| e["native"] == true, 5.0)
        .expect("the levelled watch never opened");
    daemon.pump(0.3);
    daemon.events.clear();
    pads[0].emit(EventType::KEY.0, FIRST_KEY + 3, 1);
    let heard = daemon
        .wait_for("native", |e| e["control"] == "a" && e["down"] == true, 3.0)
        .expect("the level's A was not heard");
    assert_eq!(heard["player"], 1, "{heard}");
    pads[0].emit(EventType::KEY.0, FIRST_KEY + 3, 0);
    daemon.pump(0.3);
    daemon.events.clear();
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    let own = daemon
        .wait_for("native", |e| e["control"] == "a" && e["down"] == true, 3.0)
        .expect("a pad with no walk at the level was not heard as its own");
    assert_eq!(own["player"], 2, "{own}");
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    drop(levelled);
    let _ = std::fs::remove_dir_all(&root);
}

const NATIVEMORE: PadId = PadId {
    name: "DANSTICK RSTESTNATIVEMORE",
    pid: 0x1050,
    only: "RSTESTNATIVEMORE",
};

/// A watch moves to a second opener, hears a pad seated after it opened and a
/// focused pad alongside the menu, and a seat that changes pads with A held
/// is heard afresh from the new pad.
#[test]
fn a_watch_moves_to_its_newest_opener_and_hears_every_pad_that_comes() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-nativemore-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pads = four_pads(NATIVEMORE);
    pads.truncate(2);
    let mut daemon = Daemon::start_with_env(&root, NATIVEMORE, &[], &[("DANSTICK_SLOTS", "fixed")]);
    daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    daemon.seat_by_hold_as(&mut pads[0], 1);
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);

    let first = ask_on_a_connection(&daemon, serde_json::json!({"cmd": "native"}), |state| {
        state["native"] == true
    });
    daemon
        .wait_for("state", |e| e["native"] == true, 5.0)
        .expect("the watch never opened");
    let second = ask_on_a_connection(&daemon, serde_json::json!({"cmd": "native"}), |state| {
        state["native"] == true
    });
    drop(first);
    daemon.pump(0.5);
    daemon.events.clear();
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    daemon
        .wait_for("native", |e| e["control"] == "a" && e["down"] == true, 3.0)
        .expect("the first opener's death ended a watch it no longer held");
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);

    // Seated after the watch opened, player 2 is heard without anybody re-arming it.
    daemon.seat_by_hold_as(&mut pads[1], 2);
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.5);
    daemon.events.clear();
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    let heard = daemon
        .wait_for("native", |e| e["control"] == "a" && e["down"] == true, 3.0)
        .expect("a pad seated after the watch opened was never heard");
    assert_eq!(heard["player"], 2, "{heard}");
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);

    // The menu and the watcher both hear the focused pad.
    let menu = ask_on_a_connection(
        &daemon,
        serde_json::json!({"cmd": "focus", "player": 1}),
        |state| state["focus"] == 1,
    );
    daemon
        .wait_for("state", |e| e["focus"] == 1, 5.0)
        .expect("the focus never opened");
    daemon.pump(0.3);
    daemon.events.clear();
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    daemon
        .wait_for("focus", |e| e["control"] == "a" && e["down"] == true, 3.0)
        .expect("the menu did not hear A");
    daemon
        .wait_for("native", |e| e["control"] == "a" && e["down"] == true, 3.0)
        .expect("the watcher did not hear the focused pad's A");
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    drop(menu);
    daemon
        .wait_for("state", |e| e["focus"].is_null(), 5.0)
        .expect("the focus never closed");

    // A held as the seats swap: seat 1's new pad pressing A is a fresh press.
    daemon.events.clear();
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    daemon
        .wait_for("native", |e| e["player"] == 1 && e["down"] == true, 3.0)
        .expect("player 1's A was not heard before the move");
    daemon.send(serde_json::json!({"cmd": "move", "player": 1, "to": 2}));
    daemon
        .wait_for(
            "state",
            |e| e["players"].as_array().is_some_and(|p| p.len() == 2),
            8.0,
        )
        .expect("no state after the move");
    daemon.pump(0.5);
    daemon.events.clear();
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        daemon
            .wait_for(
                "native",
                |e| e["player"] == 1 && e["control"] == "a" && e["down"] == true,
                3.0
            )
            .is_some(),
        "the new pad in seat 1 pressing A was swallowed by what the old one held"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    drop(second);
    daemon
        .wait_for("state", |e| e["native"].is_null(), 5.0)
        .expect("the newest opener's death did not end the watch");
    let _ = std::fs::remove_dir_all(&root);
}

const PORT: PadId = PadId {
    name: "DANSTICK RSTESTPORT",
    pid: 0x1090,
    only: "RSTESTPORT",
};

/// A seat switched off does nothing in the game while its player can still
/// reach the menu; on again from its next change; and the connection that
/// switched it off going switches it on.
#[test]
fn a_seat_switched_off_does_nothing_in_the_game_until_it_is_switched_on() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-port-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let (mut daemon, mut pads, mut slots) = two_seated(&root, PORT, &[]);
    const A: u16 = 0x130;
    const B: u16 = 0x131;
    let _watcher = ask_on_a_connection(&daemon, serde_json::json!({"cmd": "native"}), |state| {
        state["native"] == true
    });
    daemon
        .wait_for("state", |e| e["native"] == true, 5.0)
        .expect("the watch never opened");

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "port", "player": 2, "open": false}));
    let off = daemon
        .wait_for("state", |e| e["ports_off"] == serde_json::json!([2]), 5.0)
        .expect("seat 2 never went off");
    assert!(off["focus"].is_null(), "{off}");
    daemon.pump(0.3);
    daemon.events.clear();
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    let heard = daemon
        .wait_for(
            "native",
            |e| e["player"] == 2 && e["control"] == "a" && e["down"] == true,
            3.0,
        )
        .expect("a seat off is no longer heard by the watcher");
    assert_eq!(heard["player"], 2, "{heard}");
    assert!(
        !slots[1].sees_press(&mut daemon, A, 1.0),
        "the game heard a seat that is off"
    );
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slots[0].sees_press(&mut daemon, A, 3.0),
        "player 1 stopped reaching the game"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);

    // A focus on the seat hears it, and closing leaves the seat off.
    let menu = ask_on_a_connection(
        &daemon,
        serde_json::json!({"cmd": "focus", "player": 2}),
        |state| state["focus"] == 2,
    );
    daemon
        .wait_for("state", |e| e["focus"] == 2, 5.0)
        .expect("the focus never opened on the seat that is off");
    daemon.pump(0.3);
    daemon.events.clear();
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    daemon
        .wait_for("focus", |e| e["control"] == "a" && e["down"] == true, 3.0)
        .expect("the menu did not hear the seat that is off");
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    drop(menu);
    let closed = daemon
        .wait_for("state", |e| e["focus"].is_null(), 5.0)
        .expect("the focus never closed");
    assert_eq!(closed["ports_off"], serde_json::json!([2]), "{closed}");

    // On with B held: B is not pressed into the game; the next press is.
    pads[1].emit(EventType::KEY.0, FIRST_KEY + 1, 1);
    daemon.pump(0.3);
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "port", "player": 2}));
    daemon
        .wait_for("state", |e| e["ports_off"].is_null(), 5.0)
        .expect("seat 2 never came on");
    assert!(
        !slots[1].sees_press(&mut daemon, B, 1.0),
        "a button held as the seat came on was pressed into the game"
    );
    pads[1].emit(EventType::KEY.0, FIRST_KEY + 1, 0);
    daemon.pump(0.3);
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slots[1].sees_press(&mut daemon, A, 3.0),
        "seat 2 is not live again"
    );
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.3);

    // Off from a connection that then dies: on again.
    let overlay = ask_on_a_connection(
        &daemon,
        serde_json::json!({"cmd": "port", "player": 2, "open": false}),
        |state| state["ports_off"] == serde_json::json!([2]),
    );
    daemon
        .wait_for("state", |e| e["ports_off"] == serde_json::json!([2]), 5.0)
        .expect("seat 2 never went off again");
    drop(overlay);
    daemon
        .wait_for("state", |e| e["ports_off"].is_null(), 5.0)
        .expect("the overlay's death left seat 2 off");
    daemon.pump(0.3);
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slots[1].sees_press(&mut daemon, A, 3.0),
        "seat 2 was left dead in the game"
    );
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "port", "player": 9, "open": false}));
    assert!(
        daemon.wait_for("error", |_| true, 3.0).is_some(),
        "seat 9 went off"
    );
    daemon.send(serde_json::json!({"cmd": "port", "player": 3, "open": false}));
    assert!(
        daemon.wait_for("error", |_| true, 3.0).is_some(),
        "an empty seat went off"
    );
    let _ = std::fs::remove_dir_all(&root);
}

const HOLD: PadId = PadId {
    name: "DANSTICK RSTESTHOLD",
    pid: 0x1095,
    only: "RSTESTHOLD",
};

/// A hold rests every seat's clone, one taken under it too, while `native`
/// still hears the pads; let go, each resumes from its next change; and the
/// connection that held going lets them all go.
#[test]
fn a_hold_keeps_every_seat_from_the_game_until_it_is_let_go() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-hold-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    const A: u16 = 0x130;
    const B: u16 = 0x131;
    let mut pads = four_pads(HOLD);
    pads.truncate(3);
    let mut daemon = Daemon::start_with_env(&root, HOLD, &[], &[("DANSTICK_SLOTS", "fixed")]);
    let before = daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    let nodes = standing(&before);
    let mut slots: Vec<Watcher> = (1..=3).map(|seat| Watcher::open(&nodes[&seat])).collect();
    for (index, pad) in pads.iter_mut().take(2).enumerate() {
        daemon.seat_by_hold_as(pad, index as u64 + 1);
        pad.emit(EventType::KEY.0, FIRST_KEY, 0);
    }
    daemon.pump(0.5);
    let _watcher = ask_on_a_connection(&daemon, serde_json::json!({"cmd": "native"}), |state| {
        state["native"] == true
    });
    daemon
        .wait_for("state", |e| e["native"] == true, 5.0)
        .expect("the watch never opened");

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "hold"}));
    let held = daemon
        .wait_for("state", |e| e["held"] == true, 5.0)
        .expect("the hold never took");
    assert!(
        held["hold"].is_number(),
        "seating's hold length went: {held}"
    );
    daemon.seat_by_hold_as(&mut pads[2], 3);
    pads[2].emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.5);
    for seat in 0..3 {
        daemon.events.clear();
        pads[seat].emit(EventType::KEY.0, FIRST_KEY, 1);
        daemon
            .wait_for(
                "native",
                |e| e["player"] == seat + 1 && e["control"] == "a" && e["down"] == true,
                3.0,
            )
            .expect("a held seat is no longer heard by the watcher");
        assert!(
            !slots[seat].sees_press(&mut daemon, A, 1.0),
            "the game heard seat {} under the hold",
            seat + 1
        );
        pads[seat].emit(EventType::KEY.0, FIRST_KEY, 0);
    }
    daemon.pump(0.3);

    // Let go with B held: B is not pressed into the game; the next press is.
    pads[0].emit(EventType::KEY.0, FIRST_KEY + 1, 1);
    daemon.pump(0.3);
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "hold", "open": false}));
    daemon
        .wait_for("state", |e| e["held"].is_null(), 5.0)
        .expect("the hold was never let go");
    assert!(
        !slots[0].sees_press(&mut daemon, B, 1.0),
        "a button held as the hold let go was pressed into the game"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY + 1, 0);
    daemon.pump(0.3);
    for seat in 0..3 {
        pads[seat].emit(EventType::KEY.0, FIRST_KEY, 1);
        assert!(
            slots[seat].sees_press(&mut daemon, A, 3.0),
            "seat {} is not live again",
            seat + 1
        );
        pads[seat].emit(EventType::KEY.0, FIRST_KEY, 0);
        daemon.pump(0.3);
    }

    // Held from a connection that then dies: every seat is let go.
    let overlay = ask_on_a_connection(&daemon, serde_json::json!({"cmd": "hold"}), |state| {
        state["held"] == true
    });
    daemon
        .wait_for("state", |e| e["held"] == true, 5.0)
        .expect("the overlay's hold never took");
    drop(overlay);
    daemon
        .wait_for("state", |e| e["held"].is_null(), 5.0)
        .expect("the overlay's death left every seat held");
    daemon.pump(0.3);
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slots[1].sees_press(&mut daemon, A, 3.0),
        "seat 2 was left dead in the game"
    );
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);
    let _ = std::fs::remove_dir_all(&root);
}

const PORTTWO: PadId = PadId {
    name: "DANSTICK RSTESTPORTTWO",
    pid: 0x1092,
    only: "RSTESTPORTTWO",
};

/// Two connections switch different seats off; one dying turns only its own
/// seat on, and a seat's pad unplugged and plugged back stays off.
#[test]
fn seats_switched_off_by_two_connections_are_each_their_own_and_survive_a_replug() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-porttwo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let (mut daemon, mut pads, mut slots) = two_seated(&root, PORTTWO, &[]);
    const A: u16 = 0x130;

    let overlay_a = ask_on_a_connection(
        &daemon,
        serde_json::json!({"cmd": "port", "player": 1, "open": false}),
        |state| state["ports_off"] == serde_json::json!([1]),
    );
    let overlay_b = ask_on_a_connection(
        &daemon,
        serde_json::json!({"cmd": "port", "player": 2, "open": false}),
        |state| state["ports_off"] == serde_json::json!([1, 2]),
    );
    daemon
        .wait_for(
            "state",
            |e| e["ports_off"] == serde_json::json!([1, 2]),
            5.0,
        )
        .expect("both seats never went off");
    drop(overlay_a);
    daemon
        .wait_for("state", |e| e["ports_off"] == serde_json::json!([2]), 5.0)
        .expect("seat 1 never came on when its connection died");
    daemon.pump(0.3);
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        slots[0].sees_press(&mut daemon, A, 3.0),
        "player 1 is not live after its overlay died"
    );
    pads[0].emit(EventType::KEY.0, FIRST_KEY, 0);
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        !slots[1].sees_press(&mut daemon, A, 1.0),
        "player 2 came on although its connection lives"
    );
    pads[1].emit(EventType::KEY.0, FIRST_KEY, 0);

    // Unplugged and plugged back at a new node, seat 2 is still off.
    let gone = pads.remove(1);
    drop(gone);
    daemon.pump(2.5);
    let mut replugged = TestPad::with_id(
        &format!("DANSTICK {} b", PORTTWO.only),
        0x1209,
        PORTTWO.pid + 1,
    );
    daemon.pump(3.5);
    let after = daemon.last("state").cloned().expect("a state");
    assert_eq!(after["ports_off"], serde_json::json!([2]), "{after}");
    let seated = after["players"]
        .as_array()
        .is_some_and(|players| players.iter().any(|p| p["player"] == 2));
    assert!(
        seated,
        "the replugged pad did not take seat 2 back: {after}"
    );
    replugged.emit(EventType::KEY.0, FIRST_KEY, 1);
    assert!(
        !slots[1].sees_press(&mut daemon, A, 2.0),
        "the replugged pad reached the game though its seat is off"
    );
    replugged.emit(EventType::KEY.0, FIRST_KEY, 0);
    drop(overlay_b);
    daemon
        .wait_for("state", |e| e["ports_off"].is_null(), 5.0)
        .expect("seat 2 never came on when its connection died");
    let _ = std::fs::remove_dir_all(&root);
}

const THIN: PadId = PadId {
    name: "DANSTICK RSTESTTHIN",
    pid: 0x10f3,
    only: "RSTESTTHIN",
};

/// The Deck's file from 2026-12-20: a walk ended three presses in, A on the third key.
fn write_thin_profile(dir: &Path) {
    let button = |index: u32| serde_json::json!({"kind": "button", "index": index});
    let walk = serde_json::json!({"layout": "generic", "buttons": {
        "a": button(2), "b": button(0), "x": button(1),
    }});
    let profile = serde_json::json!({
        "signature": signature(THIN),
        "mappings": {"": walk.clone(), "console:generic": walk},
    });
    std::fs::create_dir_all(dir).expect("profiles dir");
    std::fs::write(
        dir.join(profile_filename(THIN)),
        serde_json::to_string_pretty(&profile).expect("json"),
    )
    .expect("a profile");
}

/// UI controls never move: with a three-control walk stored, the picker's clone
/// still has every button and the d-pad, and the overlay hears the chords and
/// the menu's buttons as the pad's own.
#[test]
fn a_thin_walk_leaves_the_picker_and_the_overlay_fully_driven() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _guard = LiveGuard::new(THIN);
    let root = std::env::temp_dir().join(format!("danstick-thin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    write_thin_profile(&root.join("devices"));
    let mut pad = TestPad::new(THIN);
    // Fixed slots: this daemon's own clone node is in its state, whatever else runs beside it.
    let mut daemon = Daemon::start_with_env(
        &root,
        THIN,
        &[],
        &[("DANSTICK_NO_AUTOATTACH", "1"), ("DANSTICK_SLOTS", "fixed")],
    );
    let before = daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    daemon.seat_by_hold_as(&mut pad, 1);
    let state = daemon.last("state").expect("state").clone();
    assert_eq!(state["players"][0]["configured"], false, "{state}");
    assert_eq!(
        state["players"][0]["thin"],
        serde_json::json!(["", "console:generic"]),
        "{state}"
    );
    let mut clone = evdev::Device::open(&standing(&before)[&1]).expect("player 1's clone");
    clone.set_nonblocking(true).expect("nonblocking");
    pad.emit(EventType::KEY.0, FIRST_KEY, 0);
    daemon.pump(0.5);
    while clone.fetch_events().is_ok_and(|mut e| e.next().is_some()) {}

    // The picker: every button the pad has is the clone's, by its own code.
    for code in [0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13a, 0x13b] {
        pad.emit(EventType::KEY.0, code, 1);
        assert!(
            clone_reports(&mut clone, code, 1, 1.0),
            "{code:#x} is dead in the picker"
        );
        pad.emit(EventType::KEY.0, code, 0);
        assert!(
            clone_reports(&mut clone, code, 0, 1.0),
            "{code:#x} stayed down"
        );
    }
    pad.emit(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_HAT0Y.0, -1);
    assert!(
        clone_reports_axis(&mut clone, AbsoluteAxisCode::ABS_HAT0Y.0, -1, 1.0),
        "the d-pad is dead in the picker"
    );
    pad.emit(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_HAT0Y.0, 0);
    daemon.pump(0.3);

    // The overlay's chords: L, R, Select and Start, heard as the pad's own.
    let _watch = ask_on_a_connection(&daemon, serde_json::json!({"cmd": "native"}), |state| {
        state["native"] == true
    });
    daemon
        .wait_for("state", |e| e["native"] == true, 5.0)
        .expect("the watch never opened");
    daemon.pump(0.3);
    for (code, name) in [
        (0x136, "leftshoulder"),
        (0x137, "rightshoulder"),
        (0x13a, "back"),
        (0x13b, "start"),
        (0x130, "a"),
    ] {
        daemon.events.clear();
        pad.emit(EventType::KEY.0, code, 1);
        daemon
            .wait_for("native", |e| e["control"] == name && e["down"] == true, 3.0)
            .unwrap_or_else(|| panic!("the chord watch did not hear {name}"));
        pad.emit(EventType::KEY.0, code, 0);
        daemon.pump(0.2);
    }

    // The menu: A is the pad's A, B its B, not the walk's.
    let _menu = ask_on_a_connection(
        &daemon,
        serde_json::json!({"cmd": "focus", "player": 1}),
        |state| state["focus"] == 1,
    );
    daemon
        .wait_for("state", |e| e["focus"] == 1, 5.0)
        .expect("the focus never opened");
    daemon.pump(0.3);
    for (code, name) in [(0x130, "a"), (0x131, "b"), (0x136, "leftshoulder")] {
        daemon.events.clear();
        pad.emit(EventType::KEY.0, code, 1);
        daemon
            .wait_for("focus", |e| e["control"] == name && e["down"] == true, 3.0)
            .unwrap_or_else(|| panic!("the menu did not hear the pad's own {name}"));
        pad.emit(EventType::KEY.0, code, 0);
        daemon.pump(0.2);
    }
    let _ = std::fs::remove_dir_all(&root);
}

fn clone_reports_axis(clone: &mut evdev::Device, code: u16, value: i32, seconds: f64) -> bool {
    let deadline = Instant::now() + Duration::from_secs_f64(seconds);
    while Instant::now() < deadline {
        if let Ok(events) = clone.fetch_events() {
            if events
                .filter(|e| e.event_type() == EventType::ABSOLUTE)
                .any(|e| e.code() == code && e.value() == value)
            {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// Three for the evening the third pad dropped out and came back on another node.
const RETURN: PadId = PadId {
    name: "DANSTICK RSTESTRETURN",
    pid: 0x0050,
    only: "RSTESTRETURN",
};
/// Whatever the kernel makes next takes the dropped pad's node number.
const STRANGER: PadId = PadId {
    name: "DANSTICK RSTESTRETURN stranger",
    pid: 0x0060,
    only: "RSTESTRETURN",
};

/// The players whose clone reports a press from `pad`, with the clones drained first.
fn heard_by(clones: &mut [(u64, evdev::Device)], pad: &mut TestPad) -> Vec<u64> {
    for (_, device) in clones.iter_mut() {
        while device
            .fetch_events()
            .map(|events| events.count())
            .unwrap_or(0)
            > 0
        {}
    }
    pad.tap(FIRST_KEY);
    std::thread::sleep(Duration::from_millis(600));
    let mut heard = Vec::new();
    for (player, device) in clones.iter_mut() {
        if let Ok(events) = device.fetch_events() {
            if events
                .filter(|event| event.event_type() == EventType::KEY)
                .any(|event| event.value() == 1)
            {
                heard.push(*player);
            }
        }
    }
    heard
}

/// A pad drops out, its node number goes to the next device made, and it comes
/// back on another: its seat follows the controller, not the node.
#[test]
fn a_pad_that_drops_and_returns_drives_only_its_own_seat() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let names = ["a", "b", "c"];
    let _guards: Vec<LiveGuard> = names
        .iter()
        .enumerate()
        .map(|(at, letter)| {
            LiveGuard::for_signature(format!(
                "{PAD_VID:04x}:{:04x}:DANSTICK {} {letter}",
                RETURN.pid + at as u16,
                RETURN.only
            ))
        })
        .chain(std::iter::once(LiveGuard::new(STRANGER)))
        .collect();
    let root = std::env::temp_dir().join(format!("danstick-return-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pads = four_pads(RETURN);
    pads.truncate(3);
    // The 360 identity, so the seats can be published ahead and their nodes known.
    let mut daemon =
        Daemon::start_with_env(&root, RETURN, &[], &[("DANSTICK_PAD_IDENTITY", "xbox360")]);
    daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
    daemon.pump(2.0);
    daemon.send(serde_json::json!({"cmd": "reserve", "players": 3}));
    let state = daemon
        .wait_for(
            "state",
            |event| {
                event["reserved"]
                    .as_array()
                    .is_some_and(|seats| seats.len() == 3)
            },
            6.0,
        )
        .expect("three seats were never reserved");
    let mut clones: Vec<(u64, evdev::Device)> = state["reserved"]
        .as_array()
        .expect("reserved")
        .iter()
        .map(|seat| {
            let device = evdev::Device::open(seat["node"].as_str().expect("a node")).expect("open");
            device.set_nonblocking(true).expect("nonblocking");
            (seat["player"].as_u64().expect("a player"), device)
        })
        .collect();

    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 3}));
    for (at, pad) in pads.iter_mut().enumerate() {
        let name = format!("DANSTICK {} {}", RETURN.only, names[at]);
        daemon.events.clear();
        let claim = daemon.hold_until_claimed(pad, |event| event["name"] == name);
        assert_eq!(claim["player"], at as u64 + 1, "{claim}");
        daemon
            .wait_for("state", |event| event["state"] == "ready", 10.0)
            .expect("ready after a seat was taken");
        daemon.pump(0.5);
    }
    for (at, pad) in pads.iter_mut().enumerate() {
        let player = at as u64 + 1;
        assert_eq!(heard_by(&mut clones, pad), vec![player], "before the drop");
    }

    // Out of range: the node is freed, and the next device made takes its number.
    let third = pads.pop().expect("the third pad");
    drop(third);
    std::thread::sleep(Duration::from_millis(300));
    let mut stranger = TestPad::new(STRANGER);
    // Past the stale check (2 s), which reopens every seat whose pad has gone.
    daemon.pump(3.5);
    for (at, pad) in pads.iter_mut().enumerate() {
        let player = at as u64 + 1;
        assert_eq!(
            heard_by(&mut clones, pad),
            vec![player],
            "while the third pad is away"
        );
    }
    assert_eq!(
        heard_by(&mut clones, &mut stranger),
        Vec::<u64>::new(),
        "a device on the dropped pad's node number was taken for the pad"
    );

    // Back, on whatever node is free now.
    let mut third = TestPad::with_id(
        &format!("DANSTICK {} c", RETURN.only),
        PAD_VID,
        RETURN.pid + 2,
    );
    let node = third.event();
    let back = daemon.wait_for(
        "state",
        |event| {
            event["players"].as_array().is_some_and(|players| {
                players.iter().any(|seat| {
                    seat["player"] == 3 && seat["published"] == true && seat["node"] == node
                })
            })
        },
        10.0,
    );
    assert!(
        back.is_some(),
        "the roster never put the returning pad ({node}) back in seat 3: {:?}",
        daemon.last("state")
    );
    daemon.pump(1.0);
    for (at, pad) in pads.iter_mut().enumerate() {
        let player = at as u64 + 1;
        assert_eq!(heard_by(&mut clones, pad), vec![player], "after the return");
    }
    assert_eq!(
        heard_by(&mut clones, &mut third),
        vec![3],
        "the returning pad does not drive its own seat, and only its own"
    );
    assert_eq!(heard_by(&mut clones, &mut stranger), Vec::<u64>::new());

    drop(daemon);
    drop(pads);
    drop(third);
    drop(stranger);
    let _ = std::fs::remove_dir_all(&root);
}

/// Two pads and a desk's worth of other devices, for a join that must not touch them.
const STRANGER_FIRST: PadId = PadId {
    name: "DANSTICK RSTESTSTRANGER one",
    pid: 0x0f30,
    only: "RSTESTSTRANGER",
};
const STRANGER_SECOND: PadId = PadId {
    name: "DANSTICK RSTESTSTRANGER two",
    pid: 0x0f31,
    only: "RSTESTSTRANGER",
};

/// A device that is neither a pad nor any pad's own: a USB mouse, or a keyboard with no space bar.
fn stranger(name: &str, mouse: bool) -> (VirtualDevice, PathBuf) {
    let mut keys = AttributeSet::<KeyCode>::new();
    let builder = VirtualDevice::builder()
        .expect("uinput")
        .name(name)
        .input_id(InputId::new(
            BusType::BUS_USB,
            0x046d,
            if mouse { 0xc077 } else { 0xc31c },
            1,
        ));
    let builder = if mouse {
        keys.insert(KeyCode::BTN_LEFT);
        keys.insert(KeyCode::BTN_RIGHT);
        let mut axes = AttributeSet::<evdev::RelativeAxisCode>::new();
        axes.insert(evdev::RelativeAxisCode::REL_X);
        axes.insert(evdev::RelativeAxisCode::REL_Y);
        builder
            .with_keys(&keys)
            .expect("buttons")
            .with_relative_axes(&axes)
            .expect("axes")
    } else {
        for code in KeyCode::KEY_Q.0..=KeyCode::KEY_M.0 {
            keys.insert(KeyCode::new(code));
        }
        keys.insert(KeyCode::KEY_ENTER);
        builder.with_keys(&keys).expect("keys")
    };
    let mut device = builder.build().expect("a stranger");
    let node = device
        .enumerate_dev_nodes_blocking()
        .expect("its nodes")
        .filter_map(Result::ok)
        .find(|path| path.to_string_lossy().contains("/event"))
        .expect("an event node");
    std::thread::sleep(Duration::from_millis(500));
    (device, node)
}

/// Watches device nodes for anybody opening them.
struct OpenWatch {
    fd: rustix::fd::OwnedFd,
    names: std::collections::BTreeMap<i32, PathBuf>,
}

impl OpenWatch {
    fn new() -> OpenWatch {
        let fd =
            rustix::fs::inotify::init(rustix::fs::inotify::CreateFlags::NONBLOCK).expect("inotify");
        OpenWatch {
            fd,
            names: Default::default(),
        }
    }

    fn watch(&mut self, path: &Path) {
        let wd =
            rustix::fs::inotify::add_watch(&self.fd, path, rustix::fs::inotify::WatchFlags::OPEN)
                .expect("watch");
        self.names.insert(wd, path.to_path_buf());
    }

    /// Every node opened since the last look.
    fn opened(&self) -> Vec<PathBuf> {
        let mut buffer = [std::mem::MaybeUninit::<u8>::uninit(); 4096];
        let mut reader = rustix::fs::inotify::Reader::new(&self.fd, &mut buffer);
        let mut out = Vec::new();
        while let Ok(event) = reader.next() {
            if let Some(path) = self.names.get(&event.wd()) {
                out.push(path.clone());
            }
        }
        out
    }
}

/// A join opens no other device on the machine (opening wakes a USB one) and holds
/// no press of player one's.
#[test]
#[ignore = "flaky on CI: dscrawford/danstick#53"]
fn a_join_opens_no_other_device_and_keeps_player_one_prompt() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    const PROMPT_MS: f64 = 50.0;
    let _first = LiveGuard::new(STRANGER_FIRST);
    let _second = LiveGuard::new(STRANGER_SECOND);
    let root = std::env::temp_dir().join(format!("danstick-stranger-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    // Something on a runner opens every node now and then; only arrivals mid-join are watched.
    let mut watch = OpenWatch::new();
    let mut strangers: Vec<VirtualDevice> = [
        ("DANSTICK RSTESTSTRANGER desk mouse", true),
        ("DANSTICK RSTESTSTRANGER desk keys", false),
    ]
    .into_iter()
    .map(|(name, mouse)| stranger(name, mouse).0)
    .collect();

    let mut one = TestPad::new(STRANGER_FIRST);
    let mut two = TestPad::new(STRANGER_SECOND);
    let mut daemon =
        Daemon::start_with_env(&root, STRANGER_FIRST, &[], &[("DANSTICK_SLOTS", "fixed")]);
    let before = daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    daemon.seat_by_hold_as(&mut one, 1);
    one.emit(EventType::KEY.0, FIRST_KEY, 0);
    let mut clone = evdev::Device::open(&standing(&before)[&1]).expect("player 1's clone");
    clone.set_nonblocking(true).expect("nonblocking");
    daemon.pump(0.5);
    while clone.fetch_events().is_ok_and(|mut e| e.next().is_some()) {}

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4, "hold": 1.0}));
    daemon.pump(0.3);
    two.emit(EventType::KEY.0, FIRST_KEY, 1);
    let start = Instant::now();
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs_f64())
        .unwrap_or_default();
    let mut delays: Vec<(f64, f64)> = Vec::new();
    let mut lost = 0usize;
    let mut value = 0;
    while start.elapsed() < Duration::from_secs_f64(3.0) {
        // A device arriving mid-hold, as Sunshine's pad does when a stream starts.
        if strangers.len() == 2 && start.elapsed() > Duration::from_millis(500) {
            for (name, mouse) in [
                ("DANSTICK RSTESTSTRANGER late mouse", true),
                ("DANSTICK RSTESTSTRANGER late keys", false),
            ] {
                let (device, node) = stranger(name, mouse);
                watch.watch(&node);
                strangers.push(device);
            }
        }
        value = 1 - value;
        let wrote = Instant::now();
        one.emit(EventType::KEY.0, FIRST_KEY, value);
        if clone_reports(&mut clone, FIRST_KEY, value, 1.0) {
            let at = wrote.duration_since(start).as_secs_f64();
            delays.push((wrote.elapsed().as_secs_f64() * 1000.0, at));
        } else {
            lost += 1;
        }
        daemon.pump(0.0);
        std::thread::sleep(Duration::from_millis(15));
    }
    two.emit(EventType::KEY.0, FIRST_KEY, 0);
    let claimed = daemon
        .wait_for("claim", |e| e["name"] == STRANGER_SECOND.name, 3.0)
        .is_some();
    daemon.pump(1.0);
    let opened = watch.opened();

    delays.sort_by(|a, b| a.0.total_cmp(&b.0));
    let ms: Vec<f64> = delays.iter().map(|d| d.0).collect();
    let slowest: Vec<String> = delays
        .iter()
        .rev()
        .take(5)
        .map(|(ms, at)| format!("{ms:.1}ms@{at:.2}s"))
        .collect();
    eprintln!(
        "STRANGER from unix {wall:.3}: presses n={} p50={:.2} p95={:.2} slowest={slowest:?} lost={lost} opened={opened:?}",
        ms.len(),
        percentile(&ms, 0.5),
        percentile(&ms, 0.95),
    );
    assert!(claimed, "player two never took a seat");
    assert_eq!(
        lost, 0,
        "player one's presses were lost while player two joined"
    );
    let worst = ms.last().copied().unwrap_or(0.0);
    assert!(
        worst <= PROMPT_MS,
        "a press of player one's took {worst:.1} ms while player two joined"
    );
    assert!(
        opened.is_empty(),
        "the daemon opened devices that are nobody's pad: {opened:?}"
    );

    drop(daemon);
    let _ = std::fs::remove_dir_all(&root);
}

const CHURN_SEATED: PadId = PadId {
    name: "DANSTICK RSTESTCHURN seated",
    pid: 0x0f40,
    only: "RSTESTCHURN",
};
const CHURN_GUEST: PadId = PadId {
    name: "DANSTICK RSTESTCHURN guest",
    pid: 0x0f41,
    only: "RSTESTCHURN",
};

/// A seated pad's presses stay prompt while other pads come and go again and again,
/// as Sunshine's pads and danstick's own clones do while a stream starts.
#[test]
#[ignore = "flaky on CI: dscrawford/danstick#53"]
fn a_seated_pad_stays_prompt_while_other_pads_come_and_go() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    const PROMPT_MS: f64 = 50.0;
    let _seated = LiveGuard::new(CHURN_SEATED);
    let _guest = LiveGuard::new(CHURN_GUEST);
    let root = std::env::temp_dir().join(format!("danstick-churn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let log = root.join("daemon.log");

    let mut one = TestPad::new(CHURN_SEATED);
    let mut daemon = Daemon::spawn(
        &root,
        CHURN_SEATED,
        &[],
        &[("DANSTICK_SLOTS", "fixed")],
        Some(&log),
    );
    let before = daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    daemon.seat_by_hold_as(&mut one, 1);
    one.emit(EventType::KEY.0, FIRST_KEY, 0);
    let mut clone = evdev::Device::open(&standing(&before)[&1]).expect("player 1's clone");
    clone.set_nonblocking(true).expect("nonblocking");
    daemon.pump(0.5);
    while clone.fetch_events().is_ok_and(|mut e| e.next().is_some()) {}
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4, "hold": 0.3}));
    daemon.pump(0.3);

    // A pad of the daemon's own kind and one it is not scoped to, each made and dropped in turn.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let churn = {
        let stop = std::sync::Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut rounds = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let mut guest = TestPad::new(CHURN_GUEST);
                let other = TestPad::with_id("DANSTICK RSTESTELSEWHERE pad", PAD_VID, 0x0f42);
                // Long enough to take a seat, as a stream's pads do, and then gone again.
                guest.hold(FIRST_KEY, 0.5);
                std::thread::sleep(Duration::from_millis(100));
                drop(guest);
                drop(other);
                std::thread::sleep(Duration::from_millis(150));
                rounds += 1;
            }
            rounds
        })
    };

    let start = Instant::now();
    let mut delays: Vec<(f64, f64)> = Vec::new();
    let mut lost = 0usize;
    let mut lost_at: Vec<String> = Vec::new();
    let mut value = 0;
    while start.elapsed() < Duration::from_secs_f64(8.0) {
        value = 1 - value;
        let wrote = Instant::now();
        one.emit(EventType::KEY.0, FIRST_KEY, value);
        if clone_reports(&mut clone, FIRST_KEY, value, 1.0) {
            let at = wrote.duration_since(start).as_secs_f64();
            delays.push((wrote.elapsed().as_secs_f64() * 1000.0, at));
        } else {
            lost += 1;
            lost_at.push(format!("{:.2}s", wrote.duration_since(start).as_secs_f64()));
        }
        daemon.pump(0.0);
        std::thread::sleep(Duration::from_millis(15));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let rounds = churn.join().expect("the churn");
    daemon.pump(0.5);
    let seated_guest = daemon
        .events
        .iter()
        .any(|e| e["event"] == "claim" && e["name"] == CHURN_GUEST.name);

    delays.sort_by(|a, b| a.0.total_cmp(&b.0));
    let ms: Vec<f64> = delays.iter().map(|d| d.0).collect();
    let slowest: Vec<String> = delays
        .iter()
        .rev()
        .take(5)
        .map(|(ms, at)| format!("{ms:.1}ms@{at:.2}s"))
        .collect();
    let logged = std::fs::read_to_string(&log).unwrap_or_default();
    let slow_steps: Vec<String> = logged
        .lines()
        .filter(|line| line.contains("slow step"))
        .map(str::to_owned)
        .collect();
    eprintln!(
        "CHURN rounds={rounds}: presses n={} p50={:.2} p95={:.2} slowest={slowest:?} lost={lost} lost_at={lost_at:?}\nCHURN slow steps:\n{}",
        ms.len(),
        percentile(&ms, 0.5),
        percentile(&ms, 0.95),
        slow_steps.join("\n"),
    );
    assert!(
        rounds >= 3,
        "the other pads came and went only {rounds} times"
    );
    if lost > 0 || !seated_guest {
        let said: Vec<&str> = logged
            .lines()
            .filter(|line| line.contains(" INFO ") || line.contains(" WARN "))
            .filter(|line| !line.contains("slow step"))
            .collect();
        eprintln!("CHURN daemon said:\n{}", said.join("\n"));
    }
    assert!(seated_guest, "the pad that came and went never took a seat");
    assert_eq!(
        lost, 0,
        "player one's presses were lost while other pads came and went"
    );
    let worst = ms.last().copied().unwrap_or(0.0);
    assert!(
        worst <= PROMPT_MS,
        "a press of player one's took {worst:.1} ms while other pads came and went"
    );

    drop(daemon);
    let _ = std::fs::remove_dir_all(&root);
}

const GONE_WAITING: PadId = PadId {
    name: "DANSTICK RSTESTGONE waiting",
    pid: 0x0f50,
    only: "RSTESTGONE",
};

/// A pad seating is listening to that goes is warned about once and listened to no more:
/// its dead node reads as ready for ever, and every wake of the loop read it again.
#[test]
fn a_pad_that_goes_while_seating_listens_is_dropped_at_once() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let _waiting = LiveGuard::new(GONE_WAITING);
    let root = std::env::temp_dir().join(format!("danstick-gone-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let log = root.join("daemon.log");
    let mut daemon = Daemon::spawn(
        &root,
        GONE_WAITING,
        &[],
        &[("DANSTICK_SLOTS", "fixed")],
        Some(&log),
    );
    daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4, "hold": 1.0}));
    let mut pad = TestPad::new(GONE_WAITING);
    let node = pad.event();
    let listening = |text: &str| -> Option<String> {
        text.lines()
            .rfind(|line| line.contains("seating: listening on"))
            .map(str::to_owned)
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        daemon.pump(0.2);
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        if listening(&text).is_some_and(|line| line.contains(&node)) {
            break;
        }
    }
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        listening(&text).is_some_and(|line| line.contains(&node)),
        "seating never listened to {node}"
    );

    drop(pad);
    daemon.pump(1.5);
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let warnings = text
        .lines()
        .filter(|line| line.contains("seating: reading pad"))
        .count();
    let last = listening(&text).unwrap_or_default();
    eprintln!("GONE {node}: {warnings} warning(s); last {last}");
    assert!(
        warnings <= 1,
        "seating read the gone pad {warnings} times, warning each time"
    );
    assert!(
        !last.contains(&node),
        "seating still listens to the gone pad: {last}"
    );

    drop(daemon);
    let _ = std::fs::remove_dir_all(&root);
}

/// Three seated under fixed slots, for one whose pad goes while the others play on.
const LEAVING: PadId = PadId {
    name: "DANSTICK RSTESTLEAVING a",
    pid: 0x1100,
    only: "RSTESTLEAVING",
};

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;

/// A clone's axis as the kernel holds it now: its value and its declared range.
fn axis_now(clone: &evdev::Device, code: u16) -> AbsInfo {
    clone
        .get_absinfo()
        .expect("absinfo")
        .find(|(axis, _)| axis.0 == code)
        .map(|(_, info)| info)
        .unwrap_or_else(|| panic!("the clone has no axis {code}"))
}

/// What the clone's ABS_X reads with the pad's stick left, centred and right, ending held left.
fn stick_travel(daemon: &mut Daemon, pad: &mut TestPad, clone: &evdev::Device) -> [i32; 3] {
    let mut read = [0; 3];
    for (at, value) in [0, 128, 255, 0].into_iter().enumerate() {
        pad.emit(EventType::ABSOLUTE.0, ABS_X, value);
        daemon.pump(0.3);
        if at < 3 {
            read[at] = axis_now(clone, ABS_X).value();
        }
    }
    read
}

/// The owner's evening: three pads seated, the third's battery dies while the
/// other two walk with their left sticks held. The two clones stay the devices
/// the game opened, still held where their sticks are, with their full travel.
#[test]
fn a_seat_leaving_leaves_the_other_seats_clones_alone() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let names = ["a", "b", "c"];
    let _guards: Vec<LiveGuard> = names
        .iter()
        .enumerate()
        .map(|(at, letter)| {
            LiveGuard::for_signature(format!(
                "{PAD_VID:04x}:{:04x}:DANSTICK {} {letter}",
                LEAVING.pid + at as u16,
                LEAVING.only
            ))
        })
        .collect();
    let root = std::env::temp_dir().join(format!("danstick-leaving-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let mut pads = four_pads(LEAVING);
    pads.truncate(3);
    let mut daemon = Daemon::spawn(
        &root,
        LEAVING,
        &[],
        &[("DANSTICK_SLOTS", "fixed")],
        Some(&root.join("daemon.log")),
    );
    let before = daemon
        .wait_for("state", |e| standing(e).len() == 4, 8.0)
        .expect("four slots never stood");
    let nodes = standing(&before);
    for (at, pad) in pads.iter_mut().enumerate() {
        daemon.seat_by_hold_as(pad, at as u64 + 1);
        daemon.pump(0.5);
    }
    let clones: Vec<evdev::Device> = [1, 2]
        .iter()
        .map(|player| {
            let device = evdev::Device::open(&nodes[player]).expect("open a clone");
            device.set_nonblocking(true).expect("nonblocking");
            device
        })
        .collect();
    let mut travel = Vec::new();
    for (pad, clone) in pads.iter_mut().zip(&clones) {
        travel.push(stick_travel(&mut daemon, pad, clone));
        pad.emit(EventType::ABSOLUTE.0, ABS_Y, 255);
    }
    daemon.pump(0.3);
    let held: Vec<(AbsInfo, AbsInfo)> = clones
        .iter()
        .map(|clone| (axis_now(clone, ABS_X), axis_now(clone, ABS_Y)))
        .collect();
    for (at, (x, y)) in held.iter().enumerate() {
        assert!(
            x.value() < -30000 && y.value() > 30000,
            "player {}'s held stick never reached its clone: x {} y {}",
            at + 1,
            x.value(),
            y.value()
        );
    }
    let made: Vec<usize> = [1, 2]
        .iter()
        .map(|p| clone_lines(&root, *p).len())
        .collect();

    // The battery dies: its node goes (ENODEV), and the overlay unseats it on `removed`.
    drop(pads.pop());
    daemon.pump(1.0);
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "unseat", "player": 3}));
    let left = daemon
        .wait_for("state", |e| standing(e).contains_key(&3), 8.0)
        .expect("slot 3 did not stand again");
    assert_eq!(standing(&left)[&3], nodes[&3], "slot 3 moved: {left}");
    // Past the stale check (2 s) too.
    daemon.pump(2.5);

    // Everything wrong is said at once: which of these broke is the finding.
    let mut wrong: Vec<String> = Vec::new();
    for (at, clone) in clones.iter().enumerate() {
        let player = at as u32 + 1;
        let again = clone_lines(&root, player);
        if again.len() != made[at] {
            wrong.push(format!(
                "player {player}'s clone was worked out again: {:?}",
                &again[made[at]..]
            ));
        }
        let (was_x, was_y) = held[at];
        for (name, now, was) in [
            ("ABS_X", axis_now(clone, ABS_X), was_x),
            ("ABS_Y", axis_now(clone, ABS_Y), was_y),
        ] {
            let range = |info: AbsInfo| {
                (
                    info.minimum(),
                    info.maximum(),
                    info.fuzz(),
                    info.flat(),
                    info.resolution(),
                )
            };
            if range(now) != range(was) {
                wrong.push(format!(
                    "player {player}'s {name} range went from {:?} to {:?}",
                    range(was),
                    range(now)
                ));
            }
            if now.value() != was.value() {
                wrong.push(format!(
                    "player {player}'s {name} read {} with its stick still held at {}",
                    now.value(),
                    was.value()
                ));
            }
        }
    }
    for (at, (pad, clone)) in pads.iter_mut().zip(&clones).enumerate() {
        let now = stick_travel(&mut daemon, pad, clone);
        eprintln!(
            "LEAVING player {}: ABS_X left/centre/right {:?} before player 3 left, {now:?} after",
            at + 1,
            travel[at]
        );
        if now != travel[at] {
            wrong.push(format!(
                "player {}'s stick (left, centre, right) read {:?}, now {now:?}",
                at + 1,
                travel[at]
            ));
        }
    }
    let mut watchers: Vec<Watcher> = [1, 2].iter().map(|p| Watcher::open(&nodes[p])).collect();
    for (at, watcher) in watchers.iter_mut().enumerate() {
        pads[at].emit(EventType::KEY.0, FIRST_KEY, 1);
        if !watcher.sees_press(&mut daemon, FIRST_KEY, 3.0) {
            wrong.push(format!("player {}'s presses stopped", at + 1));
        }
        pads[at].emit(EventType::KEY.0, FIRST_KEY, 0);
    }
    for (at, mut clone) in clones.into_iter().enumerate() {
        if matches!(clone.fetch_events(), Err(e) if e.kind() != std::io::ErrorKind::WouldBlock) {
            wrong.push(format!("player {}'s clone was destroyed", at + 1));
        }
    }
    assert!(
        wrong.is_empty(),
        "when player 3 left:\n{}",
        wrong.join("\n")
    );
    drop(daemon);
    let _ = std::fs::remove_dir_all(&root);
}

const STORM: PadId = PadId {
    name: "DANSTICK RSTESTSTORM a",
    pid: 0x1110,
    only: "RSTESTSTORM",
};

/// Clicks per second on every pad at once: a press and a release each.
const STORM_CPS: f64 = 20.0;
const STORM_SECONDS: f64 = 10.0;
/// A frame at 60 Hz: past this a press lands a frame late.
const FRAME_MS: f64 = 16.7;
/// How far apart two players' medians may be before one is being served after the others.
const STORM_SPREAD_MS: f64 = 1.0;

/// Four seated players clicking 20 times a second each, together, with seating open as it is
/// over a game: every edge reaches its clone inside a frame, and no player waits on the others.
///
///     cargo test -p danstick-rs --test daemon_journey -- --nocapture four_players_clicking
#[test]
fn four_players_clicking_twenty_times_a_second_get_the_same_latency() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let flood = click_storm("quiet", STORM, false);
    assert!(
        flood.is_null(),
        "nothing flooded, yet something was replaced: {flood}"
    );
}

const COMBINED_STORM: PadId = PadId {
    name: "DANSTICK RSTESTFLOOD a",
    pid: 0x1120,
    only: "RSTESTFLOOD",
};

/// danstick#64, test 6: the same clicks under a 1 kHz stick flood and a rumble change every
/// frame on each seat. (A gyro cannot be paired to a uinput pad; test 4 floods one.)
#[test]
fn four_players_in_a_combined_storm_keep_every_press_inside_a_frame() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let flood = click_storm("combined", COMBINED_STORM, true);
    for player in 1..=4 {
        let seat = &flood[player.to_string()];
        assert!(
            seat["positions_replaced"].as_u64() > Some(1000),
            "player {player}'s stick flood was not coalesced: {flood}"
        );
        assert!(
            seat["output_replaced"].as_u64() > Some(0),
            "player {player}'s rumble never outran its pad: {flood}"
        );
    }
}

/// Four seated players clicking together for [`STORM_SECONDS`], `combined` with stick and
/// rumble floods; the latency asserts are the same either way. Returns `state`'s `flood`.
fn click_storm(label: &str, id: PadId, combined: bool) -> Value {
    let root = std::env::temp_dir().join(format!("danstick-storm-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");

    let mut pads: Vec<TestPad> = if combined {
        ["a", "b", "c", "d"]
            .iter()
            .enumerate()
            .map(|(at, letter)| {
                TestPad::rumbling(
                    &format!("DANSTICK {} {letter}", id.only),
                    0x1209,
                    id.pid + at as u16,
                )
            })
            .collect()
    } else {
        four_pads(id)
    };
    let mut daemon = Daemon::start(&root, id);
    daemon.pump(1.5);
    for (at, pad) in pads.iter_mut().enumerate() {
        daemon.seat_by_hold_as(pad, at as u64 + 1);
    }
    let added = daemon
        .wait_for(
            "controller",
            |e| e["action"] == "added" && e["roster"].as_array().map(Vec::len) == Some(4),
            5.0,
        )
        .expect("a controller event with all four players");
    let mut clones: Vec<evdev::Device> = (1..=4u64)
        .map(|player| {
            let entry = added["roster"]
                .as_array()
                .and_then(|roster| roster.iter().find(|p| p["player"] == player))
                .unwrap_or_else(|| panic!("player {player} in the roster: {added}"));
            let node = entry["virtual"]["node"]
                .as_str()
                .unwrap_or_else(|| panic!("player {player}'s clone node: {entry}"));
            let clone = evdev::Device::open(node).expect("a clone");
            clone.set_nonblocking(true).expect("nonblocking");
            clone
        })
        .collect();
    // Over a game the overlay keeps seating open for anybody who picks a pad up.
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));
    daemon.pump(0.5);
    for clone in &mut clones {
        while clone.fetch_events().is_ok_and(|mut e| e.next().is_some()) {}
    }
    daemon
        .sock
        .set_read_timeout(Some(Duration::from_millis(1)))
        .expect("short reads");

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let games: Vec<std::thread::JoinHandle<()>> = (1..=4u64)
        .filter(|_| combined)
        .map(|player| {
            let node = added["roster"]
                .as_array()
                .and_then(|roster| roster.iter().find(|p| p["player"] == player))
                .and_then(|entry| entry["virtual"]["node"].as_str())
                .expect("a clone node")
                .to_owned();
            let stop = stop.clone();
            std::thread::spawn(move || {
                let level = |level: u16| evdev::FFEffectData {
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
                };
                let mut game = evdev::Device::open(&node).expect("the game's handle");
                let mut effect = game.upload_ff_effect(level(1)).expect("an effect");
                effect.play(1).expect("play");
                let mut now = 1u16;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    now = now.wrapping_add(977) | 1;
                    effect.update(level(now)).expect("a new level");
                    std::thread::sleep(Duration::from_millis(16));
                }
            })
        })
        .collect();
    let mut seed = 64u32;
    let mut flooded = Instant::now();
    // Every millisecond: each pad's sticks move, and its driver takes what danstick wrote it.
    let mut flood = |pads: &mut [TestPad]| {
        if !combined || flooded.elapsed() < Duration::from_millis(1) {
            return;
        }
        flooded = Instant::now();
        for pad in pads.iter_mut() {
            pad.jitter(&mut seed);
            pad.answer_ff();
        }
    };

    // A click is two edges, so every pad changes once per period.
    let period = Duration::from_secs_f64(1.0 / (2.0 * STORM_CPS));
    let edges = (STORM_SECONDS * 2.0 * STORM_CPS) as usize;
    let mut samples: Vec<Vec<f64>> = (0..4).map(|_| Vec::with_capacity(edges)).collect();
    let mut lost = [0usize; 4];
    let start = Instant::now();
    for edge in 0..edges {
        let due = start + period * edge as u32;
        while Instant::now() < due {
            daemon.pump(0.001);
            flood(&mut pads);
        }
        let value = (edge % 2 == 0) as i32;
        // Rotated each edge so no player is always written, or read, first.
        let order: Vec<usize> = (0..4).map(|k| (k + edge) % 4).collect();
        let mut wrote = [Instant::now(); 4];
        for &at in &order {
            wrote[at] = Instant::now();
            pads[at].emit(EventType::KEY.0, FIRST_KEY, value);
        }
        let mut seen: [Option<f64>; 4] = [None; 4];
        let deadline = due + period;
        while seen.iter().any(Option::is_none) && Instant::now() < deadline {
            for &at in &order {
                if seen[at].is_some() {
                    continue;
                }
                if let Ok(events) = clones[at].fetch_events() {
                    if events
                        .filter(|e| e.event_type() == EventType::KEY && e.code() == FIRST_KEY)
                        .any(|e| e.value() == value)
                    {
                        seen[at] = Some(wrote[at].elapsed().as_secs_f64() * 1000.0);
                    }
                }
            }
            flood(&mut pads);
            std::hint::spin_loop();
        }
        for at in 0..4 {
            // An edge not back before the next one is due counts as the whole period.
            samples[at].push(seen[at].unwrap_or_else(|| {
                lost[at] += 1;
                period.as_secs_f64() * 1000.0
            }));
        }
    }
    let ran = start.elapsed().as_secs_f64();
    for pad in &mut pads {
        pad.emit(EventType::KEY.0, FIRST_KEY, 0);
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    // The games' last words and their effects' erasure still pass through each pad's driver.
    let settled = Instant::now() + Duration::from_millis(500);
    while combined && (games.iter().any(|game| !game.is_finished()) || Instant::now() < settled) {
        for pad in &mut pads {
            pad.answer_ff();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    for game in games {
        game.join().expect("a game");
    }
    daemon
        .sock
        .set_read_timeout(Some(Duration::from_millis(100)))
        .expect("long reads");
    daemon.pump(0.3);
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "status"}));
    let flood_cost = daemon
        .wait_for("state", |_| true, 5.0)
        .map(|state| state["flood"].clone())
        .unwrap_or(Value::Null);

    let mut medians = Vec::new();
    let mut report = Vec::new();
    for (at, sample) in samples.iter_mut().enumerate() {
        sample.sort_by(f64::total_cmp);
        let (p50, p95, p99) = (
            percentile(sample, 0.5),
            percentile(sample, 0.95),
            percentile(sample, 0.99),
        );
        let max = sample.last().copied().unwrap_or(f64::NAN);
        medians.push(p50);
        report.push((at + 1, p50, p95, p99, max));
        eprintln!(
            "STORM {label} player {} n={} p50={p50:.3} p95={p95:.3} p99={p99:.3} max={max:.3} ms lost={}",
            at + 1,
            sample.len(),
            lost[at]
        );
    }
    let spread = medians.iter().copied().fold(f64::MIN, f64::max)
        - medians.iter().copied().fold(f64::MAX, f64::min);
    eprintln!(
        "STORM {label} {edges} edges per pad in {ran:.2}s ({:.1} cps each), median spread {spread:.3} ms, flood {flood_cost}",
        edges as f64 / ran / 2.0
    );
    assert!(
        ran < STORM_SECONDS * 1.1,
        "the harness fell behind: {ran:.2}s for {STORM_SECONDS}s of clicks"
    );
    assert_eq!(lost, [0; 4], "edges that never reached a clone, per player");
    for (player, _, p95, _, _) in &report {
        assert!(
            *p95 < FRAME_MS,
            "player {player}'s p95 is {p95:.3} ms, past a frame: {report:?}"
        );
    }
    assert!(
        spread <= STORM_SPREAD_MS,
        "players' medians are {spread:.3} ms apart: {report:?}"
    );
    drop(daemon);
    let _ = std::fs::remove_dir_all(&root);
    flood_cost
}

const RUMBLE_SWITCH: PadId = PadId {
    name: "DANSTICK RSTESTRUMBLE",
    pid: 0x1101,
    only: "RSTESTRUMBLE",
};

/// A seat's rumble switch belongs to the seat: neither the connection that
/// set it going nor its pad leaving switches it back on.
#[test]
fn a_seats_rumble_switch_outlives_its_connection_and_its_pad() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let root = std::env::temp_dir().join(format!("danstick-rumble-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let (mut daemon, _pads, _slots) = two_seated(&root, RUMBLE_SWITCH, &[]);
    let off = |state: &Value| state["rumble_off"] == serde_json::json!([2]);

    daemon.events.clear();
    let overlay = ask_on_a_connection(
        &daemon,
        serde_json::json!({"cmd": "rumble", "player": 2, "on": false}),
        off,
    );
    daemon
        .wait_for("state", off, 5.0)
        .expect("seat 2's rumble never went off");
    drop(overlay);
    daemon.pump(0.5);
    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "status"}));
    let after = daemon
        .wait_for("state", |_| true, 5.0)
        .expect("no state after status");
    assert!(
        off(&after),
        "the overlay's death switched rumble on: {after}"
    );

    daemon.send(serde_json::json!({"cmd": "unseat", "player": 2}));
    let unseated = daemon
        .wait_for(
            "state",
            |e| {
                e["players"]
                    .as_array()
                    .is_some_and(|seated| !seated.iter().any(|p| p["player"] == 2))
            },
            5.0,
        )
        .expect("seat 2 never emptied");
    assert!(off(&unseated), "an unseat switched rumble on: {unseated}");

    daemon.events.clear();
    daemon.send(serde_json::json!({"cmd": "rumble", "player": 9, "on": false}));
    assert!(
        daemon.wait_for("error", |_| true, 3.0).is_some(),
        "seat 9's rumble went off"
    );
    daemon.send(serde_json::json!({"cmd": "rumble", "player": 2}));
    daemon
        .wait_for("state", |e| e.get("rumble_off").is_none(), 5.0)
        .expect("seat 2's rumble never came on");
    let _ = std::fs::remove_dir_all(&root);
}

/// Sunshine's pad as xpadneo shows it (danstick#73): Bluetooth, 045e:028e, version 0x1130,
/// xpad's buttons, both sticks, 10-bit triggers and a hat.
fn sunshine_pad(name: &str) -> VirtualDevice {
    let mut keys = AttributeSet::<KeyCode>::new();
    for code in [
        0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13a, 0x13b, 0x13c, 0x13d, 0x13e,
    ] {
        keys.insert(KeyCode::new(code));
    }
    let stick = AbsInfo::new(0, -32768, 32767, 16, 128, 0);
    let trigger = AbsInfo::new(0, 0, 1023, 0, 0, 0);
    let hat = AbsInfo::new(0, -1, 1, 0, 0, 0);
    let mut builder = VirtualDevice::builder()
        .expect("uinput")
        .name(name)
        .input_id(InputId::new(BusType::BUS_BLUETOOTH, 0x045e, 0x028e, 0x1130))
        .with_keys(&keys)
        .expect("keys");
    for (axis, info) in [
        (AbsoluteAxisCode::ABS_X, stick),
        (AbsoluteAxisCode::ABS_Y, stick),
        (AbsoluteAxisCode::ABS_Z, trigger),
        (AbsoluteAxisCode::ABS_RX, stick),
        (AbsoluteAxisCode::ABS_RY, stick),
        (AbsoluteAxisCode::ABS_RZ, trigger),
        (AbsoluteAxisCode::ABS_HAT0X, hat),
        (AbsoluteAxisCode::ABS_HAT0Y, hat),
    ] {
        builder = builder
            .with_absolute_axis(&UinputAbsSetup::new(axis, info))
            .expect("axis");
    }
    let device = builder.build().expect("a virtual pad");
    std::thread::sleep(Duration::from_millis(500));
    device
}

/// One stream pad seated on arrival while `console` is in play, as GOTG's relay seats it.
struct Streamed {
    root: PathBuf,
    daemon: Daemon,
    pad: VirtualDevice,
    _guard: LiveGuard,
}

impl Streamed {
    /// `walk`, when given, is stored under its scope before the daemon starts.
    fn seat(id: PadId, console: &str, walk: Option<(&str, Value)>) -> Streamed {
        let name = format!(
            "{} Sunshine P1 (libvirtualhid) X-Box Series Controller",
            id.name
        );
        let signature = danstick_core::profile::signature(0x045e, 0x028e, &name);
        let guard = LiveGuard::for_signature(signature.clone());
        let root =
            std::env::temp_dir().join(format!("danstick-{}-{}", id.only, std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("devices")).expect("mkdir");
        if let Some((scope, walk)) = walk {
            let profile = serde_json::json!({"signature": signature, "mappings": {scope: walk}});
            std::fs::write(
                root.join("devices")
                    .join(danstick_core::profile::filename(&signature)),
                serde_json::to_string_pretty(&profile).expect("json"),
            )
            .expect("a profile");
        }
        let mut daemon = Daemon::start_logging(&root, id);
        daemon.wait_for("state", |_| true, 5.0).expect("a greeting");
        daemon.send(serde_json::json!({"cmd": "scope", "console": console, "game": format!("{console}/game")}));
        daemon.send(serde_json::json!({
            "cmd": "seating", "open": true, "players": 1, "arrive": [id.name]
        }));
        daemon.pump(0.5);
        let pad = sunshine_pad(&name);
        let claim = daemon
            .wait_for("claim", |_| true, 5.0)
            .expect("the stream pad was not seated on arrival");
        assert_eq!(
            (claim["player"].as_u64(), claim["name"].as_str()),
            (Some(1), Some(name.as_str()))
        );
        daemon
            .wait_for("state", |e| e["players"][0]["published"] == true, 5.0)
            .expect("the stream pad's clone never went on the air");
        Streamed {
            root,
            daemon,
            pad,
            _guard: guard,
        }
    }

    fn bindings(&mut self) -> Value {
        self.daemon.events.clear();
        self.daemon
            .send(serde_json::json!({"cmd": "bindings", "player": 1}));
        self.daemon
            .wait_for("bindings", |_| true, 5.0)
            .expect("no bindings event")
    }

    /// Player 1's note in the SDL database, if its line is a guess.
    fn guessed(&self) -> bool {
        let sdl = std::fs::read_to_string(self.root.join("sdl_controllers.txt"))
            .expect("the SDL database");
        assert!(sdl.contains("danstick Player 1"), "{sdl}");
        sdl.lines()
            .any(|line| line.contains("player 1 --") && line.contains("mapping wizard"))
    }

    fn press_start(&mut self) {
        for value in [1, 0] {
            let frame = [
                InputEvent::new(EventType::KEY.0, 0x13b, value),
                InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
            ];
            self.pad.emit(&frame).expect("emit");
            std::thread::sleep(Duration::from_millis(100));
        }
        self.daemon.pump(0.5);
    }
}

impl Drop for Streamed {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

const OWN_XBOX: PadId = PadId {
    name: "DANSTICK RSTESTOWNXBOX",
    pid: 0x028e,
    only: "RSTESTOWNXBOX",
};
const OWN_N64: PadId = PadId {
    name: "DANSTICK RSTESTOWNNSF",
    pid: 0x028e,
    only: "RSTESTOWNNSF",
};
const OWN_WALKED: PadId = PadId {
    name: "DANSTICK RSTESTOWNWALK",
    pid: 0x028e,
    only: "RSTESTOWNWALK",
};

/// danstick#73: GTA VI streamed through Sunshine sat on its idle screen. A full
/// pad seated on arrival with no walk for the Xbox Series plays on its own
/// controls, and `state` and `bindings` say so.
#[test]
fn an_unwalked_stream_pad_plays_the_xbox_series_on_its_own_controls() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let mut seat = Streamed::seat(OWN_XBOX, "xboxseries", None);
    let state = seat
        .daemon
        .wait_for("state", |e| e["players"][0]["own_controls"] == true, 5.0)
        .expect("the seat never said it is on its own controls");
    assert_eq!(state["players"][0]["configured"], false, "{state}");
    assert!(!seat.guessed(), "player 1's SDL line is still a guess");
    let sdl =
        std::fs::read_to_string(seat.root.join("sdl_controllers.txt")).expect("the SDL database");
    let line = sdl
        .lines()
        .find(|line| line.contains("danstick Player 1,"))
        .expect("player 1's line");
    for field in [
        "a:",
        "b:",
        "x:",
        "y:",
        "back:",
        "start:",
        "lefttrigger:",
        "righttrigger:",
        "leftx:",
        "righty:",
        "dpup:",
    ] {
        assert!(line.contains(field), "{field} missing from {line}");
    }

    let bindings = seat.bindings();
    assert_eq!(bindings["own_controls"], true, "{bindings}");
    assert_eq!(bindings["walked"], false, "{bindings}");
    assert_eq!(bindings["scope"], "console:xboxseries", "{bindings}");
    assert!(bindings["controls"]["start"].is_array(), "{bindings}");

    seat.press_start();
    let log = std::fs::read_to_string(seat.root.join("daemon.log")).unwrap_or_default();
    assert!(
        log.contains("player 1: forwarding input to the clone"),
        "Start never reached the clone:\n{log}"
    );
}

/// A console laid out otherwise keeps today's behaviour: nothing of its own until walked.
#[test]
fn an_unwalked_stream_pad_on_the_n64_is_not_put_on_its_own_controls() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let mut seat = Streamed::seat(OWN_N64, "n64", None);
    seat.daemon.pump(1.0);
    let state = seat.daemon.last("state").expect("state").clone();
    assert!(state["players"][0].get("own_controls").is_none(), "{state}");
    assert!(
        seat.guessed(),
        "player 1's SDL line is not the guess it was"
    );
    let bindings = seat.bindings();
    assert_eq!(bindings["own_controls"], false, "{bindings}");
}

/// A stored walk for the scope, thin or not, keeps the seat on its walk.
#[test]
fn a_stored_walk_keeps_a_stream_pad_off_its_own_controls() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    let thin = serde_json::json!({"layout": "xboxseries", "buttons": {
        "a": {"kind": "button", "index": 0},
    }});
    let mut seat = Streamed::seat(OWN_WALKED, "xboxseries", Some(("console:xboxseries", thin)));
    seat.daemon.pump(1.0);
    let state = seat.daemon.last("state").expect("state").clone();
    assert!(state["players"][0].get("own_controls").is_none(), "{state}");
    assert_eq!(
        state["players"][0]["thin"],
        serde_json::json!(["console:xboxseries"]),
        "{state}"
    );
    let bindings = seat.bindings();
    assert_eq!(bindings["own_controls"], false, "{bindings}");
}

const RUMBLE_FRAMES: PadId = PadId {
    name: "DANSTICK RSTESTRUMBLEFRAMES X-Box 360 pad 0",
    pid: MIRROR_PID,
    only: "RSTESTRUMBLEFRAMES",
};
const RUMBLE_FRAMES_GUEST: PadId = PadId {
    name: "DANSTICK RSTESTRUMBLEFRAMES guest",
    pid: 0x0f61,
    only: "RSTESTRUMBLEFRAMES",
};

/// How often the cgroup's CPU quota has stopped this test, to tell a stall danstick did not make.
fn cpu_throttled() -> u64 {
    std::fs::read_to_string("/sys/fs/cgroup/cpu.stat")
        .ok()
        .and_then(|stat| {
            stat.lines()
                .find_map(|line| line.strip_prefix("nr_throttled "))
                .and_then(|count| count.trim().parse().ok())
        })
        .unwrap_or(0)
}

/// What one kind of call cost a game, in ms, sorted.
struct CallCost(Vec<f64>);

impl CallCost {
    fn line(&self, what: &str) -> String {
        let ms = &self.0;
        format!(
            "{what}: n={} p50={:.3} p99={:.3} max={:.3} over4={} over16={}",
            ms.len(),
            percentile(ms, 0.5),
            percentile(ms, 0.99),
            ms.last().copied().unwrap_or(f64::NAN),
            ms.iter().filter(|&&ms| ms > 4.0).count(),
            ms.iter().filter(|&&ms| ms > 16.0).count(),
        )
    }
}

/// One game session's rumble calls.
struct Session {
    uploads: CallCost,
    plays: CallCost,
    failed: Option<String>,
    slowest: Vec<(f64, std::time::SystemTime)>,
}

impl Session {
    /// What this session cost a game beyond the budget, if anything.
    fn missed(&self, p99_ms: f64, worst_ms: f64) -> Option<String> {
        let p99 = percentile(&self.uploads.0, 0.99);
        if p99 >= p99_ms {
            return Some(format!("a game's rumble upload took {p99:.2} ms at p99"));
        }
        [("upload", &self.uploads), ("play", &self.plays)]
            .into_iter()
            .find_map(|(what, cost)| {
                let worst = cost.0.last().copied().unwrap_or(0.0);
                (worst >= worst_ms).then(|| format!("a game's rumble {what} took {worst:.2} ms"))
            })
    }
}

impl std::fmt::Display for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RUMBLEFRAMES {}\nRUMBLEFRAMES {}\nRUMBLEFRAMES uploads over 1 ms at {:?}",
            self.uploads.line("upload"),
            self.plays.line("play"),
            self.slowest
        )
    }
}

/// A game on `node` setting its rumble every `frame` for `playing`, as SDL_RumbleJoystick does.
fn rumble_every_frame(node: &str, frame_time: Duration, playing: Duration) -> Session {
    let level = |level: u16| evdev::FFEffectData {
        direction: 0,
        trigger: evdev::FFTrigger::default(),
        replay: evdev::FFReplay {
            length: 1000,
            delay: 0,
        },
        kind: evdev::FFEffectKind::Rumble {
            strong_magnitude: level,
            weak_magnitude: level / 2,
        },
    };
    let mut clone = evdev::Device::open(node).expect("the game's handle");
    let mut effect = clone.upload_ff_effect(level(1)).expect("an effect");
    let (mut uploads, mut plays, mut slowest) = (Vec::new(), Vec::new(), Vec::new());
    let mut now = 1u16;
    let start = Instant::now();
    let mut frame = 0u32;
    let mut failed = None;
    while start.elapsed() < playing {
        now = now.wrapping_add(977) | 1;
        let asked = Instant::now();
        if let Err(error) = effect.update(level(now)) {
            failed = Some(format!("frame {frame}: update: {error}"));
            break;
        }
        let took = asked.elapsed().as_secs_f64() * 1000.0;
        uploads.push(took);
        if took > 1.0 {
            slowest.push((took, std::time::SystemTime::now()));
        }
        let asked = Instant::now();
        if let Err(error) = effect.play(1) {
            failed = Some(format!("frame {frame}: play: {error}"));
            break;
        }
        plays.push(asked.elapsed().as_secs_f64() * 1000.0);
        frame += 1;
        if let Some(rest) = (start + frame_time * frame).checked_duration_since(Instant::now()) {
            std::thread::sleep(rest);
        }
    }
    if failed.is_none() {
        let _ = effect.stop();
    }
    drop(effect);
    uploads.sort_by(f64::total_cmp);
    plays.sort_by(f64::total_cmp);
    Session {
        uploads: CallCost(uploads),
        plays: CallCost(plays),
        failed,
        slowest,
    }
}

/// Banjo-Kazooie's rumble on the Deck (danstick#76): a game on a clone sets its rumble every
/// frame, as SDL_RumbleJoystick does (an effect update and a play), while the daemon's ticks
/// do their usual seating and siblings work; no call may cost the game a frame.
#[test]
fn a_game_rumbling_every_frame_never_waits_on_the_daemons_ticks() {
    if !uinput_writable() {
        eprintln!("skipped: /dev/uinput is not writable");
        return;
    }
    const UPLOAD_P99_MS: f64 = 1.0;
    const WORST_MS: f64 = 4.0;
    const FRAME: Duration = Duration::from_micros(16_667);
    const PLAYING: Duration = Duration::from_secs(6);
    let _seated = LiveGuard::for_signature(format!(
        "{MIRROR_VID:04x}:{MIRROR_PID:04x}:{}",
        RUMBLE_FRAMES.name
    ));
    let _guest = LiveGuard::new(RUMBLE_FRAMES_GUEST);
    let root = std::env::temp_dir().join(format!("danstick-rumbleframes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let log = root.join("daemon.log");

    // Steam's virtual pad, as danstick's source on a Deck, with motors Steam answers for.
    let mut steam = TestPad::rumbling(RUMBLE_FRAMES.name, MIRROR_VID, MIRROR_PID);
    let mut daemon = Daemon::spawn(&root, RUMBLE_FRAMES, &[], &[], Some(&log));
    daemon.seat_by_hold(&mut steam);
    steam.emit(EventType::KEY.0, FIRST_KEY, 0);
    let added = daemon
        .wait_for("controller", |e| e["action"] == "added", 5.0)
        .expect("a controller event");
    let node = added["roster"]
        .as_array()
        .and_then(|roster| roster.iter().find(|p| p["player"] == 1))
        .and_then(|entry| entry["virtual"]["node"].as_str())
        .unwrap_or_else(|| panic!("player 1's clone node: {added}"))
        .to_owned();
    // Over a game the overlay keeps seating open for anybody who picks a pad up.
    daemon.send(serde_json::json!({"cmd": "seating", "open": true, "players": 4}));
    daemon
        .sock
        .set_read_timeout(Some(Duration::from_millis(1)))
        .expect("short reads");

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Pads coming and going, as a stream's and danstick's own do: every tick has work.
    let churn = {
        let stop = std::sync::Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut rounds = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let mut guest = TestPad::new(RUMBLE_FRAMES_GUEST);
                let other = TestPad::with_id("DANSTICK RSTESTELSEWHERE pad", PAD_VID, 0x0f62);
                // Pressed, but never long enough to take a seat.
                guest.emit(EventType::KEY.0, FIRST_KEY, 1);
                std::thread::sleep(Duration::from_millis(60));
                guest.emit(EventType::KEY.0, FIRST_KEY, 0);
                std::thread::sleep(Duration::from_millis(190));
                drop(guest);
                drop(other);
                std::thread::sleep(Duration::from_millis(150));
                rounds += 1;
            }
            rounds
        })
    };
    let throttled_before = cpu_throttled();
    let mut forwarded = 0;
    let mut sessions: Vec<Session> = Vec::new();
    // A second session only if the first misses: a busy node's scheduler can cost one,
    // while a rumble answered behind the ticks misses every session by ten times.
    for _ in 0..2 {
        let node = node.clone();
        let game = std::thread::spawn(move || rumble_every_frame(&node, FRAME, PLAYING));
        // Steam's side: take what danstick forwards, as Steam does for its motors.
        while !game.is_finished() {
            forwarded += steam.answer_ff();
            daemon.pump(0.0);
            std::thread::sleep(Duration::from_millis(1));
        }
        let session = game.join().expect("the game");
        let done = session.failed.is_some() || session.missed(UPLOAD_P99_MS, WORST_MS).is_none();
        sessions.push(session);
        if done {
            break;
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let rounds = churn.join().expect("the churn");
    let settled = Instant::now() + Duration::from_millis(300);
    while Instant::now() < settled {
        steam.answer_ff();
        std::thread::sleep(Duration::from_millis(1));
    }

    let logged = std::fs::read_to_string(&log).unwrap_or_default();
    let slow_steps: Vec<&str> = logged
        .lines()
        .filter(|line| line.contains("slow step"))
        .collect();
    eprintln!(
        "RUMBLEFRAMES churn={rounds} forwarded={forwarded} throttled={}",
        cpu_throttled().saturating_sub(throttled_before),
    );
    for session in &sessions {
        eprintln!("{session}");
    }
    eprintln!(
        "RUMBLEFRAMES slow steps ({}):\n{}",
        slow_steps.len(),
        slow_steps.join("\n")
    );
    let last = sessions.last().expect("a session");
    if let Some(failed) = &last.failed {
        let said: Vec<&str> = logged
            .lines()
            .filter(|line| !line.contains("slow step"))
            .collect();
        panic!(
            "the game's rumble failed at {failed}; the daemon said:\n{}",
            said.join("\n")
        );
    }
    assert!(
        rounds >= 3,
        "the other pads came and went only {rounds} times"
    );
    assert!(forwarded > 0, "no rumble reached Steam's pad");
    if let Some(missed) = last.missed(UPLOAD_P99_MS, WORST_MS) {
        panic!("{missed}, in each of {} session(s)", sessions.len());
    }
    drop(daemon);
    let _ = std::fs::remove_dir_all(&root);
}
