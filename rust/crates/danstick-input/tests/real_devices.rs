//! The parts of danstick that only exist when there is a device.

use std::collections::BTreeMap;
use std::time::Duration;

use danstick_input::{clone, pad, republish};
use evdev::{
    uinput::VirtualDevice, AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, Device, EventType,
    InputEvent, InputId, KeyCode, UinputAbsSetup,
};

const NAME: &str = "danstick test X-Box 360 pad";
const VID: u16 = 0x045E;
const PID: u16 = 0x028E;

fn uinput_available() -> bool {
    // Writable, not merely present: a Nix build sandbox may have the node but not the permission.
    std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .is_ok()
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

/// Skips the test without uinput; arms a watchdog of 60 s, or of `$budget` seconds.
macro_rules! needs_uinput {
    () => {
        needs_uinput!(60)
    };
    ($budget:expr) => {
        if !uinput_available() {
            eprintln!("skipping: /dev/uinput is not writable");
            return;
        }
        watchdog(Duration::from_secs($budget));
    };
}

/// A source device the kernel will publish as a joypad.
fn spawn_source() -> VirtualDevice {
    let mut keys = AttributeSet::<KeyCode>::new();
    for key in [
        KeyCode::BTN_SOUTH,
        KeyCode::BTN_EAST,
        KeyCode::BTN_NORTH,
        KeyCode::BTN_WEST,
        KeyCode::BTN_TL,
        KeyCode::BTN_TR,
        KeyCode::BTN_SELECT,
        KeyCode::BTN_START,
        KeyCode::BTN_MODE,
        KeyCode::BTN_THUMBL,
        KeyCode::BTN_THUMBR,
    ] {
        keys.insert(key);
    }
    let stick = AbsInfo::new(0, -32768, 32767, 16, 128, 0);
    let trigger = AbsInfo::new(0, 0, 255, 0, 0, 0);
    let mut builder = VirtualDevice::builder()
        .expect("open /dev/uinput")
        .name(NAME)
        .input_id(InputId::new(BusType::BUS_USB, VID, PID, 0x0110))
        .with_keys(&keys)
        .expect("keys");
    for axis in [
        AbsoluteAxisCode::ABS_X,
        AbsoluteAxisCode::ABS_Y,
        AbsoluteAxisCode::ABS_RX,
        AbsoluteAxisCode::ABS_RY,
    ] {
        builder = builder
            .with_absolute_axis(&UinputAbsSetup::new(axis, stick))
            .expect("stick");
    }
    for axis in [AbsoluteAxisCode::ABS_Z, AbsoluteAxisCode::ABS_RZ] {
        builder = builder
            .with_absolute_axis(&UinputAbsSetup::new(axis, trigger))
            .expect("trigger");
    }
    let device = builder.build().expect("build source");
    std::thread::sleep(Duration::from_millis(500));
    device
}

fn clone_of(found: &pad::Pad, player: u32) -> clone::VirtualPad {
    let axes: BTreeMap<u16, danstick_core::calibration::AxisCalibration> = BTreeMap::new();
    let tuning = danstick_core::tuning::Tuning::default();
    let mut virtual_pad = clone::create(
        found,
        player,
        clone::IdentityMode::Mirror,
        &axes,
        tuning,
        false,
        &danstick_core::profile::Mapping::default(),
    )
    .expect("create a clone");
    virtual_pad
        .source
        .set_nonblocking(true)
        .expect("set the source non-blocking");
    virtual_pad
}

fn find(source: &mut VirtualDevice) -> Option<pad::Pad> {
    let wanted: Vec<String> = source
        .enumerate_dev_nodes_blocking()
        .ok()?
        .filter_map(|node| node.ok())
        .map(|node| node.display().to_string())
        .collect();
    pad::discover(pad::Filter::default())
        .ok()?
        .into_iter()
        .find(|found| {
            wanted
                .iter()
                .any(|node| *node == found.path.display().to_string())
        })
}

#[test]
fn a_spawned_pad_is_discovered_with_the_identity_it_declared() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover() finds a joypad it just gained");
    assert_eq!(found.name, NAME);
    assert_eq!((found.vid, found.pid), (VID, PID));
    assert!(!found.event().is_empty());
    // A real pad, not danstick's own clone, which discover() already excludes.
    assert!(!pad::is_danstick_clone(&found.name, &found.phys));
}

#[test]
fn capabilities_are_read_back_with_their_ranges() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover");
    let device = Device::open(&found.path).expect("open the source");
    let (keys, axes) = clone::capabilities(&device);
    assert!(
        keys.contains(&KeyCode::BTN_SOUTH.code()),
        "the buttons it declared: {keys:?}"
    );
    assert!(
        axes.contains(&AbsoluteAxisCode::ABS_X.0),
        "the axes it declared: {axes:?}"
    );
}

#[test]
fn a_clone_mirrors_the_source_and_carries_dansticks_own_name() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover");
    let virtual_pad = clone_of(&found, 3);
    assert_eq!(virtual_pad.name(), clone::virtual_name(3));
    assert!(virtual_pad.name().contains('3'), "{}", virtual_pad.name());

    let identity = clone::Identity::for_source(
        clone::IdentityMode::Mirror,
        &Device::open(&found.path).expect("open"),
        3,
    );
    assert_eq!((identity.vendor, identity.product), (VID, PID));

    let danstick_identity = clone::Identity::for_source(
        clone::IdentityMode::Danstick,
        &Device::open(&found.path).expect("open"),
        3,
    );
    assert_ne!(
        (danstick_identity.vendor, danstick_identity.product),
        (VID, PID),
        "danstick identity must not mirror, or DANSTICK_ONLY_VIRTUAL hides everything"
    );
}

#[test]
fn a_press_on_the_source_arrives_on_the_clone() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover");
    let mut republisher = republish::Republisher::new(vec![clone_of(&found, 1)]);

    // Drain whatever the kernel queued while the clone was built, so the count below starts clean.
    let _ = republisher.forward(0);

    source
        .emit(&[
            InputEvent::new(EventType::KEY.0, KeyCode::BTN_SOUTH.code(), 1),
            InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
        ])
        .expect("emit a press");

    let mut events = 0;
    for _ in 0..50 {
        let pumped = republisher.forward(0);
        events += pumped.events;
        assert!(!pumped.gone, "the source vanished mid-test");
        if events > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(events > 0, "nothing was forwarded in a second");
    republisher.close();
}

#[test]
fn a_paused_republisher_forwards_nothing_but_still_drains() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover");
    let mut republisher = republish::Republisher::new(vec![clone_of(&found, 1)]);
    let _ = republisher.forward(0);

    assert!(!republisher.paused());
    republisher.set_paused(true);
    assert!(republisher.paused());

    source
        .emit(&[
            InputEvent::new(EventType::KEY.0, KeyCode::BTN_SOUTH.code(), 1),
            InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
        ])
        .expect("emit");
    std::thread::sleep(Duration::from_millis(50));

    let pumped = republisher.forward(0);
    assert!(!pumped.gone);

    republisher.set_paused(false);
    assert!(!republisher.paused());
    assert!(republisher.dead().is_empty());
    republisher.close();
}

