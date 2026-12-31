//! The 2026 Steam Controller protocol, in Rust, against the same numbers.

use danstick_input::triton;

fn state(buttons: u32, tl: i16, tr: i16, lx: i16, ly: i16, rx: i16, ry: i16) -> Vec<u8> {
    let mut out = vec![0u8]; // seq
    out.extend_from_slice(&buttons.to_le_bytes());
    for value in [tl, tr, lx, ly, rx, ry] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.resize(53, 0);
    out
}

#[test]
fn the_ioctl_opcode_is_the_one_the_kernel_expects() {
    // _IOC(_IOC_READ|_IOC_WRITE, 'H', 0x06, 64).
    assert_eq!(triton::hidiocsfeature(64), 0xC040_4806);
    assert_eq!(triton::hidiocsfeature(32), 0xC020_4806);
    assert_eq!(triton::hidiocsfeature(1) & 0xFFFF, 0x4806);
}

#[test]
#[should_panic(expected = "out of range")]
fn a_length_that_would_run_into_the_direction_bits_is_refused() {
    // 0x4000 overflows the size field into bit 30, one of the direction bits.
    let _ = triton::hidiocsfeature(0x4000);
}

#[test]
fn the_probe_is_gated_by_the_switch_that_protects_real_controllers() {
    let refused = triton::slots_where(true, |_| false);
    assert!(refused.is_empty(), "the probe ran anyway: {refused:?}");

    assert!(danstick_input::pad::wanted_by("Steam Controller", None));
    assert!(danstick_input::pad::wanted_by("Steam Controller", Some("")));
    assert!(danstick_input::pad::wanted_by(
        "Steam Controller",
        Some("Steam")
    ));
    assert!(!danstick_input::pad::wanted_by(
        "Steam Controller",
        Some("a name no pad has")
    ));
}

#[test]
fn the_lizard_mode_packet_is_the_six_bytes_sdl_sends() {
    let packet = triton::lizard_off_packet();
    assert_eq!(packet.len(), 64, "the feature report size");
    assert_eq!(
        &packet[..6],
        &[0x01, 0x87, 0x03, 0x09, 0x00, 0x00],
        "report id, ID_SET_SETTINGS_VALUES, one packed ControllerSetting, \
         SETTING_LIZARD_MODE, LIZARD_MODE_OFF as u16"
    );
    assert!(
        packet[6..].iter().all(|&byte| byte == 0),
        "the rest is zero"
    );
}

#[test]
fn the_packet_matches_the_python_byte_for_byte() {
    // What the deleted Python port (src/padmap/triton.py, before 983bfc3) sent:
    // asked of python3 here, it skipped on every run since the Python went.
    let python = format!("01870309{}", "00".repeat(60));
    let ours = triton::lizard_off_packet()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    assert_eq!(ours, python, "the two ports disagree about the packet");
}

#[test]
fn the_state_reports_field_offsets_are_the_packed_struct() {
    let decoded = triton::decode_state(&state(0xDEAD_BEEF, 111, 222, 1111, -2222, 3333, -4444))
        .expect("a full-length payload decodes");
    assert_eq!(decoded.buttons, 0xDEAD_BEEF);
    assert_eq!(decoded.trigger_left, 111);
    assert_eq!(decoded.trigger_right, 222);
    assert_eq!(decoded.left_x, 1111);
    assert_eq!(decoded.left_y, -2222);
    assert_eq!(decoded.right_x, 3333);
    assert_eq!(decoded.right_y, -4444);
}

#[test]
fn a_short_payload_decodes_to_nothing_rather_than_panicking() {
    let full = state(0, 0, 0, 0, 0, 0, 0);
    for cut in 0..full.len() {
        let _ = triton::decode_state(&full[..cut]);
    }
    assert!(triton::decode_state(&[]).is_none());
    assert!(
        triton::decode_state(&full[..16]).is_none(),
        "one byte short"
    );
    assert!(
        triton::decode_state(&full[..17]).is_some(),
        "exactly enough"
    );
}

#[test]
fn opposite_dpad_directions_cancel() {
    const UP: u32 = 0x0000_2000;
    const DOWN: u32 = 0x0000_0400;
    const LEFT: u32 = 0x0000_1000;
    const RIGHT: u32 = 0x0000_0800;
    assert_eq!(triton::hat_for(0), (0, 0));
    assert_eq!(triton::hat_for(UP), (0, -1));
    assert_eq!(triton::hat_for(DOWN), (0, 1));
    assert_eq!(triton::hat_for(LEFT), (-1, 0));
    assert_eq!(triton::hat_for(RIGHT), (1, 0));
    assert_eq!(triton::hat_for(UP | RIGHT), (1, -1));
    assert_eq!(triton::hat_for(LEFT | RIGHT), (0, 0));
    assert_eq!(triton::hat_for(UP | DOWN), (0, 0));
}