#[test]
fn a_source_that_goes_away_is_reported_dead_rather_than_spinning() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover");
    let mut republisher = republish::Republisher::new(vec![clone_of(&found, 1)]);
    let _ = republisher.forward(0);

    drop(source);
    std::thread::sleep(Duration::from_millis(300));

    let mut gone = false;
    for _ in 0..50 {
        if republisher.forward(0).gone {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(gone, "the clone never noticed its source had gone");
    assert_eq!(republisher.dead(), vec![0]);
    republisher.close();
}

#[test]
fn discovery_survives_a_machine_with_no_pads_at_all() {
    let pads = pad::discover(pad::Filter::default()).expect("discover must not error");
    for found in &pads {
        assert!(!found.name.is_empty() || !found.event().is_empty());
    }
    let _ = pad::ambiguous_groups(&pads);
}

#[test]
fn undriven_controllers_are_included_by_default_and_only_when_asked() {
    // Filter's Default is written out because include_undriven defaults true, not false.
    let default = pad::Filter::default();
    assert!(!default.include_virtual);
    assert!(
        default.include_undriven,
        "a controller danstick drives itself must be findable without an env var"
    );

    let filtered = pad::discover(pad::Filter {
        include_virtual: false,
        include_undriven: false,
    })
    .expect("discover must not error");
    for found in &filtered {
        assert!(
            !danstick_input::triton::owns(found),
            "{} is driven by danstick but include_undriven asked to exclude it",
            found.path.display()
        );
    }
}

#[test]
fn cemu_profiles_are_written_per_player_and_stop_at_cemus_limit() {
    use danstick_input::artefacts;

    let dir = std::env::temp_dir().join(format!("danstick-cemu-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // Nine players: Cemu has eight slots, and a ninth must get no profile.
    let players: Vec<u32> = (1..=9).collect();
    let written = artefacts::write_cemu_profiles(
        &players,
        None,
        |player| format!("{player:032x}"),
        |player| format!("danstick Player {player}"),
        Some(&dir),
    )
    .expect("writes");

    assert_eq!(written.len(), 8, "{written:?}");
    assert!(written[0].ends_with("controller0.xml"));
    assert!(written[7].ends_with("controller7.xml"));
    assert!(!dir.join("controller8.xml").exists());

    let first = std::fs::read_to_string(&written[0]).expect("read back");
    assert!(
        first.contains("<uuid>0_00000000000000000000000000000001</uuid>"),
        "{first}"
    );
    assert!(first.contains("<display_name>danstick Player 1</display_name>"));

    std::fs::write(dir.join("controller5.xml"), "mine").expect("write");
    artefacts::write_cemu_profiles(
        &[1],
        None,
        |_| "g".to_owned(),
        |_| "n".to_owned(),
        Some(&dir),
    )
    .expect("writes");
    assert_eq!(
        std::fs::read_to_string(dir.join("controller5.xml")).expect("read"),
        "mine",
        "an unmanaged player's profile is theirs, not danstick's to clear"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rewriting_ares_settings_touches_only_the_ports_danstick_manages() {
    use danstick_input::artefacts;
    use std::collections::BTreeMap;

    let existing = "Video\n  Driver: OpenGL 3.2\n  Shader: None\n\
                    VirtualPad1\n  A..South: ;;\n  Start: ;;\n\
                    VirtualMouse1\n  X: stale;;\n\
                    VirtualPad2\n  A..South: old;;\n\
                    VirtualMouse2\n  X: theirs;;\n\
                    Audio\n  Driver: SDL\n";
    let mut blocks = BTreeMap::new();
    blocks.insert(
        1u32,
        "VirtualPad1\n  A..South: new;;\nVirtualMouse1\n  X: 0x2/0/0;;\n".to_owned(),
    );

    let out = artefacts::rewrite_ares_settings(existing, &blocks);

    assert!(out.contains("Video\n  Driver: OpenGL 3.2"), "{out}");
    assert!(out.contains("Audio\n  Driver: SDL"), "{out}");
    assert!(
        out.contains("VirtualMouse1\n  X: 0x2/0/0;;"),
        "the managed port's mouse was not replaced: {out}"
    );
    assert!(
        !out.contains("stale"),
        "a mouse danstick manages survived from last time: {out}"
    );
    assert!(
        out.contains("VirtualMouse2\n  X: theirs;;"),
        "an unmanaged port's mouse is not ours: {out}"
    );
    assert!(out.contains("A..South: new;;"), "player 1 was not replaced");
    assert!(
        out.contains("VirtualPad2\n  A..South: old;;"),
        "an unmanaged port kept whatever was there: {out}"
    );
    assert!(
        !out.contains("A..South: ;;"),
        "the old player 1 survived: {out}"
    );
}

#[test]
fn rewriting_ares_settings_survives_ordering_and_missing_sections() {
    use danstick_input::artefacts::rewrite_ares_settings;
    use std::collections::BTreeMap;

    struct Case {
        name: &'static str,
        existing: &'static str,
        blocks: &'static [(u32, &'static str)],
        must_contain: &'static [&'static str],
        must_not_contain: &'static [&'static str],
    }

    const NEW1: &str = "VirtualPad1\n  A..South: new1;;\nVirtualMouse1\n  X: 0x2/0/0;;\n";
    const NEW2: &str = "VirtualPad2\n  A..South: new2;;\nVirtualMouse2\n  X: 0x2/0/1;;\n";

    let cases = [
        Case {
            name: "the mouse block comes before the pad block in the file",
            existing: "Video\n  Driver: OpenGL\n\
                       VirtualMouse1\n  X: stale;;\n\
                       VirtualPad1\n  A..South: old;;\n\
                       Audio\n  Driver: SDL\n",
            blocks: &[(1, NEW1)],
            must_contain: &[
                "Video\n  Driver: OpenGL",
                "Audio\n  Driver: SDL",
                "A..South: new1;;",
                "VirtualMouse1\n  X: 0x2/0/0;;",
            ],
            must_not_contain: &["stale", "A..South: old;;"],
        },
        Case {
            name: "the file has a pad block but ares never wrote it a mouse block",
            existing: "Video\n  Driver: OpenGL\n\
                       VirtualPad1\n  A..South: old;;\n\
                       Audio\n  Driver: SDL\n",
            blocks: &[(1, NEW1)],
            must_contain: &[
                "Video\n  Driver: OpenGL",
                "Audio\n  Driver: SDL",
                "A..South: new1;;",
                "VirtualMouse1\n  X: 0x2/0/0;;",
            ],
            must_not_contain: &["A..South: old;;"],
        },
        Case {
            name: "the managed player is entirely absent from a fresh file",
            existing: "Video\n  Driver: OpenGL\nAudio\n  Driver: SDL\n",
            blocks: &[(1, NEW1)],
            must_contain: &["Video\n  Driver: OpenGL", "Audio\n  Driver: SDL", NEW1],
            must_not_contain: &[],
        },
        Case {
            name: "the file has no trailing newline before an appended block",
            existing: "Video\n  Driver: OpenGL",
            blocks: &[(1, NEW1)],
            must_contain: &["Video\n  Driver: OpenGL\nVirtualPad1"],
            must_not_contain: &["OpenGLVirtualPad1"],
        },
        Case {
            name: "two managed players interleaved by type rather than by port",
            existing: "VirtualPad1\n  A..South: old1;;\nVirtualPad2\n  A..South: old2;;\n\
                       VirtualMouse1\n  X: stale1;;\nVirtualMouse2\n  X: stale2;;\n",
            blocks: &[(1, NEW1), (2, NEW2)],
            must_contain: &["new1", "new2", "0x2/0/0", "0x2/0/1"],
            must_not_contain: &["old1", "old2", "stale1", "stale2"],
        },
    ];

    for case in cases {
        let blocks: BTreeMap<u32, String> = case
            .blocks
            .iter()
            .map(|(player, text)| (*player, (*text).to_owned()))
            .collect();
        let out = rewrite_ares_settings(case.existing, &blocks);
        for expected in case.must_contain {
            assert!(
                out.contains(expected),
                "[{}] missing {expected:?}:\n{out}",
                case.name
            );
        }
        for forbidden in case.must_not_contain {
            assert!(
                !out.contains(forbidden),
                "[{}] should not contain {forbidden:?}:\n{out}",
                case.name
            );
        }
    }
}

#[test]
fn rewriting_ryujinx_config_keeps_every_other_setting() {
    use danstick_input::artefacts;

    let dir = std::env::temp_dir().join(format!("danstick-ryujinx-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("Config.json");
    std::fs::write(
        &path,
        r#"{"version": 70, "res_scale": 2, "input_config": [
             {"backend": "WindowKeyboard", "player_index": "Player1", "name": "Keyboard"}
           ]}"#,
    )
    .expect("write");

    let entry = danstick_core::ryujinx::input_config(
        1,
        "0600c9a7091200000100000001000000",
        "danstick Player 1",
        0,
    )
    .expect("an entry");
    artefacts::write_ryujinx_config(vec![entry], None, Some(&path)).expect("writes");

    let back: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    assert_eq!(back["version"], 70);
    assert_eq!(back["res_scale"], 2);
    let entries = back["input_config"].as_array().expect("an array");
    assert_eq!(
        entries.len(),
        2,
        "the pad took Player1 and the keyboard moved"
    );
    assert_eq!(entries[0]["name"], "danstick Player 1");
    assert_eq!(entries[0]["player_index"], "Player1");
    assert_eq!(
        entries[1]["name"], "Keyboard",
        "the user's own keyboard entry survived"
    );
    assert_eq!(entries[1]["player_index"], "Player2");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn neither_writer_invents_a_config_that_was_never_there() {
    use danstick_input::artefacts;
    use std::collections::BTreeMap;

    // Writing one from nothing would leave the emulator with danstick's ports.
    let missing = std::path::Path::new("/nonexistent-danstick-emulator/settings.bml");
    assert!(artefacts::write_ares_settings(&BTreeMap::new(), Some(missing)).is_err());
    assert!(artefacts::write_ryujinx_config(Vec::new(), None, Some(missing)).is_err());
}

#[test]
fn a_press_on_the_source_shows_in_the_dsu_picture() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover");
    let mut republisher = republish::Republisher::new(vec![clone_of(&found, 1)]);
    let _ = republisher.forward(0);

    source
        .emit(&[
            InputEvent::new(EventType::KEY.0, KeyCode::BTN_SOUTH.code(), 1),
            InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Y.0, -32768),
            InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
        ])
        .expect("emit");
    let mut seen = false;
    for _ in 0..50 {
        let _ = republisher.forward(0);
        let pad = republisher.pads[0].tracker.pad();
        if pad.buttons & danstick_core::dsu::button::CROSS != 0 {
            assert_eq!(pad.left_y, 255, "stick up is 255 in DSU");
            seen = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(seen, "the press never reached the DSU picture");
    republisher.close();
}

#[test]
fn pausing_releases_the_dsu_picture_as_well_as_the_clone() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover");
    let mut republisher = republish::Republisher::new(vec![clone_of(&found, 1)]);
    let _ = republisher.forward(0);

    source
        .emit(&[
            InputEvent::new(EventType::KEY.0, KeyCode::BTN_EAST.code(), 1),
            InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
        ])
        .expect("emit");
    let mut held = false;
    for _ in 0..50 {
        let _ = republisher.forward(0);
        if republisher.pads[0].tracker.pad().buttons & danstick_core::dsu::button::CIRCLE != 0 {
            held = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(held, "the press never arrived");

    republisher.set_paused(true);
    assert_eq!(
        republisher.pads[0].tracker.pad().buttons,
        0,
        "pausing left a button held in the DSU picture"
    );

    source
        .emit(&[
            InputEvent::new(EventType::KEY.0, KeyCode::BTN_SOUTH.code(), 1),
            InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
        ])
        .expect("emit");
    std::thread::sleep(Duration::from_millis(50));
    let _ = republisher.forward(0);
    assert_eq!(republisher.pads[0].tracker.pad().buttons, 0);
    republisher.set_paused(false);
    republisher.close();
}

/// A motion sensor the kernel will publish, declaring its own units.
fn spawn_imu(counts_per_g: i32, counts_per_dps: i32) -> VirtualDevice {
    let accel = AbsInfo::new(0, -32768, 32767, 0, 0, counts_per_g);
    let gyro = AbsInfo::new(0, -32768, 32767, 0, 0, counts_per_dps);
    let mut builder = VirtualDevice::builder()
        .expect("open /dev/uinput")
        .name("danstick test IMU")
        .input_id(InputId::new(BusType::BUS_USB, VID, PID, 0x0110));
    for axis in [
        AbsoluteAxisCode::ABS_X,
        AbsoluteAxisCode::ABS_Y,
        AbsoluteAxisCode::ABS_Z,
    ] {
        builder = builder
            .with_absolute_axis(&UinputAbsSetup::new(axis, accel))
            .expect("accel");
    }
    for axis in [
        AbsoluteAxisCode::ABS_RX,
        AbsoluteAxisCode::ABS_RY,
        AbsoluteAxisCode::ABS_RZ,
    ] {
        builder = builder
            .with_absolute_axis(&UinputAbsSetup::new(axis, gyro))
            .expect("gyro");
    }
    let device = builder.build().expect("build imu");
    std::thread::sleep(Duration::from_millis(300));
    device
}

fn node_of(device: &mut VirtualDevice) -> std::path::PathBuf {
    device
        .enumerate_dev_nodes_blocking()
        .expect("nodes")
        .filter_map(|node| node.ok())
        .next()
        .expect("a node")
}

#[test]
fn a_kernel_imu_is_scaled_by_the_resolution_it_declares() {
    needs_uinput!();
    let mut imu = spawn_imu(8192, 1024);
    let node = node_of(&mut imu);
    let mut sensor = danstick_input::motion::Sensor::open(&node).expect("open the imu");
    assert!(
        sensor.motion().is_none(),
        "nothing read yet is nothing to publish"
    );

    imu.emit(&[
        InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_X.0, 0),
        InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Y.0, 8192),
        InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Z.0, 0),
        InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_RX.0, 1024),
        InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_RY.0, 2048),
        InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_RZ.0, -512),
        InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
    ])
    .expect("emit a sample");
    let mut sample = None;
    for _ in 0..50 {
        assert!(sensor.read().expect("read"), "the imu vanished");
        if let Some(motion) = sensor.motion() {
            sample = Some(motion);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let sample = sample.expect("a sample within a second");
    assert_eq!(sample.accel, [0.0, -1.0, 0.0], "one g up, in DSU's frame");
    assert_eq!(
        sample.gyro,
        [1.0, -2.0, 0.5],
        "pitch kept, yaw and roll flipped"
    );
    assert!(sample.timestamp_us > 0, "stamped from the event, not zero");
}

#[test]
fn an_imu_that_vanishes_is_reported_gone_not_an_error() {
    needs_uinput!();
    let mut imu = spawn_imu(1, 1);
    let node = node_of(&mut imu);
    let mut sensor = danstick_input::motion::Sensor::open(&node).expect("open the imu");
    drop(imu);
    std::thread::sleep(Duration::from_millis(300));
    let mut gone = false;
    for _ in 0..50 {
        match sensor.read() {
            Ok(true) => std::thread::sleep(Duration::from_millis(20)),
            Ok(false) => {
                gone = true;
                break;
            }
            Err(error) => panic!("an error rather than a clean 'gone': {error}"),
        }
    }
    assert!(gone, "the sensor never noticed its device had gone");
}

/// A clone of `found` built with `tuning`, and its own node reopened for reading.
fn tuned_clone_of(
    found: &pad::Pad,
    tuning: danstick_core::tuning::Tuning,
) -> (clone::VirtualPad, Device) {
    let axes: BTreeMap<u16, danstick_core::calibration::AxisCalibration> = BTreeMap::new();
    let mut virtual_pad = clone::create(
        found,
        1,
        clone::IdentityMode::Mirror,
        &axes,
        tuning,
        false,
        &danstick_core::profile::Mapping::default(),
    )
    .expect("create a clone");
    virtual_pad
        .source
        .set_nonblocking(true)
        .expect("set the source non-blocking");
    let node = virtual_pad.node().expect("the clone's node");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let reader = loop {
        match Device::open(&node) {
            Ok(device) => break device,
            Err(error) if std::time::Instant::now() < deadline => {
                let _ = error;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => panic!("open the clone {node}: {error}"),
        }
    };
    reader.set_nonblocking(true).expect("non-blocking");
    (virtual_pad, reader)
}

fn drain_clone(reader: &mut Device) -> Vec<(u16, u16, i32)> {
    let mut out = Vec::new();
    for _ in 0..20 {
        match reader.fetch_events() {
            Ok(events) => out.extend(
                events
                    .filter(|e| e.event_type() != EventType::SYNCHRONIZATION)
                    .map(|e| (e.event_type().0, e.code(), e.value())),
            ),
            Err(_) => break,
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    out
}

#[test]
fn a_bouncing_button_reaches_the_clone_as_one_press() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover");
    let tuning = danstick_core::tuning::Tuning {
        debounce_ms: 40,
        ..danstick_core::tuning::Tuning::default()
    };
    let (vpad, mut reader) = tuned_clone_of(&found, tuning);
    let mut republisher = republish::Republisher::new(vec![vpad]);
    let _ = republisher.forward(0);
    let _ = drain_clone(&mut reader);

    let key = KeyCode::BTN_SOUTH.code();
    let press = |source: &mut VirtualDevice, value: i32| {
        source
            .emit(&[
                InputEvent::new(EventType::KEY.0, key, value),
                InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
            ])
            .expect("emit");
    };
    press(&mut source, 1);
    std::thread::sleep(Duration::from_millis(20));
    let _ = republisher.forward(0);
    press(&mut source, 0);
    std::thread::sleep(Duration::from_millis(5));
    press(&mut source, 1);
    std::thread::sleep(Duration::from_millis(20));
    let _ = republisher.forward(0);
    republisher.flush_debounce();
    let seen = drain_clone(&mut reader);
    assert_eq!(
        seen,
        vec![(EventType::KEY.0, key, 1)],
        "one press, no bounce"
    );

    std::thread::sleep(Duration::from_millis(80));
    republisher.flush_debounce();
    assert!(drain_clone(&mut reader).is_empty());

    press(&mut source, 0);
    std::thread::sleep(Duration::from_millis(20));
    let _ = republisher.forward(0);
    republisher.flush_debounce();
    assert!(
        drain_clone(&mut reader).is_empty(),
        "held back, not delivered yet"
    );
    std::thread::sleep(Duration::from_millis(60));
    republisher.flush_debounce();
    assert_eq!(drain_clone(&mut reader), vec![(EventType::KEY.0, key, 0)]);
    republisher.close();
}

#[test]
fn a_deadzone_flattens_drift_and_keeps_the_ends() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover");
    let tuning = danstick_core::tuning::Tuning {
        deadzone: BTreeMap::from([(AbsoluteAxisCode::ABS_X.0, 0.2)]),
        ..danstick_core::tuning::Tuning::default()
    };
    let (vpad, mut reader) = tuned_clone_of(&found, tuning);
    let mut republisher = republish::Republisher::new(vec![vpad]);
    let _ = republisher.forward(0);
    let _ = drain_clone(&mut reader);

    let mut send = |value: i32| {
        source
            .emit(&[
                InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_X.0, value),
                InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
            ])
            .expect("emit");
        std::thread::sleep(Duration::from_millis(20));
        let _ = republisher.forward(0);
        drain_clone(&mut reader)
    };
    assert_eq!(send(32767), vec![(EventType::ABSOLUTE.0, 0, 32767)]);
    // Drift inside the band reads as centred.
    assert_eq!(send(3000), vec![(EventType::ABSOLUTE.0, 0, 0)]);
    assert!(send(-5000).is_empty(), "drift inside the band is silence");
    source
        .emit(&[
            InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Y.0, 3000),
            InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
        ])
        .expect("emit");
    std::thread::sleep(Duration::from_millis(20));
    let _ = republisher.forward(0);
    assert_eq!(
        drain_clone(&mut reader),
        vec![(EventType::ABSOLUTE.0, 1, 3000)]
    );
    republisher.close();
}

#[test]
fn an_ignored_button_and_axis_never_reach_the_clone() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover");
    let tuning = danstick_core::tuning::Tuning {
        ignore_axes: [AbsoluteAxisCode::ABS_Z.0].into_iter().collect(),
        ignore_buttons: [KeyCode::BTN_EAST.code()].into_iter().collect(),
        ..danstick_core::tuning::Tuning::default()
    };
    let (vpad, mut reader) = tuned_clone_of(&found, tuning);
    let mut republisher = republish::Republisher::new(vec![vpad]);
    let _ = republisher.forward(0);
    let _ = drain_clone(&mut reader);

    source
        .emit(&[
            InputEvent::new(EventType::KEY.0, KeyCode::BTN_EAST.code(), 1),
            InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Z.0, 200),
            InputEvent::new(EventType::KEY.0, KeyCode::BTN_SOUTH.code(), 1),
            InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
        ])
        .expect("emit");
    std::thread::sleep(Duration::from_millis(20));
    let _ = republisher.forward(0);
    assert_eq!(
        drain_clone(&mut reader),
        vec![(EventType::KEY.0, KeyCode::BTN_SOUTH.code(), 1)],
        "only the button that is not ignored"
    );
    assert_eq!(
        republisher.pads[0].tracker.pad().buttons,
        danstick_core::dsu::button::CROSS,
        "and the DSU picture agrees"
    );
    republisher.close();
}