#[test]
fn the_decode_agrees_with_the_python_port() {
    // The deleted Python port's decode_state on these reports (src/padmap/triton.py,
    // before 983bfc3) gave back every field as written: frozen here, like the corpus.
    let cases: [(u32, i16, i16, i16, i16, i16, i16); 6] = [
        (0, 0, 0, 0, 0, 0, 0),
        (0x0000_0001, 0, 0, 0, 0, 0, 0),
        (0x0800_0000, 32767, 0, 0, 0, 0, 0),
        (0, 0, 0, 0, 20000, 0, 0),
        (0, 0, 0, 0, -32768, 0, 0),
        (0xFFFF_FFFF, 32767, 32767, -32768, -32768, 32767, 32767),
    ];
    for (buttons, tl, tr, lx, ly, rx, ry) in cases {
        let ours = triton::decode_state(&state(buttons, tl, tr, lx, ly, rx, ry)).expect("decodes");
        assert_eq!(
            (
                ours.buttons,
                ours.trigger_left,
                ours.trigger_right,
                ours.left_x,
                ours.left_y,
                ours.right_x,
                ours.right_y
            ),
            (buttons, tl, tr, lx, ly, rx, ry),
            "buttons={buttons:#010x}"
        );
    }
}

#[test]
fn only_valve_ids_on_a_hidraw_node_are_ours() {
    let ours = danstick_input::pad::Pad {
        path: "/dev/hidraw7".into(),
        name: "Steam Controller".into(),
        phys: String::new(),
        uniq: String::new(),
        vid: 0x28DE,
        pid: 0x1304,
        syspath: "/sys/x".into(),
        visible: false,
        motion: None,
    };
    assert!(triton::owns(&ours));

    // An ordinary evdev pad, even from Valve, is the kernel's to drive.
    let evdev = danstick_input::pad::Pad {
        path: "/dev/input/event9".into(),
        ..ours.clone()
    };
    assert!(!triton::owns(&evdev));

    // Another vendor's hidraw device is nothing to do with this protocol.
    let other = danstick_input::pad::Pad {
        vid: 0x057E,
        pid: 0x2009,
        ..ours.clone()
    };
    assert!(!triton::owns(&other));
}

#[test]
fn scanning_a_real_machine_does_not_fail() {
    // Whatever is attached, this must answer rather than raise: CI has no pad attached.
    let all = triton::slots(false);
    let live = triton::slots(true);
    assert!(live.len() <= all.len(), "a live slot is one of the slots");
    for pad in &all {
        assert!(triton::owns(pad), "{} is not ours", pad.path.display());
        assert!(!pad.visible, "nothing else can see a hidraw pad");
    }
    // Two slots of one receiver must be distinguishable, or assignment cannot tell them apart.
    let mut uniqs: Vec<&String> = all.iter().map(|pad| &pad.uniq).collect();
    uniqs.sort();
    uniqs.dedup();
    assert_eq!(uniqs.len(), all.len(), "two slots share a uniq");
    let _ = triton::live_signature();
}

// -- the Source, fed real bytes ------------------------------------------

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use evdev::{AbsoluteAxisCode, EventType, InputEvent, KeyCode};

struct FakeHidraw {
    master: std::fs::File,
    slave: PathBuf,
}

impl FakeHidraw {
    fn open() -> Option<Self> {
        use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
        use rustix::termios::{tcgetattr, tcsetattr, OptionalActions};

        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).ok()?;
        grantpt(&master).ok()?;
        unlockpt(&master).ok()?;
        let name = ptsname(&master, Vec::new()).ok()?;
        let mut attrs = tcgetattr(&master).ok()?;
        // Not an optimisation: a cooked tty line-buffers on \n and can swallow binary data.
        attrs.make_raw();
        tcsetattr(&master, OptionalActions::Now, &attrs).ok()?;
        Some(FakeHidraw {
            master: std::fs::File::from(master),
            slave: PathBuf::from(name.to_string_lossy().into_owned()),
        })
    }

    fn push(&mut self, id: u8, payload: &[u8]) {
        let mut report = vec![id];
        report.extend_from_slice(payload);
        self.master.write_all(&report).expect("write a report");
        std::thread::sleep(Duration::from_millis(2));
    }
}

macro_rules! needs_pty {
    () => {
        match FakeHidraw::open() {
            Some(fake) => fake,
            None => {
                eprintln!("skipping: no usable /dev/ptmx here");
                return;
            }
        }
    };
}

const REPORT_STATE: u8 = 0x42;
const REPORT_STATE_TIMESTAMP: u8 = 0x47;
const REPORT_WIRELESS: u8 = 0x79;
const WIRELESS_DISCONNECT: u8 = 1;
const BIT_A: u32 = 0x0000_0001;
const BIT_B: u32 = 0x0000_0002;