#[test]
fn holding_one_pad_back_leaves_the_others_forwarding() {
    needs_uinput!();
    let mut source_a = spawn_source();
    let found_a = find(&mut source_a).expect("discover a");
    let mut source_b = spawn_source();
    let found_b = find(&mut source_b).expect("discover b");
    assert_ne!(found_a.path, found_b.path, "two distinct source pads");

    let mut republisher =
        republish::Republisher::new(vec![clone_of(&found_a, 1), clone_of(&found_b, 2)]);
    let _ = republisher.forward(0);
    let _ = republisher.forward(1);

    // Hold pad 0 back, as a session-less rebind of player 1 would.
    republisher.hold_back(0, true);
    assert!(republisher.held_back(0));
    assert!(!republisher.held_back(1));
    assert!(
        !republisher.paused(),
        "only one pad is held, not the whole stream"
    );

    for source in [&mut source_a, &mut source_b] {
        source
            .emit(&[
                InputEvent::new(EventType::KEY.0, KeyCode::BTN_SOUTH.code(), 1),
                InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
            ])
            .expect("emit");
    }
    std::thread::sleep(Duration::from_millis(60));

    let held = republisher.forward(0);
    let playing = republisher.forward(1);
    assert_eq!(
        held.frames, 0,
        "the held-back pad forwarded a press to its clone"
    );
    assert!(
        playing.frames > 0,
        "the other pad stopped forwarding while its neighbour was rebound"
    );

    // Letting go resumes forwarding for the held pad.
    republisher.hold_back(0, false);
    assert!(!republisher.held_back(0));
    source_a
        .emit(&[
            InputEvent::new(EventType::KEY.0, KeyCode::BTN_EAST.code(), 1),
            InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
        ])
        .expect("emit");
    std::thread::sleep(Duration::from_millis(60));
    assert!(
        republisher.forward(0).frames > 0,
        "the pad never resumed forwarding after the rebind ended"
    );
    republisher.close();
}

/// Under the 360 identity the clone is a wired Xbox 360 pad whatever is behind
/// it: xpad's id, xpad's layout, and X and Y where xpad writes them.
#[test]
fn under_the_360_identity_the_clone_is_an_xbox_pad_whatever_the_source() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover");
    let axes: BTreeMap<u16, danstick_core::calibration::AxisCalibration> = BTreeMap::new();
    let mut vpad = clone::create(
        &found,
        1,
        clone::IdentityMode::Xbox360,
        &axes,
        danstick_core::tuning::Tuning::default(),
        false,
        &danstick_core::profile::Mapping::default(),
    )
    .expect("create a clone");
    vpad.source
        .set_nonblocking(true)
        .expect("set the source non-blocking");
    let node = vpad.node().expect("the clone's node");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut reader = loop {
        match Device::open(&node) {
            Ok(device) => break device,
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => panic!("open the clone {node}: {error}"),
        }
    };
    reader.set_nonblocking(true).expect("non-blocking");

    let id = reader.input_id();
    assert_eq!(
        (id.vendor(), id.product(), id.version()),
        (0x045e, 0x028e, 0x0110)
    );
    assert_eq!(reader.name(), Some("danstick Player 1"));
    let keys: Vec<u16> = reader
        .supported_keys()
        .expect("keys")
        .iter()
        .map(|key| key.0)
        .collect();
    assert_eq!(keys, danstick_core::xbox::KEYS.to_vec());
    let absinfo: BTreeMap<u16, AbsInfo> = reader
        .get_absinfo()
        .expect("absinfo")
        .map(|(code, info)| (code.0, info))
        .collect();
    assert_eq!(absinfo[&0x02].maximum(), 255, "ABS_Z is a trigger");
    assert_eq!(absinfo[&0x00].minimum(), -32768, "ABS_X is a stick");
    assert!(
        absinfo.contains_key(&0x10),
        "a hat, whatever the source had"
    );
    let guid = danstick_core::emit::virtual_guid(
        1,
        danstick_core::emit::Identity {
            bustype: vpad.identity.bustype,
            vendor: vpad.identity.vendor,
            product: vpad.identity.product,
            version: vpad.identity.version,
        },
    );
    assert!(
        guid.starts_with("0300") && guid.ends_with("5e0400008e02000010010000"),
        "{guid}"
    );

    let mut republisher = republish::Republisher::new(vec![vpad]);
    let _ = republisher.forward(0);
    let _ = drain_clone(&mut reader);
    let emit = |source: &mut VirtualDevice, kind: u16, code: u16, value: i32| {
        source
            .emit(&[
                InputEvent::new(kind, code, value),
                InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
            ])
            .expect("emit");
        std::thread::sleep(Duration::from_millis(20));
    };
    // BTN_NORTH is 0x133, which xpad writes for X: an xpad-family source keeps it as X (#8).
    emit(&mut source, EventType::KEY.0, KeyCode::BTN_NORTH.code(), 1);
    let _ = republisher.forward(0);
    assert_eq!(drain_clone(&mut reader), vec![(EventType::KEY.0, 0x133, 1)]);
    emit(&mut source, EventType::KEY.0, KeyCode::BTN_NORTH.code(), 0);
    let _ = republisher.forward(0);
    assert_eq!(drain_clone(&mut reader), vec![(EventType::KEY.0, 0x133, 0)]);
    // A trigger at the top of its range is 255 on the clone.
    emit(&mut source, EventType::ABSOLUTE.0, 0x02, 255);
    let _ = republisher.forward(0);
    assert_eq!(
        drain_clone(&mut reader),
        vec![(EventType::ABSOLUTE.0, 0x02, 255)]
    );
    // The left stick rides across, rescaled to the same full range.
    emit(&mut source, EventType::ABSOLUTE.0, 0x00, 32767);
    let _ = republisher.forward(0);
    assert_eq!(
        drain_clone(&mut reader),
        vec![(EventType::ABSOLUTE.0, 0x00, 32767)]
    );
    republisher.close();
}

#[test]
fn a_reserved_seat_is_a_pad_in_the_360_layout_with_a_node_of_its_own() {
    needs_uinput!();
    let mut seat = clone::reserve(3, clone::Identity::XBOX360).expect("a seat can be published");
    let node = clone::node_of(&mut seat.device).expect("udev makes it a node");
    // udev's ACL lags the node by a moment; this loop is the test catching up, not a promise.
    let mut opened = None;
    for _ in 0..40 {
        match Device::open(&node) {
            Ok(device) => {
                opened = Some(device);
                break;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let Some(opened) = opened else {
        eprintln!("skipping: {node} never became readable here");
        return;
    };
    assert_eq!(
        opened.name().unwrap_or_default(),
        "danstick Player 3",
        "a launch binds it by name"
    );
    let keys = opened.supported_keys().expect("keys");
    assert!(keys.contains(KeyCode::BTN_SOUTH), "no A to press");
    assert!(keys.contains(KeyCode::BTN_START));
    let axes = opened.supported_absolute_axes().expect("axes");
    assert!(axes.contains(AbsoluteAxisCode::ABS_X), "no left stick");
    assert!(axes.contains(AbsoluteAxisCode::ABS_Z), "no left trigger");
}

#[test]
fn a_claim_that_cannot_open_its_pad_leaves_the_reserved_seat_alone() {
    needs_uinput!();
    // The device a launch is bound to must outlive a failed claim, or nothing can replace it.
    let mut reserved =
        Some(clone::reserve(2, clone::Identity::XBOX360).expect("a seat can be published"));
    let missing = pad::Pad {
        path: std::path::PathBuf::from("/dev/input/event99997"),
        name: "Not Here".to_owned(),
        phys: String::new(),
        uniq: String::new(),
        vid: 1,
        pid: 2,
        syspath: std::path::PathBuf::from("/sys"),
        visible: true,
        motion: None,
    };
    let made = clone::create_on(
        &missing,
        2,
        clone::IdentityMode::Xbox360,
        &BTreeMap::new(),
        Default::default(),
        false,
        &Default::default(),
        &BTreeMap::new(),
        &mut reserved,
    );
    assert!(made.is_err(), "a pad that is not there was cloned");
    assert!(
        reserved.is_some(),
        "the failed claim took the seat's device with it"
    );
    let node = clone::node_of(&mut reserved.as_mut().expect("still there").device);
    assert!(node.is_some(), "the device was left without a node");
}

/// What a source pad was asked to do with its force feedback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    Upload {
        id: i16,
        strong: u16,
        weak: u16,
        length: u16,
    },
    Play {
        id: u16,
        count: i32,
    },
    Erase {
        id: u32,
    },
}

/// A source pad that rumbles, with room for `max_effects`, and a thread playing its driver.
fn spawn_rumbling_source(
    max_effects: u32,
) -> (
    pad::Pad,
    std::sync::mpsc::Receiver<Asked>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    let (found, asked, stop, _source) = spawn_slow_rumbling_source(max_effects, Duration::ZERO);
    (found, asked, stop)
}

/// As [`spawn_rumbling_source`], with a driver that takes `slow` over every upload,
/// and a second handle on the pad to press its buttons with.
/// Presses on the pad's uinput side, as its driver makes them. On its evdev node they
/// would wait on that node's lock, held by a slow upload: a stall no real pad sees.
struct Presser(std::fs::File);

impl Presser {
    fn send_events(&mut self, events: &[InputEvent]) -> std::io::Result<()> {
        use std::io::Write;
        // A 64-bit input_event: a timeval uinput ignores, then type, code, value.
        assert_eq!(std::mem::size_of::<InputEvent>(), 24);
        let mut bytes = Vec::with_capacity(24 * events.len());
        for event in events {
            bytes.extend_from_slice(&[0; 16]);
            bytes.extend_from_slice(&event.event_type().0.to_ne_bytes());
            bytes.extend_from_slice(&event.code().to_ne_bytes());
            bytes.extend_from_slice(&event.value().to_ne_bytes());
        }
        self.0.write_all(&bytes)
    }
}

fn spawn_slow_rumbling_source(
    max_effects: u32,
    slow: Duration,
) -> (
    pad::Pad,
    std::sync::mpsc::Receiver<Asked>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    Presser,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut keys = AttributeSet::<KeyCode>::new();
    for key in [
        KeyCode::BTN_SOUTH,
        KeyCode::BTN_EAST,
        KeyCode::BTN_NORTH,
        KeyCode::BTN_WEST,
        KeyCode::BTN_START,
    ] {
        keys.insert(key);
    }
    let mut ff = AttributeSet::<evdev::FFEffectCode>::new();
    ff.insert(evdev::FFEffectCode::FF_RUMBLE);
    let stick = AbsInfo::new(0, -32768, 32767, 16, 128, 0);
    let mut builder = VirtualDevice::builder()
        .expect("open /dev/uinput")
        .name("danstick test rumbling pad")
        .input_id(InputId::new(BusType::BUS_USB, VID, PID, 0x0110))
        .with_keys(&keys)
        .expect("keys")
        .with_ff(&ff)
        .expect("ff")
        .with_ff_effects_max(max_effects);
    for axis in [AbsoluteAxisCode::ABS_X, AbsoluteAxisCode::ABS_Y] {
        builder = builder
            .with_absolute_axis(&UinputAbsSetup::new(axis, stick))
            .expect("stick");
    }
    let mut device = builder.build().expect("build source");
    std::thread::sleep(Duration::from_millis(500));
    let found = find(&mut device).expect("discover the rumbling pad");
    clone::nonblocking(&device).expect("non-blocking");
    let presser = Presser(
        std::os::fd::AsFd::as_fd(&device)
            .try_clone_to_owned()
            .expect("a second handle on the pad's uinput")
            .into(),
    );
    let (tell, asked) = std::sync::mpsc::channel();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    std::thread::spawn(move || {
        let mut next_id = 0i16;
        while !stopping.load(Ordering::Relaxed) {
            let events: Vec<InputEvent> = match device.fetch_events() {
                Ok(events) => events.collect(),
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
            };
            for event in events {
                match event.destructure() {
                    evdev::EventSummary::UInput(request, evdev::UInputCode::UI_FF_UPLOAD, _) => {
                        let mut upload = device.process_ff_upload(request).expect("begin upload");
                        let data = upload.effect();
                        let (strong, weak) = match data.kind {
                            evdev::FFEffectKind::Rumble {
                                strong_magnitude,
                                weak_magnitude,
                            } => (strong_magnitude, weak_magnitude),
                            _ => (0, 0),
                        };
                        let mut id = upload.effect_id();
                        // The kernel hands an id it chose; -1 here would mean a fresh slot.
                        if id < 0 {
                            id = next_id;
                            next_id += 1;
                        }
                        std::thread::sleep(slow);
                        let _ = tell.send(Asked::Upload {
                            id,
                            strong,
                            weak,
                            length: data.replay.length,
                        });
                        upload.set_retval(0);
                    }
                    evdev::EventSummary::UInput(request, evdev::UInputCode::UI_FF_ERASE, _) => {
                        let mut erase = device.process_ff_erase(request).expect("begin erase");
                        let _ = tell.send(Asked::Erase {
                            id: erase.effect_id(),
                        });
                        erase.set_retval(0);
                    }
                    evdev::EventSummary::ForceFeedback(_, code, count) => {
                        let _ = tell.send(Asked::Play { id: code.0, count });
                    }
                    _ => {}
                }
            }
        }
    });
    (found, asked, stop, presser)
}

/// Wait for the pad's writer to catch up: effects reach the pad off the read loop (danstick#64).
fn effect_counts_become(republisher: &republish::Republisher, wanted: (usize, usize)) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while republisher.pads[0].effect_counts() != wanted && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(republisher.pads[0].effect_counts(), wanted);
}