fn fetch(source: &mut triton::Source) -> std::io::Result<Vec<InputEvent>> {
    let mut out = Vec::new();
    source.fetch_events(&mut out)?;
    Ok(out)
}

fn keys(events: &[InputEvent]) -> Vec<(u16, i32)> {
    events
        .iter()
        .filter(|event| event.event_type() == EventType::KEY)
        .map(|event| (event.code(), event.value()))
        .collect()
}

#[test]
fn a_regular_file_is_refused_as_a_hidraw_node() {
    let path = std::env::temp_dir().join("danstick-triton-not-a-device");
    let _ = std::fs::remove_file(&path);
    std::fs::File::create(&path).expect("create a plain file");
    let error = triton::Source::open(&path).expect_err("a file is not a device");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_missing_node_is_an_error_not_a_panic() {
    let missing = PathBuf::from("/nonexistent-danstick-triton/hidraw0");
    assert!(triton::Source::open(&missing).is_err());
}

#[test]
fn nothing_written_yet_is_would_block() {
    let fake = needs_pty!();
    let mut source = triton::Source::open(fake.slave.as_path()).expect("open");
    let error = fetch(&mut source).expect_err("nothing to read");
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    assert!(!source.connected(), "no report has proved a pad is paired");
}

#[test]
fn a_press_becomes_a_key_down_and_a_sync() {
    let mut fake = needs_pty!();
    let mut source = triton::Source::open(fake.slave.as_path()).expect("open");
    fake.push(REPORT_STATE, &state(BIT_A, 0, 0, 0, 0, 0, 0));

    let events = fetch(&mut source).expect("a report arrived");
    assert!(source.connected(), "a state report is proof of pairing");
    assert_eq!(keys(&events), vec![(KeyCode::BTN_SOUTH.code(), 1)]);
    assert_eq!(
        events.last().map(InputEvent::event_type),
        Some(EventType::SYNCHRONIZATION),
        "a frame ends with a sync, or half of it can be read as a state that \
         never happened"
    );
}

#[test]
fn a_press_is_dated_when_it_was_read_and_not_at_the_epoch() {
    let mut fake = needs_pty!();
    let mut source = triton::Source::open(fake.slave.as_path()).expect("open");
    fake.push(REPORT_STATE, &state(BIT_A, 0, 0, 0, 0, 0, 0));

    let events = fetch(&mut source).expect("a report arrived");
    assert!(!events.is_empty());
    for event in &events {
        let age = danstick_input::clone::event_age(event);
        assert!(
            age < 0.1,
            "{event:?} is dated {age} s ago; a hold would be that much shorter"
        );
        assert!(
            event.timestamp() > std::time::UNIX_EPOCH + Duration::from_secs(1),
            "{event:?} is stamped at the epoch"
        );
    }
}

#[test]
fn an_unchanged_report_is_read_but_emits_nothing() {
    // Ok with an empty frame, *not* WouldBlock.
    let mut fake = needs_pty!();
    let mut source = triton::Source::open(fake.slave.as_path()).expect("open");
    fake.push(REPORT_STATE, &state(BIT_A, 0, 0, 0, 0, 0, 0));
    fetch(&mut source).expect("the press");

    fake.push(REPORT_STATE, &state(BIT_A, 0, 0, 0, 0, 0, 0));
    let events = fetch(&mut source).expect("read, not WouldBlock");
    assert!(events.is_empty(), "{events:?}");
}

#[test]
fn releasing_becomes_a_key_up() {
    let mut fake = needs_pty!();
    let mut source = triton::Source::open(fake.slave.as_path()).expect("open");
    fake.push(REPORT_STATE, &state(BIT_A, 0, 0, 0, 0, 0, 0));
    fetch(&mut source).expect("the press");
    assert_eq!(source.held_keys(), vec![KeyCode::BTN_SOUTH.code()]);

    fake.push(REPORT_STATE, &state(0, 0, 0, 0, 0, 0, 0));
    let events = fetch(&mut source).expect("the release");
    assert_eq!(keys(&events), vec![(KeyCode::BTN_SOUTH.code(), 0)]);
    assert!(source.held_keys().is_empty());
}

#[test]
fn a_disconnect_lifts_held_buttons_in_the_same_frame() {
    // A version that queued these releases for later would still pass every other test.
    let mut fake = needs_pty!();
    let mut source = triton::Source::open(fake.slave.as_path()).expect("open");
    fake.push(REPORT_STATE, &state(BIT_A | BIT_B, 0, 0, 0, 0, 0, 0));
    fetch(&mut source).expect("the press");
    assert!(source.connected());

    fake.push(REPORT_WIRELESS, &[WIRELESS_DISCONNECT]);
    let events = fetch(&mut source).expect("a disconnect is not an error");
    assert!(!source.connected());
    let ups = keys(&events);
    assert_eq!(ups.len(), 2, "{events:?}");
    assert!(ups.contains(&(KeyCode::BTN_SOUTH.code(), 0)));
    assert!(ups.contains(&(KeyCode::BTN_EAST.code(), 0)));
    assert!(source.held_keys().is_empty());
}

#[test]
fn only_the_hat_axis_that_moved_is_reported() {
    const UP: u32 = 0x0000_2000;
    const RIGHT: u32 = 0x0000_0800;
    let mut fake = needs_pty!();
    let mut source = triton::Source::open(fake.slave.as_path()).expect("open");

    fake.push(REPORT_STATE, &state(0, 0, 0, 0, 0, 0, 0));
    fetch(&mut source).expect("the resting frame");

    fake.push(REPORT_STATE, &state(UP | RIGHT, 0, 0, 0, 0, 0, 0));
    let first = fetch(&mut source).expect("a diagonal");
    let moved: Vec<u16> = first
        .iter()
        .filter(|event| event.event_type() == EventType::ABSOLUTE)
        .map(InputEvent::code)
        .collect();
    assert_eq!(moved.len(), 2, "a diagonal moves both axes: {moved:?}");

    fake.push(REPORT_STATE, &state(RIGHT, 0, 0, 0, 0, 0, 0));
    let second = fetch(&mut source).expect("letting go of up");
    let moved: Vec<(u16, i32)> = second
        .iter()
        .filter(|event| event.event_type() == EventType::ABSOLUTE)
        .map(|event| (event.code(), event.value()))
        .collect();
    assert_eq!(moved, vec![(AbsoluteAxisCode::ABS_HAT0Y.0, 0)]);
}

#[test]
fn an_unknown_report_id_is_read_and_ignored() {
    let mut fake = needs_pty!();
    let mut source = triton::Source::open(fake.slave.as_path()).expect("open");
    fake.push(0x99, &[1, 2, 3, 4]);
    let events = fetch(&mut source).expect("read, and ignored");
    assert!(events.is_empty(), "{events:?}");
}

#[test]
fn a_state_report_too_short_to_decode_does_not_panic() {
    let mut fake = needs_pty!();
    let mut source = triton::Source::open(fake.slave.as_path()).expect("open");
    fake.push(REPORT_STATE, &[0u8; 5]);
    let events = fetch(&mut source).expect("read without panicking");
    assert!(events.is_empty(), "{events:?}");
}

#[test]
fn capabilities_never_offer_a_zero_width_axis() {
    let fake = needs_pty!();
    let source = triton::Source::open(fake.slave.as_path()).expect("open");
    let (keys, axes) = source.capabilities();
    assert!(!keys.is_empty());
    assert_eq!(axes.len(), 8, "{axes:?}");
    for (code, info) in &axes {
        assert!(info.maximum() > info.minimum(), "axis {code}: {info:?}");
    }
}

#[test]
fn a_press_on_a_puck_claims_a_seat() {
    use danstick_core::assign::{Assigner, HOLD_SECONDS};

    let mut fake = needs_pty!();
    let mut source = triton::Source::open(&fake.slave).expect("open the pty as a source");

    // Nothing held: the resting report must claim nothing, or an unattended pad claims a seat.
    fake.push(REPORT_STATE, &state(0, 0, 0, 0, 0, 0, 0));
    let mut assigner = Assigner::default();
    let mut now = 0.0;
    for event in fetch(&mut source).expect("read") {
        assigner.feed(0, event.event_type().0, event.code(), event.value(), now);
    }
    now += HOLD_SECONDS * 2.0;
    assert!(
        assigner.tick(now).claimed.is_empty(),
        "an untouched pad claimed a seat"
    );

    fake.push(REPORT_STATE, &state(BIT_A, 0, 0, 0, 0, 0, 0));
    let pressed = fetch(&mut source).expect("read");
    assert!(
        pressed
            .iter()
            .any(|event| event.code() == KeyCode::BTN_SOUTH.0 && event.value() == 1),
        "A did not decode to a press: {:?}",
        keys(&pressed)
    );
    for event in pressed {
        assigner.feed(0, event.event_type().0, event.code(), event.value(), now);
    }
    // Not yet: a tap must not claim a seat.
    assert!(assigner.tick(now + HOLD_SECONDS / 2.0).claimed.is_empty());

    let claimed = assigner.tick(now + HOLD_SECONDS * 1.5).claimed;
    assert_eq!(claimed.len(), 1, "holding A claimed no seat");
    assert_eq!(claimed[0].player, 1);
    assert_eq!(claimed[0].button, KeyCode::BTN_SOUTH.0);
}

fn state_imu(accel: [i16; 3], gyro: [i16; 3], tick: u32, wide: bool) -> Vec<u8> {
    let mut out = state(0, 0, 0, 0, 0, 0, 0);
    if wide {
        out[29..33].copy_from_slice(&tick.to_le_bytes());
    } else {
        out[31..33].copy_from_slice(&(tick as u16).to_le_bytes());
    }
    for (index, value) in accel.iter().chain(gyro.iter()).enumerate() {
        let at = 33 + index * 2;
        out[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }
    out
}

#[test]
fn the_two_report_shapes_put_the_imu_on_the_same_byte() {
    let common = 1 + 4 + 2 + 2 + 2 * 4; // seq, buttons, triggers, sticks
    let pads = (2 + 2 + 2) * 2; // x, y, pressure, twice
    let no_quat = common + pads + 4; // uint32_t imu timestamp
    let timestamped = common + 2 + pads + 2; // trackpad timestamp, uint16_t imu
    assert_eq!(no_quat, 33);
    assert_eq!(timestamped, 33);
}

#[test]
fn a_gyro_at_half_scale_is_a_thousand_degrees_a_second() {
    let payload = state_imu([0; 3], [16384, 0, 0], 0, true);
    let motion = triton::decode_motion(&payload, true).expect("an IMU block");
    assert!((motion.gyro[0] - 1000.0).abs() < 0.1, "{:?}", motion.gyro);
    assert_eq!(motion.gyro[1], 0.0);
    assert_eq!(motion.gyro[2], 0.0);
}

#[test]
fn the_controllers_own_axes_land_where_dsu_expects_them() {
    let flat = state_imu([0, 0, 16384], [0; 3], 0, true);
    let motion = triton::decode_motion(&flat, true).expect("an IMU block");
    assert!((motion.accel[1] + 1.0).abs() < 0.01, "{:?}", motion.accel);
    let turning = state_imu([0; 3], [0, 16384, 0], 0, true);
    let motion = triton::decode_motion(&turning, true).expect("an IMU block");
    assert!((motion.gyro[2] - 1000.0).abs() < 0.1, "{:?}", motion.gyro);
    let turning = state_imu([0; 3], [0, 0, 16384], 0, true);
    let motion = triton::decode_motion(&turning, true).expect("an IMU block");
    assert!((motion.gyro[1] + 1000.0).abs() < 0.1, "{:?}", motion.gyro);
}

#[test]
fn the_short_timestamp_counts_in_thirty_two_microsecond_steps() {
    let payload = state_imu([0; 3], [0; 3], 100, false);
    let motion = triton::decode_motion(&payload, false).expect("an IMU block");
    assert_eq!(motion.timestamp_us, 3200);
}

#[test]
fn a_report_too_short_for_an_imu_block_is_not_one() {
    assert!(triton::decode_motion(&[0u8; 44], true).is_none());
    assert!(triton::decode_motion(&[], true).is_none());
    assert!(triton::decode_motion(&[0u8; 45], true).is_some());
}

#[test]
fn the_published_clock_only_goes_forwards_across_a_wrap() {
    // The short counter wraps every 2.1 seconds.
    let mut fake = needs_pty!();
    let mut source = triton::Source::open(fake.slave.as_path()).expect("open");
    assert_eq!(source.motion(), None, "nothing read yet");

    fake.push(
        REPORT_STATE_TIMESTAMP,
        &state_imu([0; 3], [0; 3], 65_000, false),
    );
    let _ = fetch(&mut source);
    let first = source.motion().expect("a sample").timestamp_us;

    // 65_000 -> 1_000 is a wrap, not a jump backwards of two seconds.
    fake.push(
        REPORT_STATE_TIMESTAMP,
        &state_imu([0; 3], [1, 0, 0], 1_000, false),
    );
    let _ = fetch(&mut source);
    let second = source.motion().expect("a second sample").timestamp_us;
    assert!(second > first, "{second} came after {first}");
    assert_eq!(second - first, (65_536 - 65_000 + 1_000) * 32);
}

/// SDL3 4cca338 `steam/controller_structs.h`, `#pragma pack(1)`: `OutputReportMsg` with
/// `MsgHapticRumble { uint8 type; uint16 intensity; { uint16 speed; int8 gain; } left, right; }`,
/// filled as `HIDAPI_DriverSteamTriton_RumbleJoystick` fills it.
fn sdl_triton_rumble(low: u16, high: u16) -> Vec<u8> {
    let mut msg = vec![0x80]; // ID_OUT_REPORT_HAPTIC_RUMBLE
    msg.push(0); // type
    msg.extend_from_slice(&0u16.to_le_bytes()); // intensity
    msg.extend_from_slice(&low.to_le_bytes()); // left.speed
    msg.push(0); // left.gain
    msg.extend_from_slice(&high.to_le_bytes()); // right.speed
    msg.push(0); // right.gain
    assert_eq!(msg.len(), 10, "HID_RUMBLE_OUTPUT_REPORT_BYTES");
    msg
}

#[test]
fn the_rumble_report_is_sdls_byte_for_byte() {
    for (low, high) in [(0, 0), (0xC000, 0x4000), (0xFFFF, 1), (0x1234, 0xABCD)] {
        assert_eq!(
            triton::rumble_report(low, high).to_vec(),
            sdl_triton_rumble(low, high),
            "{low:#x} {high:#x}"
        );
    }
    assert_eq!(
        triton::RUMBLE_RESEND_MS,
        40,
        "TRITON_RUMBLE_RESEND_INTERVAL_MS"
    );
}

/// danstick#62: GTA's engine rumble, a new level every millisecond, lagged the Puck's input.
/// Rumble must cost the read loop nothing it can feel, and reach the pad coalesced.
#[test]
fn continuous_rumble_neither_delays_a_press_nor_floods_the_pad() {
    use std::io::Read;
    let mut fake = needs_pty!();
    let mut source = triton::Source::open(fake.slave.as_path()).expect("open");
    rustix::fs::fcntl_setfl(&fake.master, rustix::fs::OFlags::NONBLOCK).expect("nonblock");
    let frame = Duration::from_millis(16);
    let start = std::time::Instant::now();
    let mut last = 0u16;
    for tick in 1..=300u64 {
        last = (tick as u16).wrapping_mul(211) | 1;
        source.rumble.upload(1, rumble_at(last));
        source.rumble.play(1, 1, tick);
        let pressed = tick % 2 == 1;
        let sent = std::time::Instant::now();
        source.send_rumble(tick).expect("rumble");
        fake.master
            .write_all(&{
                let mut report = vec![REPORT_STATE];
                report.extend_from_slice(&state(if pressed { BIT_A } else { 0 }, 0, 0, 0, 0, 0, 0));
                report
            })
            .expect("a press");
        let seen = loop {
            let events = fetch(&mut source).expect("fetch");
            if keys(&events).iter().any(|&(code, value)| {
                code == KeyCode::BTN_SOUTH.code() && value == i32::from(pressed)
            }) {
                break sent.elapsed();
            }
            assert!(
                sent.elapsed() < Duration::from_secs(1),
                "press {tick} never reached the clone"
            );
        };
        assert!(
            seen < frame,
            "press {tick} took {seen:?} with rumble running"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let elapsed = start.elapsed();
    drop(source);
    let mut written = Vec::new();
    let _ = fake.master.read_to_end(&mut written);
    let reports: Vec<&[u8]> = written.chunks(10).filter(|r| r[0] == 0x80).collect();
    let cap = (elapsed.as_millis() / triton::RUMBLE_GAP.as_millis()) as usize + 2;
    assert!(
        reports.len() <= cap,
        "{} rumble writes in {elapsed:?}, cap {cap}",
        reports.len()
    );
    assert_eq!(
        reports.last().map(|r| r.to_vec()),
        Some(triton::rumble_report(last, last).to_vec()),
        "the newest level reached the pad"
    );
}

fn rumble_at(level: u16) -> danstick_core::rumble::Rumble {
    danstick_core::rumble::Rumble {
        strong: level,
        weak: level,
        length_ms: 0,
        ..Default::default()
    }
}

/// A's edges through a Puck's read loop in ms, with or without a rumble level every ms.
fn puck_press_latencies(storm: bool) -> Option<(Vec<f64>, u64)> {
    let mut fake = FakeHidraw::open()?;
    let mut source = triton::Source::open(fake.slave.as_path()).expect("open");
    let mut latencies = Vec::new();
    for tick in 1..=300u64 {
        if storm {
            source
                .rumble
                .upload(1, rumble_at((tick as u16).wrapping_mul(211) | 1));
            source.rumble.play(1, 1, tick);
        }
        let pressed = tick % 2 == 1;
        let sent = std::time::Instant::now();
        source.send_rumble(tick).expect("rumble");
        let mut report = vec![REPORT_STATE];
        report.extend_from_slice(&state(if pressed { BIT_A } else { 0 }, 0, 0, 0, 0, 0, 0));
        fake.master.write_all(&report).expect("a press");
        loop {
            let events = fetch(&mut source).unwrap_or_default();
            if keys(&events).iter().any(|&(code, value)| {
                code == KeyCode::BTN_SOUTH.code() && value == i32::from(pressed)
            }) {
                latencies.push(sent.elapsed().as_secs_f64() * 1000.0);
                break;
            }
            assert!(
                sent.elapsed() < Duration::from_secs(1),
                "press {tick} was lost"
            );
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    latencies.sort_by(f64::total_cmp);
    Some((latencies, source.output_replaced()))
}

/// danstick#64, test 1: a rumble storm costs a Puck's press under a millisecond, and is counted.
#[test]
fn a_rumble_storm_costs_a_press_under_a_millisecond_and_every_level_replaced_is_counted() {
    let Some((quiet, _)) = puck_press_latencies(false) else {
        eprintln!("skipping: no usable /dev/ptmx here");
        return;
    };
    let (storm, replaced) = puck_press_latencies(true).expect("a second pty");
    let at =
        |sorted: &[f64], fraction: f64| sorted[((sorted.len() - 1) as f64 * fraction) as usize];
    eprintln!(
        "RUMBLE STORM hidraw quiet p50={:.3} p95={:.3} | storm p50={:.3} p95={:.3} max={:.3} | {replaced} levels replaced",
        at(&quiet, 0.5),
        at(&quiet, 0.95),
        at(&storm, 0.5),
        at(&storm, 0.95),
        at(&storm, 1.0),
    );
    assert_eq!(storm.len(), 300, "a press was lost");
    assert!(at(&storm, 0.5) < at(&quiet, 0.5) + 1.0);
    assert!(at(&storm, 0.95) < at(&quiet, 0.95) + 1.0);
    assert!(replaced > 200, "{replaced} of 300 levels replaced");
}

// -- the Source against the decode it had before it was made cheap ----------

/// The Source's decode as it was before: a map insert for every button and axis of a report.
#[derive(Default)]
struct OldDecode {
    buttons: std::collections::BTreeMap<u16, i32>,
    axes: std::collections::BTreeMap<u16, i32>,
    hat: (i32, i32),
    connected: bool,
}

/// The report's bit for each key, in the order the Source reports them.
const OLD_BUTTONS: [(u32, KeyCode); 20] = [
    (0x0000_0001, KeyCode::BTN_SOUTH),
    (0x0000_0002, KeyCode::BTN_EAST),
    (0x0000_0004, KeyCode::BTN_WEST),
    (0x0000_0008, KeyCode::BTN_NORTH),
    (0x0008_0000, KeyCode::BTN_TL),
    (0x0000_0200, KeyCode::BTN_TR),
    (0x0800_0000, KeyCode::BTN_TL2),
    (0x0080_0000, KeyCode::BTN_TR2),
    (0x0000_4000, KeyCode::BTN_SELECT),
    (0x0000_0040, KeyCode::BTN_START),
    (0x0001_0000, KeyCode::BTN_MODE),
    (0x0000_8000, KeyCode::BTN_THUMBL),
    (0x0000_0020, KeyCode::BTN_THUMBR),
    (0x0002_0000, KeyCode::BTN_TRIGGER_HAPPY1),
    (0x0000_0080, KeyCode::BTN_TRIGGER_HAPPY2),
    (0x0004_0000, KeyCode::BTN_TRIGGER_HAPPY3),
    (0x0000_0100, KeyCode::BTN_TRIGGER_HAPPY4),
    (0x0000_0010, KeyCode::BTN_TRIGGER_HAPPY5),
    (0x0400_0000, KeyCode::BTN_TRIGGER_HAPPY6),
    (0x0040_0000, KeyCode::BTN_TRIGGER_HAPPY7),
];

impl OldDecode {
    /// One wake: every report read, then a sync if anything came of them.
    fn fetch(&mut self, reports: &[Vec<u8>]) -> Vec<(u16, u16, i32)> {
        let mut out = Vec::new();
        for report in reports {
            self.consume(report, &mut out);
        }
        if !out.is_empty() {
            out.push((EventType::SYNCHRONIZATION.0, 0, 0));
        }
        out
    }

    fn consume(&mut self, report: &[u8], out: &mut Vec<(u16, u16, i32)>) {
        let Some((&id, payload)) = report.split_first() else {
            return;
        };
        if [0x42, 0x45, 0x47].contains(&id) {
            if !self.connected {
                self.note_connected(true, out);
            }
            self.decode(payload, out);
        } else if (id == 0x79 || id == 0x46) && !payload.is_empty() {
            self.note_connected(payload[0] == 2, out);
        }
    }

    fn note_connected(&mut self, connected: bool, out: &mut Vec<(u16, u16, i32)>) {
        if connected == self.connected {
            return;
        }
        self.connected = connected;
        if connected {
            return;
        }
        for (&code, &value) in &self.buttons {
            if value != 0 {
                out.push((EventType::KEY.0, code, 0));
            }
        }
        self.buttons.clear();
    }

    fn decode(&mut self, payload: &[u8], out: &mut Vec<(u16, u16, i32)>) {
        let Some(state) = triton::decode_state(payload) else {
            return;
        };
        for &(bit, key) in &OLD_BUTTONS {
            let value = i32::from(state.buttons & bit != 0);
            let previous = self.buttons.insert(key.code(), value).unwrap_or(0);
            if previous != value {
                out.push((EventType::KEY.0, key.code(), value));
            }
        }
        let hat = triton::hat_for(state.buttons);
        if hat != self.hat {
            if hat.0 != self.hat.0 {
                out.push((EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_HAT0X.0, hat.0));
            }
            if hat.1 != self.hat.1 {
                out.push((EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_HAT0Y.0, hat.1));
            }
            self.hat = hat;
        }
        let readings = [
            (AbsoluteAxisCode::ABS_X, i32::from(state.left_x)),
            (AbsoluteAxisCode::ABS_Y, -i32::from(state.left_y)),
            (AbsoluteAxisCode::ABS_RX, i32::from(state.right_x)),
            (AbsoluteAxisCode::ABS_RY, -i32::from(state.right_y)),
            (AbsoluteAxisCode::ABS_Z, i32::from(state.trigger_left)),
            (AbsoluteAxisCode::ABS_RZ, i32::from(state.trigger_right)),
        ];
        for (axis, reading) in readings {
            let value = reading.clamp(-32768, 32767);
            if self.axes.insert(axis.0, value) != Some(value) {
                out.push((EventType::ABSOLUTE.0, axis.0, value));
            }
        }
    }

    fn held_keys(&self) -> Vec<u16> {
        self.buttons
            .iter()
            .filter(|(_, &value)| value != 0)
            .map(|(&code, _)| code)
            .collect()
    }
}

struct Xorshift(u64);

impl Xorshift {
    fn draw(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.draw() % limit
    }
}

/// What a pad might send next: mostly state near the last one, now and then anything at all.
fn random_report(rng: &mut Xorshift, buttons: &mut u32, sticks: &mut [i16; 6]) -> Vec<u8> {
    let mut report = match rng.below(40) {
        0 => vec![REPORT_WIRELESS, [1, 2, 2, 0, 7][rng.below(5) as usize]],
        1 => vec![0x46, [1, 2, 2][rng.below(3) as usize]],
        2 => vec![[0x00, 0x01, 0x43, 0x79, 0xFF][rng.below(5) as usize]],
        3 => {
            let mut short = vec![REPORT_STATE];
            short.extend_from_slice(&state(*buttons, 1, 2, 3, 4, 5, 6)[..rng.below(17) as usize]);
            return short;
        }
        _ => {
            match rng.below(8) {
                0 => *buttons = rng.draw() as u32,
                1 => *buttons = 0,
                2..=5 => *buttons ^= 1 << rng.below(32),
                _ => {}
            }
            for stick in sticks.iter_mut() {
                match rng.below(12) {
                    0 => *stick = i16::MIN,
                    1 => *stick = i16::MAX,
                    2 => *stick = 0,
                    3..=6 => *stick = rng.draw() as i16,
                    _ => {}
                }
            }
            let [tl, tr, lx, ly, rx, ry] = *sticks;
            let id = [REPORT_STATE, 0x45, REPORT_STATE_TIMESTAMP][rng.below(3) as usize];
            let mut report = vec![id];
            report.extend_from_slice(&state(*buttons, tl, tr, lx, ly, rx, ry));
            report
        }
    };
    // Whole 64-byte reports, as hidraw hands them over: several can then wait for one read.
    report.resize(64, 0);
    report
}

#[test]
fn random_report_streams_decode_to_the_events_the_map_decode_gave() {
    let mut fake = needs_pty!();
    let mut source = triton::Source::open(fake.slave.as_path()).expect("open");
    let unread = rustix::fs::open(
        fake.slave.as_path(),
        rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NOCTTY | rustix::fs::OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    )
    .expect("the node again, to see what waits in it");
    let mut old = OldDecode::default();
    for seed in 1..=6u64 {
        let mut rng = Xorshift(0x9E37_79B9_7F4A_7C15 ^ seed);
        let (mut buttons, mut sticks) = (0u32, [0i16; 6]);
        for wake in 0..400 {
            let mut reports = Vec::new();
            for _ in 0..1 + rng.below(6) {
                let report = random_report(&mut rng, &mut buttons, &mut sticks);
                let whole = report.len() == 64;
                reports.push(report);
                if !whole {
                    // A short report is read with whatever follows it: it goes alone.
                    break;
                }
            }
            if reports.len() > 1 && reports.last().is_some_and(|last| last.len() != 64) {
                reports.pop();
            }
            let bytes: usize = reports.iter().map(Vec::len).sum();
            for report in &reports {
                fake.master.write_all(report).expect("write a report");
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while (rustix::io::ioctl_fionread(&unread).expect("FIONREAD") as usize) < bytes {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the pty kept the reports"
                );
                std::thread::sleep(Duration::from_micros(200));
            }
            let expected = old.fetch(&reports);
            let got: Vec<(u16, u16, i32)> = fetch(&mut source)
                .expect("a wake with reports in it")
                .iter()
                .map(|event| (event.event_type().0, event.code(), event.value()))
                .collect();
            assert_eq!(got, expected, "seed {seed}, wake {wake}: {reports:02x?}");
            assert_eq!(
                source.held_keys(),
                old.held_keys(),
                "seed {seed}, wake {wake}"
            );
            assert_eq!(
                source.connected(),
                old.connected,
                "seed {seed}, wake {wake}"
            );
        }
    }
}