fn rumble(strong: u16, weak: u16, length: u16) -> evdev::FFEffectData {
    evdev::FFEffectData {
        direction: 0,
        trigger: evdev::FFTrigger::default(),
        replay: evdev::FFReplay { length, delay: 0 },
        kind: evdev::FFEffectKind::Rumble {
            strong_magnitude: strong,
            weak_magnitude: weak,
        },
    }
}

fn open_as_a_game(node: &str) -> Device {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        match Device::open(node) {
            Ok(device) => return device,
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => panic!("open the clone {node}: {error}"),
        }
    }
}

/// Run `game` against a clone while the republisher answers it, as the daemon's loop would.
fn while_republishing<T: Send + 'static>(
    republisher: &mut republish::Republisher,
    game: impl FnOnce() -> T + Send + 'static,
) -> T {
    let playing = std::thread::spawn(game);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !playing.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "the game is still waiting on its clone"
        );
        republisher.feedback(0);
        std::thread::sleep(Duration::from_millis(2));
    }
    playing.join().expect("the game's thread")
}

fn next_asked(asked: &std::sync::mpsc::Receiver<Asked>) -> Asked {
    asked
        .recv_timeout(Duration::from_secs(3))
        .expect("the source was asked nothing")
}

/// A game's rumble on the clone reaches the pad behind it, magnitudes intact, under each identity.
fn rumble_reaches_the_source(mode: clone::IdentityMode) {
    let (found, asked, stop) = spawn_rumbling_source(4);
    let mut vpad = clone::create(
        &found,
        1,
        mode,
        &BTreeMap::new(),
        danstick_core::tuning::Tuning::default(),
        false,
        &danstick_core::profile::Mapping::default(),
    )
    .expect("create a clone");
    let node = vpad.node().expect("the clone's node");
    clone::nonblocking(&vpad.clone).expect("non-blocking");
    let game = open_as_a_game(&node);
    let ff = game
        .supported_ff()
        .expect("the clone advertises force feedback");
    assert!(ff.contains(evdev::FFEffectCode::FF_RUMBLE), "{mode:?}");
    assert_eq!(game.max_ff_effects(), 4, "{mode:?}: the source's count");
    let mut republisher = republish::Republisher::new(vec![vpad]);

    let (game, effect) = while_republishing(&mut republisher, move || {
        let mut game = game;
        let effect = game
            .upload_ff_effect(rumble(0xC000, 0x4000, 500))
            .expect("the clone takes an effect");
        (game, effect)
    });
    let Asked::Upload {
        id: on_source,
        strong,
        weak,
        length,
    } = next_asked(&asked)
    else {
        panic!("not an upload");
    };
    assert_eq!((strong, weak, length), (0xC000, 0x4000, 500), "{mode:?}");

    let mut effect = while_republishing(&mut republisher, move || {
        let mut effect = effect;
        effect.play(1).expect("play");
        std::thread::sleep(Duration::from_millis(50));
        effect
    });
    assert_eq!(
        next_asked(&asked),
        Asked::Play {
            id: on_source as u16,
            count: 1
        }
    );

    effect = while_republishing(&mut republisher, move || {
        effect
            .update(rumble(0x1000, 0xFFFF, 0))
            .expect("the effect takes new magnitudes");
        effect
    });
    assert_eq!(
        next_asked(&asked),
        Asked::Upload {
            id: on_source,
            strong: 0x1000,
            weak: 0xFFFF,
            length: 0
        },
        "{mode:?}: updated in place, on the same effect"
    );
    effect_counts_become(&republisher, (1, 1));

    while_republishing(&mut republisher, move || {
        drop(effect);
        drop(game);
    });
    let mut erased = false;
    while let Ok(asked) = asked.recv_timeout(Duration::from_millis(500)) {
        match asked {
            Asked::Erase { id } => {
                assert_eq!(id, on_source as u32);
                erased = true;
                break;
            }
            Asked::Play { count: 0, .. } => {}
            other => panic!("{mode:?}: {other:?} while erasing"),
        }
    }
    assert!(erased, "{mode:?}: the source still holds the effect");
    effect_counts_become(&republisher, (0, 0));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    republisher.close();
}

#[test]
fn a_mirror_clones_rumble_reaches_the_pad_behind_it() {
    needs_uinput!();
    rumble_reaches_the_source(clone::IdentityMode::Mirror);
}

#[test]
fn a_360_clones_rumble_reaches_the_pad_behind_it() {
    needs_uinput!();
    rumble_reaches_the_source(clone::IdentityMode::Xbox360Numbered);
}

#[test]
fn a_pad_that_cannot_rumble_gets_a_clone_that_advertises_none() {
    needs_uinput!();
    for mode in [clone::IdentityMode::Mirror, clone::IdentityMode::Xbox360] {
        let mut source = spawn_source();
        let found = find(&mut source).expect("discover");
        let mut vpad = clone::create(
            &found,
            1,
            mode,
            &BTreeMap::new(),
            danstick_core::tuning::Tuning::default(),
            false,
            &danstick_core::profile::Mapping::default(),
        )
        .expect("create a clone");
        let game = open_as_a_game(&vpad.node().expect("the clone's node"));
        assert!(game.supported_ff().is_none(), "{mode:?}");
        assert_eq!(game.max_ff_effects(), 0, "{mode:?}");
    }
}

#[test]
fn a_reserved_seat_takes_a_games_rumble_and_never_keeps_it_waiting() {
    needs_uinput!();
    let mut seat = clone::reserve(2, clone::Identity::XBOX360).expect("a seat can be published");
    let node = clone::node_of(&mut seat.device).expect("udev makes it a node");
    let game = open_as_a_game(&node);
    assert!(game
        .supported_ff()
        .is_some_and(|ff| ff.contains(evdev::FFEffectCode::FF_RUMBLE)));
    assert_eq!(game.max_ff_effects(), 16, "xpad's count");
    let playing = std::thread::spawn(move || {
        let mut game = game;
        let mut effect = game.upload_ff_effect(rumble(0x8000, 0x8000, 200))?;
        effect.play(1)?;
        drop(effect);
        Ok::<(), std::io::Error>(())
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !playing.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "the game is waiting on an empty seat"
        );
        seat.answer();
        std::thread::sleep(Duration::from_millis(5));
    }
    playing
        .join()
        .expect("thread")
        .expect("the seat took the effect");
}

/// Upload `effects` to an empty seat, as a game launched before its pad would.
fn upload_to_an_empty_seat(
    seat: &mut clone::Reserved,
    effects: Vec<evdev::FFEffectData>,
) -> (Device, Vec<evdev::FFEffect>) {
    let node = clone::node_of(&mut seat.device).expect("udev makes it a node");
    let game = open_as_a_game(&node);
    let uploading = std::thread::spawn(move || {
        let mut game = game;
        let made: Vec<evdev::FFEffect> = effects
            .into_iter()
            .map(|data| game.upload_ff_effect(data).expect("the seat takes it"))
            .collect();
        (game, made)
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !uploading.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "the game is waiting on an empty seat"
        );
        seat.answer();
        std::thread::sleep(Duration::from_millis(5));
    }
    uploading.join().expect("thread")
}

/// Seat the pad `found` at `seat`, as a claim under GOTG's fixed seats does.
fn sit_down(found: &pad::Pad, seat: clone::Reserved) -> republish::Republisher {
    let mut reserved = Some(seat);
    let vpad = clone::create_on(
        found,
        1,
        clone::IdentityMode::Xbox360Numbered,
        &BTreeMap::new(),
        Default::default(),
        false,
        &Default::default(),
        &BTreeMap::new(),
        &mut reserved,
    )
    .expect("the pad takes the seat");
    assert!(reserved.is_none(), "the seat's device was not reused");
    clone::nonblocking(&vpad.clone).expect("non-blocking");
    republish::Republisher::new(vec![vpad])
}

#[test]
fn an_effect_given_to_an_empty_seat_plays_on_the_pad_that_takes_it() {
    needs_uinput!();
    let mut seat = clone::reserve(1, clone::Identity::XBOX360).expect("a seat can be published");
    let (game, mut effects) = upload_to_an_empty_seat(&mut seat, vec![rumble(0xA000, 0x2000, 300)]);
    assert_eq!(seat.effect_count(), 1, "the seat let the effect go");
    let (found, asked, stop) = spawn_rumbling_source(16);
    let mut republisher = sit_down(&found, seat);
    assert_eq!(
        republisher.pads[0].effect_counts(),
        (1, 0),
        "kept, not yet on the pad"
    );

    let effect = effects.pop().expect("one effect");
    while_republishing(&mut republisher, move || {
        let mut effect = effect;
        effect.play(1).expect("play");
        std::thread::sleep(Duration::from_millis(50));
        // Let go while the clone is answered: unanswered, each erase waits out uinput's 30 s.
        drop(effect);
        drop(game);
    });
    let Asked::Upload {
        id,
        strong,
        weak,
        length,
    } = next_asked(&asked)
    else {
        panic!("the pad was not given the effect");
    };
    assert_eq!((strong, weak, length), (0xA000, 0x2000, 300));
    assert_eq!(
        next_asked(&asked),
        Asked::Play {
            id: id as u16,
            count: 1
        }
    );
    republisher.close();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[test]
fn a_pad_with_fewer_slots_than_its_seat_still_plays_each_effect() {
    needs_uinput!();
    // The seat advertises xpad's 16; this pad holds one.
    let mut seat = clone::reserve(1, clone::Identity::XBOX360).expect("a seat can be published");
    let (game, effects) = upload_to_an_empty_seat(
        &mut seat,
        vec![rumble(0x1111, 0, 100), rumble(0x2222, 0, 100)],
    );
    let (found, asked, stop) = spawn_rumbling_source(1);
    let mut republisher = sit_down(&found, seat);

    let (game, effects) = while_republishing(&mut republisher, move || {
        let mut game = game;
        let mut effects = effects;
        // A third upload once seated: the pad's one slot is free, so it lands there.
        effects.push(
            game.upload_ff_effect(rumble(0x3333, 0, 100))
                .expect("taken"),
        );
        (game, effects)
    });
    assert!(matches!(
        next_asked(&asked),
        Asked::Upload { strong: 0x3333, .. }
    ));
    while_republishing(&mut republisher, move || {
        let mut effects = effects;
        for effect in effects.iter_mut().take(2) {
            effect.play(1).expect("play");
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(effects);
        drop(game);
    });
    let mut played = Vec::new();
    let mut last_upload = 0;
    while let Ok(asked) = asked.recv_timeout(Duration::from_millis(500)) {
        match asked {
            Asked::Upload { strong, .. } => last_upload = strong,
            Asked::Play { count: 1, .. } => played.push(last_upload),
            _ => {}
        }
    }
    assert_eq!(
        played,
        vec![0x1111, 0x2222],
        "each play took the pad's one slot in turn"
    );
    republisher.close();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[test]
fn a_seat_with_rumble_off_keeps_the_games_effects_and_plays_none() {
    needs_uinput!();
    let (found, asked, stop) = spawn_rumbling_source(4);
    let mut vpad = clone_of(&found, 1);
    clone::nonblocking(&vpad.clone).expect("non-blocking");
    let game = open_as_a_game(&vpad.node().expect("the clone's node"));
    let mut republisher = republish::Republisher::new(vec![vpad]);
    let off = std::collections::BTreeSet::from([1]);
    let (game, mut effect) = while_republishing(&mut republisher, move || {
        let mut game = game;
        let mut effect = game
            .upload_ff_effect(rumble(0xC000, 0x4000, 0))
            .expect("the clone takes an effect");
        effect.play(1).expect("play");
        std::thread::sleep(Duration::from_millis(50));
        (game, effect)
    });
    let Asked::Upload { id: on_source, .. } = next_asked(&asked) else {
        panic!("not an upload");
    };
    let playing = Asked::Play {
        id: on_source as u16,
        count: 1,
    };
    assert_eq!(next_asked(&asked), playing);

    republisher.set_rumble_off(&off);
    assert_eq!(
        next_asked(&asked),
        Asked::Play {
            id: on_source as u16,
            count: 0
        },
        "switching off stops what plays"
    );
    effect = while_republishing(&mut republisher, move || {
        effect
            .update(rumble(0xFFFF, 0xFFFF, 0))
            .expect("an off seat still takes an effect");
        effect.play(1).expect("an off seat still takes a play");
        std::thread::sleep(Duration::from_millis(50));
        effect
    });
    while let Ok(heard) = asked.recv_timeout(Duration::from_millis(300)) {
        assert!(
            !matches!(heard, Asked::Play { count, .. } if count != 0),
            "an off seat played {heard:?}"
        );
    }
    assert_eq!(
        republisher.pads[0].effect_counts().0,
        1,
        "the effect is kept"
    );

    republisher.set_rumble_off(&Default::default());
    effect = while_republishing(&mut republisher, move || {
        effect.play(1).expect("play");
        std::thread::sleep(Duration::from_millis(50));
        effect
    });
    assert_eq!(next_asked(&asked), playing, "on again, a play plays");
    while_republishing(&mut republisher, move || {
        drop(effect);
        drop(game);
    });
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    republisher.close();
}

// -- floods (danstick#64) -------------------------------------------------

fn percentile_ms(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    sorted[((sorted.len() - 1) as f64 * fraction).round() as usize]
}

/// One step of a small generator: the same "random" taps and jitter every run.
fn lcg(seed: &mut u32) -> u32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    *seed >> 8
}

/// What a game read from a clone, frame by frame.
#[derive(Default)]
struct Heard {
    frames: Vec<Vec<(u16, u16, i32)>>,
    open: Vec<(u16, u16, i32)>,
}

impl Heard {
    fn read(&mut self, reader: &mut Device) {
        let Ok(events) = reader.fetch_events() else {
            return;
        };
        for event in events {
            if event.event_type() == EventType::SYNCHRONIZATION {
                if !self.open.is_empty() {
                    self.frames.push(std::mem::take(&mut self.open));
                }
            } else {
                self.open
                    .push((event.event_type().0, event.code(), event.value()));
            }
        }
    }

    fn keys(&self) -> Vec<i32> {
        self.frames
            .iter()
            .flat_map(|frame| frame.iter())
            .filter(|(kind, code, _)| {
                *kind == EventType::KEY.0 && *code == KeyCode::BTN_SOUTH.code()
            })
            .map(|&(_, _, value)| value)
            .collect()
    }

    /// Frames that moved a stick and pressed nothing: the ones the cap is about.
    fn position_frames(&self) -> usize {
        self.frames
            .iter()
            .filter(|frame| {
                frame
                    .iter()
                    .all(|(kind, _, _)| *kind == EventType::ABSOLUTE.0)
            })
            .count()
    }
}

const STICKS: [AbsoluteAxisCode; 4] = [
    AbsoluteAxisCode::ABS_X,
    AbsoluteAxisCode::ABS_Y,
    AbsoluteAxisCode::ABS_RX,
    AbsoluteAxisCode::ABS_RY,
];
/// Where the flood leaves each stick: beyond the jitter, so no fuzz filter eats it.
const RESTING: [i32; 4] = [31111, -31111, 30011, -30011];

/// Jitter `sticks` every millisecond for `millis`, tapping A at random; the edges made, in order.
fn flood_sticks(
    mut source: VirtualDevice,
    sticks: &'static [AbsoluteAxisCode],
    millis: u64,
) -> std::thread::JoinHandle<(VirtualDevice, Vec<i32>)> {
    std::thread::spawn(move || {
        let mut seed = 64;
        let mut edges = Vec::new();
        let mut down = false;
        for step in 0..millis {
            let last = step + 1 == millis;
            let mut frame: Vec<InputEvent> = sticks
                .iter()
                .enumerate()
                .map(|(index, axis)| {
                    let value = if last {
                        RESTING[index]
                    } else {
                        (lcg(&mut seed) % 40_000) as i32 - 20_000
                    };
                    InputEvent::new(EventType::ABSOLUTE.0, axis.0, value)
                })
                .collect();
            if lcg(&mut seed).is_multiple_of(23) || (last && down) {
                down = !down;
                edges.push(i32::from(down));
                frame.push(InputEvent::new(
                    EventType::KEY.0,
                    KeyCode::BTN_SOUTH.code(),
                    i32::from(down),
                ));
            }
            source.emit(&frame).expect("emit");
            std::thread::sleep(Duration::from_millis(1));
        }
        (source, edges)
    })
}

/// A clone whose game is read as a game reads it, with nothing on its uinput side to block `pump`.
fn flooded_seat(found: &pad::Pad) -> (republish::Republisher, Device) {
    let mut vpad = clone_of(found, 1);
    clone::nonblocking(&vpad.clone).expect("non-blocking");
    let reader = open_as_a_game(&vpad.node().expect("the clone's node"));
    reader.set_nonblocking(true).expect("non-blocking");
    let mut republisher = republish::Republisher::new(vec![vpad]);
    let _ = republisher.forward(0);
    (republisher, reader)
}

fn pump(republisher: &mut republish::Republisher) {
    let _ = republisher.forward(0);
    republisher.feedback(0);
    republisher.flush_positions();
}

fn resting_on(reader: &Device, sticks: &[AbsoluteAxisCode]) -> Vec<i32> {
    let state = reader.get_abs_state().expect("the clone's axes");
    sticks
        .iter()
        .map(|axis| state[axis.0 as usize].value)
        .collect()
}

/// danstick#64, test 3: both sticks jittering at 1 kHz while a button is tapped.
#[test]
fn a_stick_flood_loses_no_press_and_reaches_the_clone_capped_and_at_its_newest() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover");
    let (mut republisher, mut reader) = flooded_seat(&found);

    let started = std::time::Instant::now();
    let flooding = flood_sticks(source, &STICKS, 2000);
    let mut heard = Heard::default();
    while !flooding.is_finished() {
        pump(&mut republisher);
        heard.read(&mut reader);
        std::thread::sleep(Duration::from_micros(200));
    }
    let elapsed = started.elapsed();
    let (_source, edges) = flooding.join().expect("the flood");
    for _ in 0..20 {
        pump(&mut republisher);
        heard.read(&mut reader);
        std::thread::sleep(Duration::from_millis(2));
    }

    assert_eq!(heard.keys(), edges, "every press and release, in order");
    assert_eq!(resting_on(&reader, &STICKS), RESTING, "the newest position");
    let cap = (elapsed.as_millis() as u64 / danstick_core::flood::POSITION_GAP_MS) as usize + 2;
    let frames = heard.position_frames();
    let counters = republisher.pads[0].flood_counters();
    eprintln!(
        "STICK FLOOD {} edges | {frames} position frames in {elapsed:?} (cap {cap}) | {counters:?}",
        edges.len()
    );
    assert!(frames <= cap, "{frames} position frames, cap {cap}");
    assert!(counters.positions_replaced > 1000, "{counters:?}");
    republisher.close();
}

/// danstick#64, test 5: the game stops reading its pad for 200 ms under a stick flood.
/// evdev keeps 128 events per reader; past that it drops the lot, presses included.
#[test]
fn a_game_that_stalls_200ms_finds_every_press_and_the_newest_position_not_a_backlog() {
    needs_uinput!();
    let mut source = spawn_source();
    let found = find(&mut source).expect("discover");
    let (mut republisher, mut reader) = flooded_seat(&found);

    let flooding = flood_sticks(source, &STICKS[..2], 200);
    while !flooding.is_finished() {
        pump(&mut republisher);
        std::thread::sleep(Duration::from_micros(200));
    }
    let (_source, edges) = flooding.join().expect("the flood");
    for _ in 0..20 {
        pump(&mut republisher);
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut heard = Heard::default();
    for _ in 0..10 {
        heard.read(&mut reader);
    }

    assert!(edges.len() >= 2, "the flood tapped {} times", edges.len());
    assert_eq!(heard.keys(), edges, "every press made during the stall");
    assert_eq!(
        resting_on(&reader, &STICKS[..2]),
        RESTING[..2],
        "the newest position"
    );
    let frames = heard.position_frames();
    let cap = (200 / danstick_core::flood::POSITION_GAP_MS) as usize + 3;
    eprintln!(
        "CONSUMER STALL {} edges | {frames} position frames waiting (cap {cap})",
        edges.len()
    );
    assert!(
        frames <= cap,
        "{frames} position frames replayed, cap {cap}"
    );
    republisher.close();
}

/// A's edges timed from the write on the source to the read on the clone, in ms; a lost one panics.
fn press_latencies(
    republisher: &mut republish::Republisher,
    presser: &mut Presser,
    reader: &mut Device,
    presses: usize,
    mut between: impl FnMut(&mut republish::Republisher),
) -> Vec<f64> {
    let mut latencies = Vec::new();
    for press in 0..presses {
        let down = i32::from(press % 2 == 0);
        let sent = std::time::Instant::now();
        presser
            .send_events(&[
                InputEvent::new(EventType::KEY.0, KeyCode::BTN_SOUTH.code(), down),
                InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
            ])
            .expect("a press");
        'arrival: loop {
            between(republisher);
            pump(republisher);
            if let Ok(events) = reader.fetch_events() {
                for event in events {
                    if event.event_type() == EventType::KEY && event.value() == down {
                        latencies.push(sent.elapsed().as_secs_f64() * 1000.0);
                        break 'arrival;
                    }
                }
            }
            assert!(
                sent.elapsed() < Duration::from_secs(1),
                "press {press} never reached the clone"
            );
            std::thread::sleep(Duration::from_micros(100));
        }
        let rest = std::time::Instant::now();
        while rest.elapsed() < Duration::from_millis(5) {
            between(republisher);
            pump(republisher);
            std::thread::sleep(Duration::from_micros(100));
        }
    }
    latencies.sort_by(f64::total_cmp);
    latencies
}

/// danstick#64, test 2: a game changing its rumble every millisecond on a pad whose
/// driver takes 8 ms over each change.
#[test]
fn a_rumble_storm_on_an_evdev_pad_neither_delays_a_press_nor_floods_the_pad() {
    needs_uinput!();
    let (found, asked, stop, mut presser) = spawn_slow_rumbling_source(4, Duration::from_millis(8));
    let mut vpad = clone_of(&found, 1);
    let node = vpad.node().expect("the clone's node");
    clone::nonblocking(&vpad.clone).expect("non-blocking");
    let mut reader = open_as_a_game(&node);
    reader.set_nonblocking(true).expect("non-blocking");
    let mut republisher = republish::Republisher::new(vec![vpad]);
    let _ = republisher.forward(0);

    let quiet = press_latencies(&mut republisher, &mut presser, &mut reader, 100, |_| {});

    let storming = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let until = storming.clone();
    let node_for_game = node.clone();
    let game = std::thread::spawn(move || {
        let mut game = open_as_a_game(&node_for_game);
        let mut effect = game.upload_ff_effect(rumble(1, 1, 0)).expect("an effect");
        effect.play(1).expect("play");
        let mut level = 1u16;
        while until.load(std::sync::atomic::Ordering::Relaxed) {
            level = level.wrapping_add(211) | 1;
            effect.update(rumble(level, level, 0)).expect("an update");
            std::thread::sleep(Duration::from_millis(1));
        }
        // Once the last level is on the pad, an erase would replace it in the writer's mailbox.
        std::thread::sleep(Duration::from_millis(100));
        // Let go while danstick still answers the clone: unanswered, each erase waits out uinput's 30 s.
        drop(effect);
        drop(game);
        level
    });
    std::thread::sleep(Duration::from_millis(20));
    let started = std::time::Instant::now();
    let storm = press_latencies(&mut republisher, &mut presser, &mut reader, 100, |_| {});
    let elapsed = started.elapsed();
    storming.store(false, std::sync::atomic::Ordering::Relaxed);
    let last = while_republishing(&mut republisher, move || game.join().expect("the game"));
    std::thread::sleep(Duration::from_millis(100));

    let uploads: Vec<u16> = asked
        .try_iter()
        .filter_map(|asked| match asked {
            Asked::Upload { strong, .. } => Some(strong),
            _ => None,
        })
        .collect();
    let counters = republisher.pads[0].flood_counters();
    eprintln!(
        "RUMBLE STORM evdev quiet p50={:.2} p95={:.2} | storm p50={:.2} p95={:.2} max={:.2} | {} uploads in {elapsed:?} | {counters:?}",
        percentile_ms(&quiet, 0.5),
        percentile_ms(&quiet, 0.95),
        percentile_ms(&storm, 0.5),
        percentile_ms(&storm, 0.95),
        percentile_ms(&storm, 1.0),
        uploads.len(),
    );
    assert!(
        percentile_ms(&storm, 0.5) < percentile_ms(&quiet, 0.5) + 1.0,
        "the storm cost a press a millisecond"
    );
    assert!(
        percentile_ms(&storm, 0.95) < 4.0,
        "a press waited on the pad's driver"
    );
    let cap =
        ((elapsed.as_millis() + 150) as u64 / danstick_core::flood::OUTPUT_GAP_MS) as usize + 3;
    assert!(uploads.len() <= cap, "{} writes, cap {cap}", uploads.len());
    assert_eq!(
        uploads.last(),
        Some(&last),
        "the newest level reached the pad"
    );
    assert!(counters.output_replaced > 0, "{counters:?}");
    // Closed while the driver still answers: the writer's last word is an upload.
    republisher.close();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
}
