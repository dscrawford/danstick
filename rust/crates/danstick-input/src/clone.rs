//! Clone a physical pad as `danstick Player N` with unique identity per port.

use std::collections::BTreeMap;
use std::ffi::CString;

use danstick_core::calibration::{AxisCalibration, Declared};
use danstick_core::dsupad;
use danstick_core::emit::version_for;
use danstick_core::flood;
use danstick_core::profile::Mapping;
use danstick_core::rumble::{self, Feedback};
use danstick_core::sdl::AxisSpan;
use danstick_core::tuning::{Debouncer, Tuning};
use danstick_core::twins::Twins;
use danstick_core::xbox;
use evdev::uinput::{VirtualDevice, VirtualDeviceBuilder};
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, Device, EventType, FFEffectCode,
    FFEffectData, InputEvent, InputId, KeyCode, UInputEvent, UinputAbsSetup,
};
use log::{info, warn};

use crate::deck;
use crate::motion;
#[cfg(feature = "bench")]
pub use crate::output::Sink;
pub use crate::output::{Erase, Output, Upload};
use crate::pad::{self, Pad, VIRTUAL_PHYS_PREFIX};
use crate::triton;

/// pid.codes, the open-source vendor id: a real vendor's would impersonate their hardware.
pub const DANSTICK_VID: u16 = 0x1209;
pub const DANSTICK_PID: u16 = 0x0001;
pub use danstick_core::emit::DANSTICK_VERSION;
const BUS_VIRTUAL: u16 = 0x06;

pub const ENV_IDENTITY: &str = "DANSTICK_PAD_IDENTITY";
pub const ENV_ONLY_VIRTUAL: &str = "DANSTICK_ONLY_VIRTUAL";

pub const VIRTUAL_PREFIX: &str = "danstick Player ";

pub fn virtual_name(player: u32) -> String {
    format!("{VIRTUAL_PREFIX}{player}")
}

pub fn virtual_phys(player: u32) -> String {
    format!("{VIRTUAL_PHYS_PREFIX}p{player}")
}

/// Mirror: keep source's bus/ids; Danstick: use 1209:0001 on BUS_VIRTUAL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityMode {
    Mirror,
    Danstick,
    /// A wired Xbox 360 pad, layout and all: what every SDL maps out of the box.
    Xbox360,
    /// The 360 pad with the player in its version, so every clone has its own GUID.
    Xbox360Numbered,
}

impl IdentityMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            IdentityMode::Mirror => "mirror",
            IdentityMode::Danstick => "danstick",
            IdentityMode::Xbox360 => "xbox360",
            IdentityMode::Xbox360Numbered => "xbox360-numbered",
        }
    }

    /// Whether every clone wears the 360 layout, known before any pad is behind it.
    pub const fn is_xbox_layout(self) -> bool {
        matches!(self, IdentityMode::Xbox360 | IdentityMode::Xbox360Numbered)
    }

    /// The identity a player's clone wears under a 360 layout; `None` when it
    /// depends on the pad behind it.
    pub fn xbox_identity(self, player: u32) -> Option<Identity> {
        match self {
            IdentityMode::Xbox360 => Some(Identity::XBOX360),
            IdentityMode::Xbox360Numbered => Some(Identity {
                version: version_for(player),
                ..Identity::XBOX360
            }),
            IdentityMode::Mirror | IdentityMode::Danstick => None,
        }
    }

    /// The mode a name asks for, or `None` for a name that is none of them.
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_lowercase().as_str() {
            "mirror" => Some(IdentityMode::Mirror),
            "danstick" => Some(IdentityMode::Danstick),
            "xbox360" => Some(IdentityMode::Xbox360),
            "xbox360-numbered" => Some(IdentityMode::Xbox360Numbered),
            _ => None,
        }
    }

    /// Read once at startup, so two clones in one session cannot get different answers.
    pub fn from_env() -> Self {
        let named = IdentityMode::parse(&std::env::var(ENV_IDENTITY).unwrap_or_default());
        let mode = match named {
            Some(mode) => mode,
            None if std::env::var(ENV_ONLY_VIRTUAL).as_deref() == Ok("1") => IdentityMode::Danstick,
            None => IdentityMode::Mirror,
        };
        let (slots, _) = danstick_core::slots::Policy::from_env(|name| std::env::var(name).ok());
        mode.for_slots(slots.mode)
    }

    /// The identity `self` becomes under `slots`: a fixed slot exists before its
    /// pad, so only a 360 layout can be published for it.
    pub fn for_slots(self, slots: danstick_core::slots::Mode) -> Self {
        if slots == danstick_core::slots::Mode::Fixed && !self.is_xbox_layout() {
            IdentityMode::Xbox360Numbered
        } else {
            self
        }
    }
}

/// Four fields for SDL GUID; bus field decides match in SDL database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pub vendor: u16,
    pub product: u16,
    pub bustype: u16,
    pub version: u16,
}

impl Identity {
    pub const DANSTICK: Identity = Identity {
        vendor: DANSTICK_VID,
        product: DANSTICK_PID,
        bustype: BUS_VIRTUAL,
        version: DANSTICK_VERSION,
    };

    /// The wired 360 pad's, version and all: SDL's GUID carries the version, and the database
    /// entry is for 0x0110; the player lives in phys instead.
    pub const XBOX360: Identity = Identity {
        vendor: xbox::VENDOR,
        product: xbox::PRODUCT,
        bustype: xbox::BUS_USB,
        version: xbox::VERSION,
    };

    pub fn for_source(mode: IdentityMode, source: &Device, player: u32) -> Identity {
        if let Some(identity) = mode.xbox_identity(player) {
            return identity;
        }
        let version = version_for(player);
        match mode {
            IdentityMode::Xbox360 | IdentityMode::Xbox360Numbered => Identity::XBOX360,
            IdentityMode::Danstick => Identity {
                version,
                ..Identity::DANSTICK
            },
            IdentityMode::Mirror => {
                let id = source.input_id();
                Identity {
                    vendor: id.vendor(),
                    product: id.product(),
                    bustype: id.bus_type().0,
                    version,
                }
            }
        }
    }
}

/// Past this an event's stamp is not believed: the wall clock stepped.
const MAX_EVENT_AGE: f64 = 2.0;

/// How long ago the kernel saw `event`, or 0 when its stamp cannot be right.
pub fn event_age(event: &evdev::InputEvent) -> f64 {
    age_of(event.timestamp(), std::time::SystemTime::now())
}

/// Seconds from `stamp` to `now`; a stamp in the future or past the cap is not believed.
pub fn age_of(stamp: std::time::SystemTime, now: std::time::SystemTime) -> f64 {
    now.duration_since(stamp)
        .ok()
        .map(|age| age.as_secs_f64())
        .filter(|age| *age <= MAX_EVENT_AGE)
        .unwrap_or(0.0)
}

/// Event types that flow controller -> host; EV_FF travels the other way.
#[inline]
pub fn forwarded(kind: EventType) -> bool {
    matches!(
        kind,
        EventType::KEY
            | EventType::ABSOLUTE
            | EventType::RELATIVE
            | EventType::MISC
            | EventType::SYNCHRONIZATION
    )
}

/// A decoded source's keys, and its axes with their ranges.
pub type Declares = (Vec<u16>, Vec<(u16, AbsInfo)>);

/// Event source: evdev node, Triton (Steam Controller), or a Steam Deck's hidraw.
#[derive(Debug)]
pub enum Source {
    Evdev(Box<Device>),
    Triton(Box<triton::Source>),
    Deck(Box<deck::Source>),
}

fn declared(info: &AbsInfo) -> Declared {
    Declared {
        minimum: info.minimum(),
        maximum: info.maximum(),
        value: info.value(),
        flat: info.flat(),
    }
}

fn span(info: &AbsInfo) -> AxisSpan {
    AxisSpan::new(info.minimum(), info.maximum(), info.value())
}

fn key_ups(codes: impl IntoIterator<Item = u16>) -> Vec<InputEvent> {
    codes
        .into_iter()
        .map(|code| InputEvent::new(EventType::KEY.0, code, 0))
        .collect()
}

impl Source {
    pub fn fetch_events(&mut self, out: &mut Vec<InputEvent>) -> std::io::Result<()> {
        match self {
            Source::Evdev(device) => {
                out.extend(device.fetch_events()?);
                Ok(())
            }
            Source::Triton(source) => source.fetch_events(out),
            Source::Deck(source) => source.fetch_events(out),
        }
    }

    pub fn motion(&self) -> Option<danstick_core::motion::Motion> {
        match self {
            Source::Evdev(_) | Source::Deck(_) => None,
            Source::Triton(source) => source.motion(),
        }
    }

    pub fn ungrab(&mut self) {
        if let Source::Evdev(device) = self {
            let _ = device.ungrab();
        }
    }

    pub fn grab(&mut self) -> std::io::Result<()> {
        match self {
            Source::Evdev(device) => device.grab(),
            Source::Triton(_) | Source::Deck(_) => Ok(()),
        }
    }

    pub fn held_keys(&self) -> Vec<u16> {
        match self {
            Source::Evdev(device) => device
                .get_key_state()
                .map(|keys| keys.iter().map(|key| key.code()).collect())
                .unwrap_or_default(),
            Source::Triton(source) => source.held_keys(),
            Source::Deck(source) => source.held_keys(),
        }
    }

    /// Hand over every motion sample read since the last call, oldest first.
    pub fn drain_motion(&mut self, mut each: impl FnMut(danstick_core::motion::Motion)) {
        if let Source::Triton(source) = self {
            source.take_motion().for_each(&mut each);
        }
    }

    /// Rumble levels a newer one replaced before a driven source's pad was written.
    pub fn output_replaced(&self) -> u64 {
        match self {
            Source::Evdev(_) => 0,
            Source::Triton(source) => source.output_replaced(),
            Source::Deck(source) => source.output_replaced(),
        }
    }

    /// The force feedback this source takes, or `None` for a pad that cannot rumble.
    pub fn feedback(&self) -> Option<Feedback> {
        match self {
            Source::Evdev(device) => feedback_of(device),
            Source::Triton(_) | Source::Deck(_) => Some(Feedback::memless()),
        }
    }

    /// The rumble player of a source danstick drives itself; the kernel plays an evdev pad's.
    pub fn driven_rumble(&mut self) -> Option<&mut rumble::Player> {
        match self {
            Source::Evdev(_) => None,
            Source::Triton(source) => Some(&mut source.rumble),
            Source::Deck(source) => Some(&mut source.rumble),
        }
    }

    /// Send a driven source's motors what its player wants at `now_ms`.
    pub fn send_rumble(&mut self, now_ms: u64) -> std::io::Result<()> {
        match self {
            Source::Evdev(_) => Ok(()),
            Source::Triton(source) => source.send_rumble(now_ms),
            Source::Deck(source) => source.send_rumble(now_ms),
        }
    }

    pub fn capabilities(&self) -> (Vec<u16>, Vec<u16>) {
        match self {
            Source::Evdev(device) => capabilities(device),
            Source::Triton(source) => {
                let (keys, axes) = source.capabilities();
                (keys, axes.into_iter().map(|(code, _)| code).collect())
            }
            Source::Deck(source) => {
                let (keys, axes) = source.capabilities();
                (keys, axes.into_iter().map(|(code, _)| code).collect())
            }
        }
    }

    pub fn axis_spans(&self) -> BTreeMap<u16, AxisSpan> {
        match self {
            Source::Evdev(device) => axis_spans(device),
            Source::Triton(source) => source
                .capabilities()
                .1
                .into_iter()
                .map(|(code, info)| (code, span(&info)))
                .collect(),
            Source::Deck(source) => source
                .capabilities()
                .1
                .into_iter()
                .map(|(code, info)| (code, span(&info)))
                .collect(),
        }
    }

    pub fn declared_axes(&self) -> BTreeMap<u16, Declared> {
        match self {
            Source::Evdev(device) => device
                .get_absinfo()
                .map(|axes| axes.map(|(code, info)| (code.0, declared(&info))).collect())
                .unwrap_or_default(),
            Source::Triton(source) => source
                .capabilities()
                .1
                .into_iter()
                .map(|(code, info)| (code, declared(&info)))
                .collect(),
            Source::Deck(source) => source
                .capabilities()
                .1
                .into_iter()
                .map(|(code, info)| (code, declared(&info)))
                .collect(),
        }
    }

    pub fn set_nonblocking(&mut self, nonblocking: bool) -> std::io::Result<()> {
        match self {
            Source::Evdev(device) => device.set_nonblocking(nonblocking),
            Source::Triton(_) | Source::Deck(_) => Ok(()),
        }
    }

    pub fn path(&self) -> String {
        match self {
            Source::Evdev(device) => device.physical_path().unwrap_or_default().to_owned(),
            Source::Triton(source) => source.path().display().to_string(),
            Source::Deck(source) => source.path().display().to_string(),
        }
    }

    /// Which of 0x133 and 0x134 is this pad's X; danstick's own sources are positional.
    pub fn faces(&self) -> danstick_core::standard::Faces {
        match self {
            Source::Evdev(device) => {
                danstick_core::standard::Faces::of_vendor(device.input_id().vendor())
            }
            Source::Triton(_) => danstick_core::standard::Faces::Positional,
            Source::Deck(_) => danstick_core::standard::Faces::of_vendor(deck::VENDOR),
        }
    }

    pub fn physical_guid(&self) -> Option<String> {
        match self {
            Source::Evdev(device) => {
                let id = device.input_id();
                Some(danstick_core::sdl::guid(
                    id.bus_type().0,
                    id.vendor(),
                    id.product(),
                    id.version(),
                    device.name().unwrap_or(""),
                ))
            }
            Source::Triton(_) => None,
            Source::Deck(_) => Some(deck::guid()),
        }
    }

    /// What a source danstick decodes itself declares, axes with their ranges.
    pub fn hid_capabilities(&self) -> Option<Declares> {
        match self {
            Source::Evdev(_) => None,
            Source::Triton(source) => Some(source.capabilities()),
            Source::Deck(source) => Some(source.capabilities()),
        }
    }

    pub fn drain(&mut self) {
        let mut sink = Vec::new();
        let _ = self.set_nonblocking(true);
        while self.fetch_events(&mut sink).is_ok() && !sink.is_empty() {
            sink.clear();
        }
    }
}

impl std::os::fd::AsFd for Source {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        match self {
            Source::Evdev(device) => device.as_fd(),
            Source::Triton(source) => source.as_fd(),
            Source::Deck(source) => source.as_fd(),
        }
    }
}

impl std::os::fd::AsRawFd for Source {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        match self {
            Source::Evdev(device) => device.as_raw_fd(),
            Source::Triton(source) => source.as_raw_fd(),
            Source::Deck(source) => source.as_raw_fd(),
        }
    }
}

/// Open a pad for reading, as the republisher would, without cloning it.
pub fn open_source(pad: &Pad, grab: bool) -> Result<Source, CloneError> {
    let open_error = |error| CloneError::Open(pad.path.display().to_string(), error);
    if triton::owns(pad) {
        let source = triton::Source::open(&pad.path).map_err(open_error)?;
        return Ok(Source::Triton(Box::new(source)));
    }
    if deck::owns(pad) {
        let source = deck::Source::open(&pad.path).map_err(open_error)?;
        return Ok(Source::Deck(Box::new(source)));
    }
    let mut source = Device::open(&pad.path).map_err(open_error)?;
    // The node number is reused as soon as the pad drops out, often by a clone
    // of danstick's own: opened as the pad, it would feed one seat another's input.
    let id = source.input_id();
    let name = source.name().unwrap_or("");
    if !pad::is_same_controller(pad, name, id.vendor(), id.product()) {
        return Err(open_error(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "the node now belongs to {name} ({:04x}:{:04x}), not {}",
                id.vendor(),
                id.product(),
                pad.name
            ),
        )));
    }
    let _ = source.set_nonblocking(true);
    if grab {
        if let Err(error) = source.grab() {
            warn!(
                "could not grab {} ({error}): presses will leak through to other applications",
                pad.event()
            );
        }
    }
    Ok(Source::Evdev(Box::new(source)))
}

/// Physical pad, clone, and event pipeline.
#[derive(Debug)]
pub struct VirtualPad {
    pub player: u32,
    pub pad: Pad,
    pub identity: Identity,
    pub source: Source,
    pub clone: Output,
    pub axes: BTreeMap<u16, AxisCalibration>,
    pub tuning: Tuning,
    pub declared: BTreeMap<u16, Declared>,
    pub debouncer: Debouncer,
    pub tracker: dsupad::Tracker,
    pub sensor: Option<motion::Sensor>,
    pub dropped: u64,
    pub gone: bool,
    /// The game's effects by the clone's id; an evdev source's copies live with `ff_out`.
    effects: BTreeMap<i16, FFEffectData>,
    /// An evdev source's force feedback, on its own thread from the first effect on.
    ff_out: Option<crate::ff_out::Writer>,
    /// What writers this seat has let go of had replaced.
    output_replaced_before: u64,
    /// Sticks and triggers on their way to the clone: one slot each, the newest wins.
    pub positions: flood::Positions,
    /// Motion on its way to a DSU client: what is not sent is summed.
    pub motion_sum: flood::MotionSum,
    /// The republisher's clock at the last rumble sent, for a stop sent without one.
    rumble_clock: u64,
    /// Switched off by the seat's `rumble`: effects are kept and none plays.
    rumble_off: bool,
    forwarded_any: bool,
    /// Under `IdentityMode::Xbox360`: the source's events onto the 360 layout.
    pub translator: Option<xbox::Translator>,
    /// Under the other identities: controls with a second input, unioned onto the first.
    pub twins: Option<Twins>,
    /// The clone's `eventN`, once udev has made it: it is the clone's for as long as it lives.
    node: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum CloneError {
    #[error("opening {0}: {1}")]
    Open(String, #[source] std::io::Error),
    #[error("building a clone for player {0}: {1}")]
    Build(u32, #[source] std::io::Error),
}

/// Grab a pad and publish its clone.
pub fn create(
    pad: &Pad,
    player: u32,
    mode: IdentityMode,
    profile_axes: &BTreeMap<u16, AxisCalibration>,
    tuning: Tuning,
    grab: bool,
    mapping: &Mapping,
) -> Result<VirtualPad, CloneError> {
    create_on(
        pad,
        player,
        mode,
        profile_axes,
        tuning,
        grab,
        mapping,
        &BTreeMap::new(),
        &mut None,
    )
}

/// Like [`create`], but reuses a device [`reserve`] published, to keep its node,
/// and under a 360 identity presses, for each control in `faces`, the one it
/// names instead (a pad kept by label rather than position).
#[allow(clippy::too_many_arguments)]
pub fn create_on(
    pad: &Pad,
    player: u32,
    mode: IdentityMode,
    profile_axes: &BTreeMap<u16, AxisCalibration>,
    tuning: Tuning,
    grab: bool,
    mapping: &Mapping,
    faces: &BTreeMap<danstick_core::Control, danstick_core::Control>,
    reserved: &mut Option<Reserved>,
) -> Result<VirtualPad, CloneError> {
    // Taken only once there is a pad to feed it, or a drop here silences a port a game bound.
    let source = open_source(pad, grab)?;
    let bindings = mapping.resolved();
    let extras = mapping.resolved_extra();
    let mut translator = None;
    let mut twins = None;
    let mut kept = BTreeMap::new();
    let (identity, clone) = if let Some(identity) = mode.xbox_identity(player) {
        let (keys, _) = source.capabilities();
        let mut translating = xbox::Translator::new(
            &keys,
            &source.axis_spans(),
            &bindings,
            &extras,
            source.faces(),
        );
        translating.relabel(faces);
        translator = Some(translating);
        (
            identity,
            match reserved.take() {
                // Reuse it: rebuilding would leave the launch's bound device silent.
                // The game's effects come with it, made on the pad at their next play.
                Some(Reserved { device, effects }) => {
                    kept = effects;
                    Ok(device)
                }
                None => build_clone_from(
                    &xbox::KEYS,
                    &xbox_axes(),
                    player,
                    identity,
                    rumble::for_clone(source.feedback().as_ref(), true).as_ref(),
                )
                .map(Output::Uinput),
            },
        )
    } else {
        if !extras.is_empty() {
            let (keys, _) = source.capabilities();
            twins = Twins::new(&keys, &source.axis_spans(), &bindings, &extras);
        }
        match &source {
            Source::Triton(_) | Source::Deck(_) => {
                let version = version_for(player);
                let identity = match mode {
                    IdentityMode::Danstick => Identity {
                        version,
                        ..Identity::DANSTICK
                    },
                    IdentityMode::Mirror
                    | IdentityMode::Xbox360
                    | IdentityMode::Xbox360Numbered => Identity {
                        vendor: pad.vid,
                        product: pad.pid,
                        bustype: BusType::BUS_USB.0,
                        version,
                    },
                };
                let (keys, axes) = source.hid_capabilities().unwrap_or_default();
                let feedback = rumble::for_clone(source.feedback().as_ref(), false);
                (
                    identity,
                    build_clone_from(&keys, &axes, player, identity, feedback.as_ref())
                        .map(Output::Uinput),
                )
            }
            Source::Evdev(device) => {
                let identity = Identity::for_source(mode, device, player);
                (
                    identity,
                    build_clone(device, player, identity).map(Output::Uinput),
                )
            }
        }
    };
    let clone = clone.map_err(|error| CloneError::Build(player, error))?;

    let mut axes = BTreeMap::new();
    for (code, calibration) in profile_axes {
        if calibration.fits() {
            axes.insert(*code, *calibration);
        } else {
            warn!(
                "player {player}: axis {code}'s calibration cannot be written to an evdev value \
                 (centre {}, range {}..{}); forwarding that axis uncorrected instead",
                calibration.center, calibration.minimum, calibration.maximum
            );
        }
    }

    let declared = source.declared_axes();
    let tracker = tracker_for(&source, &declared);
    let sensor = pad.motion.as_deref().and_then(|path| {
        motion::Sensor::open(path)
            .inspect_err(|error| {
                warn!(
                    "player {player}: motion sensor {} would not open ({error}); \
                 the pad works, its gyro does not",
                    path.display()
                );
            })
            .ok()
    });

    let mut vpad = VirtualPad {
        player,
        pad: pad.clone(),
        identity,
        source,
        clone,
        axes,
        debouncer: Debouncer::new(tuning.debounce_ms),
        tuning,
        declared,
        tracker,
        sensor,
        dropped: 0,
        gone: false,
        effects: kept.into_iter().collect(),
        ff_out: None,
        output_replaced_before: 0,
        positions: flood::Positions::default(),
        motion_sum: flood::MotionSum::default(),
        rumble_clock: 0,
        rumble_off: false,
        forwarded_any: false,
        translator,
        twins,
        node: None,
    };
    vpad.seed_calibrated_axes();

    info!(
        "player {player}: {} -> {} ({}, {:04x}:{:04x} bus {}, {} identity)",
        pad.event(),
        virtual_name(player),
        virtual_name(player),
        identity.vendor,
        identity.product,
        identity.bustype,
        mode.as_str()
    );
    Ok(vpad)
}

/// The DSU picture of a source, ranged by the axes it declares.
fn tracker_for(source: &Source, declared: &BTreeMap<u16, Declared>) -> dsupad::Tracker {
    dsupad::Tracker::new(
        declared
            .iter()
            .map(|(code, declared)| {
                (
                    *code,
                    dsupad::Range::declared(declared.minimum, declared.maximum, declared.value),
                )
            })
            .collect(),
    )
    .with_faces(source.faces())
}

/// Test and bench only: a pad around a source already open and a [`Sink`] for a clone, so the
/// republisher runs where there is no `/dev/uinput`. Nothing is grabbed, calibrated or bound.
#[cfg(feature = "bench")]
pub fn create_on_sink(
    pad: &Pad,
    player: u32,
    mode: IdentityMode,
    tuning: Tuning,
    source: Source,
    sink: Sink,
) -> VirtualPad {
    seat_on(pad, player, mode, tuning, source, Output::Sink(sink))
}

/// A seat over a Puck or Deck `source` opened elsewhere (a test's pty), on a real uinput clone.
pub fn create_on_uinput(
    pad: &Pad,
    player: u32,
    tuning: Tuning,
    source: Source,
) -> std::io::Result<VirtualPad> {
    let identity = Identity {
        version: version_for(player),
        ..Identity::DANSTICK
    };
    let (keys, axes) = source.hid_capabilities().unwrap_or_default();
    let feedback = rumble::for_clone(source.feedback().as_ref(), false);
    let clone = build_clone_from(&keys, &axes, player, identity, feedback.as_ref())?;
    Ok(seat_on(
        pad,
        player,
        IdentityMode::Danstick,
        tuning,
        source,
        Output::Uinput(clone),
    ))
}

fn seat_on(
    pad: &Pad,
    player: u32,
    mode: IdentityMode,
    tuning: Tuning,
    source: Source,
    clone: Output,
) -> VirtualPad {
    let translator = mode.is_xbox_layout().then(|| {
        let (keys, _) = source.capabilities();
        xbox::Translator::new(
            &keys,
            &source.axis_spans(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            source.faces(),
        )
    });
    let identity = mode.xbox_identity(player).unwrap_or(Identity {
        version: version_for(player),
        ..Identity::DANSTICK
    });
    let declared = source.declared_axes();
    let tracker = tracker_for(&source, &declared);
    VirtualPad {
        player,
        pad: pad.clone(),
        identity,
        source,
        clone,
        axes: BTreeMap::new(),
        debouncer: Debouncer::new(tuning.debounce_ms),
        tuning,
        declared,
        tracker,
        sensor: None,
        dropped: 0,
        gone: false,
        effects: BTreeMap::new(),
        ff_out: None,
        output_replaced_before: 0,
        positions: flood::Positions::default(),
        motion_sum: flood::MotionSum::default(),
        rumble_clock: 0,
        rumble_off: false,
        forwarded_any: false,
        translator,
        twins: None,
        node: None,
    }
}

fn build_clone(source: &Device, player: u32, identity: Identity) -> std::io::Result<VirtualDevice> {
    with_phys_retry(player, |set_phys| {
        assemble(source, player, identity, set_phys)
    })
}

/// A published device's own `/dev/input/eventN`, waited for: udev has to make it.
pub fn node_of(device: &mut Output) -> Option<String> {
    for attempt in 0..50 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if let Some(node) = device.event_node() {
            return Some(node);
        }
    }
    None
}

/// Every device's node, waited for together: udev makes them at about the same
/// time, so one wait finds them all in the time the slowest one takes.
pub fn nodes_of(devices: &mut BTreeMap<u32, Reserved>) -> BTreeMap<u32, String> {
    let mut found: BTreeMap<u32, String> = BTreeMap::new();
    for attempt in 0..50 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        for (player, device) in devices.iter_mut() {
            if found.contains_key(player) {
                continue;
            }
            if let Some(node) = device.device.event_node() {
                found.insert(*player, node);
            }
        }
        if found.len() == devices.len() {
            break;
        }
    }
    found
}

/// The 360 layout's axes, which do not depend on the pad behind the clone.
fn xbox_axes() -> Vec<(u16, AbsInfo)> {
    xbox::AXES
        .iter()
        .map(|&(code, minimum, maximum, fuzz, flat)| {
            let rest = if minimum < 0 { 0 } else { minimum };
            (code, AbsInfo::new(rest, minimum, maximum, fuzz, flat, 0))
        })
        .collect()
}

/// A seat's clone with no pad behind it, and the effects a game gave it meanwhile.
#[derive(Debug)]
pub struct Reserved {
    pub device: Output,
    effects: BTreeMap<i16, FFEffectData>,
}

impl Reserved {
    /// Answer what a game asks of the empty seat: every effect is taken and kept
    /// for the pad that sits down, nothing plays, and the game never waits on uinput.
    pub fn answer(&mut self) {
        let _ = nonblocking(&self.device);
        let Ok(events) = self.device.fetch_events() else {
            return;
        };
        for event in events {
            if let evdev::EventSummary::UInput(uinput, code, _) = event.destructure() {
                match code {
                    evdev::UInputCode::UI_FF_UPLOAD => {
                        if let Ok(mut upload) = self.device.begin_upload(uinput) {
                            self.effects.insert(upload.effect_id(), upload.effect());
                            upload.set_retval(0);
                        }
                    }
                    evdev::UInputCode::UI_FF_ERASE => {
                        if let Ok(mut erase) = self.device.begin_erase(uinput) {
                            self.effects.remove(&(erase.effect_id() as i16));
                            erase.set_retval(0);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// How many effects the game holds on the empty seat.
    pub fn effect_count(&self) -> usize {
        self.effects.len()
    }
}

/// A clone for a seat nobody has taken yet, in the 360 layout known before the pad.
pub fn reserve(player: u32, identity: Identity) -> Result<Reserved, CloneError> {
    build_clone_from(
        &xbox::KEYS,
        &xbox_axes(),
        player,
        identity,
        Some(&rumble::for_reserved()),
    )
    .map(|device| Reserved {
        device: Output::Uinput(device),
        effects: BTreeMap::new(),
    })
    .map_err(|error| CloneError::Build(player, error))
}

/// Make reading a published device's requests return at once when there are none.
pub fn nonblocking(device: &impl std::os::fd::AsFd) -> std::io::Result<()> {
    rustix::fs::fcntl_setfl(device.as_fd(), rustix::fs::OFlags::NONBLOCK).map_err(Into::into)
}

/// An uploaded effect as a rumble danstick plays itself; other kinds are not advertised.
fn rumble_of(data: &FFEffectData) -> Option<rumble::Rumble> {
    match data.kind {
        evdev::FFEffectKind::Rumble {
            strong_magnitude,
            weak_magnitude,
        } => Some(rumble::Rumble {
            strong: strong_magnitude,
            weak: weak_magnitude,
            length_ms: data.replay.length,
            delay_ms: data.replay.delay,
        }),
        _ => None,
    }
}

/// A device's force feedback as it reports it.
pub fn feedback_of(device: &Device) -> Option<Feedback> {
    let codes = device
        .supported_ff()
        .map(|set| set.iter().map(|code| code.0).collect())
        .unwrap_or_default();
    Feedback::of(codes, device.max_ff_effects() as u32)
}

/// Declare `feedback` on a clone being built; the count is set explicitly,
/// since uinput would otherwise advertise effects the pad behind it lacks.
fn with_feedback<'a>(
    builder: VirtualDeviceBuilder<'a>,
    feedback: Option<&Feedback>,
) -> std::io::Result<VirtualDeviceBuilder<'a>> {
    let Some(feedback) = feedback else {
        return Ok(builder);
    };
    let codes: AttributeSet<FFEffectCode> = feedback
        .codes
        .iter()
        .map(|&code| FFEffectCode(code))
        .collect();
    Ok(builder
        .with_ff(&codes)?
        .with_ff_effects_max(feedback.max_effects))
}

/// Release every button and rest every axis of a 360-layout clone, so an
/// empty slot is a connected pad that sends nothing.
pub fn quiet(device: &mut Output) -> std::io::Result<()> {
    let mut frame: Vec<InputEvent> = xbox::KEYS
        .iter()
        .map(|&code| InputEvent::new(EventType::KEY.0, code, 0))
        .collect();
    for (code, info) in xbox_axes() {
        frame.push(InputEvent::new(EventType::ABSOLUTE.0, code, info.value()));
    }
    frame.push(InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0));
    device.emit(&frame)
}

/// A clone from a bare capability list, for a source the kernel never published a device for.
fn build_clone_from(
    keys: &[u16],
    axes: &[(u16, AbsInfo)],
    player: u32,
    identity: Identity,
    feedback: Option<&Feedback>,
) -> std::io::Result<VirtualDevice> {
    with_phys_retry(player, |set_phys| {
        let name = virtual_name(player);
        let key_set: AttributeSet<KeyCode> = keys.iter().map(|&code| KeyCode(code)).collect();
        let mut builder = head(&name, player, identity, set_phys)?.with_keys(&key_set)?;
        for &(code, info) in axes {
            builder =
                builder.with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode(code), info))?;
        }
        with_feedback(builder, feedback)?.build()
    })
}

/// evdev 0.13 may fail UI_SET_PHYS; retry without phys (matched by name instead).
fn with_phys_retry(
    player: u32,
    build: impl Fn(bool) -> std::io::Result<VirtualDevice>,
) -> std::io::Result<VirtualDevice> {
    build(true).or_else(|first| {
        warn!(
            "player {player}: could not publish a clone with a phys tag ({first}); \
             retrying without one, so it is recognised by name instead"
        );
        build(false)
    })
}

fn head<'a>(
    name: &'a str,
    player: u32,
    identity: Identity,
    set_phys: bool,
) -> std::io::Result<VirtualDeviceBuilder<'a>> {
    let mut builder = VirtualDevice::builder()?.name(name).input_id(InputId::new(
        BusType(identity.bustype),
        identity.vendor,
        identity.product,
        identity.version,
    ));
    if set_phys {
        let phys = CString::new(virtual_phys(player)).unwrap_or_default();
        builder = builder.with_phys(&phys)?;
    }
    Ok(builder)
}

fn assemble(
    source: &Device,
    player: u32,
    identity: Identity,
    set_phys: bool,
) -> std::io::Result<VirtualDevice> {
    let name = virtual_name(player);
    let mut builder = head(&name, player, identity, set_phys)?;
    if let Some(keys) = source.supported_keys() {
        builder = builder.with_keys(keys)?;
    }
    if let Some(relative) = source.supported_relative_axes() {
        builder = builder.with_relative_axes(relative)?;
    }
    if let Some(misc) = source.misc_properties() {
        builder = builder.with_msc(misc)?;
    }
    builder = builder.with_properties(source.properties())?;
    if let Ok(absinfo) = source.get_absinfo() {
        for (code, info) in absinfo {
            builder = builder.with_absolute_axis(&UinputAbsSetup::new(code, info))?;
        }
    }
    with_feedback(
        builder,
        rumble::for_clone(feedback_of(source).as_ref(), false).as_ref(),
    )?
    .build()
}

impl VirtualPad {
    pub fn node(&mut self) -> Option<String> {
        if self.node.is_none() {
            self.node = node_of(&mut self.clone);
        }
        self.node.clone()
    }

    /// Give up the pad and keep the clone, for a slot that outlives its player.
    /// Back to an empty seat, keeping the effects the game gave the clone.
    pub fn into_reserved(self) -> Reserved {
        Reserved {
            device: self.clone,
            effects: self.effects,
        }
    }

    pub fn name(&self) -> String {
        virtual_name(self.player)
    }

    /// Seed calibrated axes at centre, not source default (may be stale).
    fn seed_calibrated_axes(&mut self) {
        if self.axes.is_empty() || self.translator.is_some() {
            return;
        }
        let mut frame: Vec<InputEvent> = self
            .axes
            .iter()
            .map(|(code, calibration)| {
                InputEvent::new(EventType::ABSOLUTE.0, *code, calibration.midpoint() as i32)
            })
            .collect();
        frame.push(InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0));
        info!(
            "player {}: applying calibration for {} axis/axes",
            self.player,
            self.axes.len()
        );
        if let Err(error) = self.clone.emit(&frame) {
            warn!(
                "player {}: could not seed calibrated axes: {error}",
                self.player
            );
        }
    }

    #[inline]
    pub fn correct(&self, event: InputEvent) -> InputEvent {
        if event.event_type() != EventType::ABSOLUTE {
            return event;
        }
        match self.axes.get(&event.code()) {
            Some(calibration) => InputEvent::new(
                event.event_type().0,
                event.code(),
                calibration.apply(event.value()),
            ),
            None => event,
        }
    }

    /// Calibration then tuning; None may be debounced release.
    pub fn shape(&mut self, event: InputEvent, now_ms: u64) -> Option<InputEvent> {
        let event = self.correct(event);
        let code = event.code();
        let value = match event.event_type() {
            EventType::ABSOLUTE => {
                self.tuning
                    .shape_axis(code, event.value(), self.declared.get(&code))?
            }
            EventType::KEY => {
                if self.tuning.ignores_button(code) {
                    return None;
                }
                self.debouncer.key(code, event.value(), now_ms)?
            }
            _ => return Some(event),
        };
        Some(InputEvent::new(event.event_type().0, code, value))
    }

    /// Append what the clone is given for one shaped source event: itself, or its
    /// translation onto the 360 layout.
    pub fn outgoing(&mut self, event: InputEvent, frame: &mut Vec<InputEvent>) {
        let (kind, code, value) = (event.event_type().0, event.code(), event.value());
        if let Some(translator) = self.translator.as_mut() {
            translator.translate_each(kind, code, value, |out| {
                frame.push(InputEvent::new(out.kind, out.code, out.value));
            });
        } else if let Some(twins) = self.twins.as_mut() {
            let outs = twins.translate(kind, code, value);
            frame.extend(
                outs.iter()
                    .map(|out| InputEvent::new(out.kind, out.code, out.value)),
            );
        } else {
            frame.push(event);
        }
    }

    /// Drive this clone by another capture from now on, letting go of whatever
    /// the old one held: the device and its node stay as the game opened them.
    pub fn remap(
        &mut self,
        mapping: &Mapping,
        faces: &BTreeMap<danstick_core::Control, danstick_core::Control>,
    ) {
        self.positions.forget();
        let mut released = self.outgoing_release_all();
        if !released.is_empty() {
            released.push(InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0));
            if let Err(error) = self.clone.emit(&released) {
                self.note_dropped(&error);
            }
        }
        let (keys, _) = self.source.capabilities();
        let spans = self.source.axis_spans();
        let bindings = mapping.resolved();
        let extras = mapping.resolved_extra();
        if self.translator.is_some() {
            let family = self.source.faces();
            let mut translating = xbox::Translator::new(&keys, &spans, &bindings, &extras, family);
            translating.relabel(faces);
            self.translator = Some(translating);
        } else {
            self.twins = if extras.is_empty() {
                None
            } else {
                Twins::new(&keys, &spans, &bindings, &extras)
            };
        }
    }

    /// Every event the clone needs to read "nothing held", in its own codes.
    pub fn outgoing_release_all(&mut self) -> Vec<InputEvent> {
        let outs = if let Some(translator) = self.translator.as_mut() {
            translator.release_all()
        } else if let Some(twins) = self.twins.as_mut() {
            twins.release_all()
        } else {
            return Vec::new();
        };
        outs.into_iter()
            .map(|out| InputEvent::new(out.kind, out.code, out.value))
            .collect()
    }

    pub fn due_releases(&mut self, now_ms: u64) -> Vec<InputEvent> {
        key_ups(self.debouncer.due(now_ms))
    }

    pub fn held_releases(&mut self) -> Vec<InputEvent> {
        key_ups(self.debouncer.drain())
    }

    pub fn note_forwarding(&mut self) {
        if !self.forwarded_any {
            self.forwarded_any = true;
            info!("player {}: forwarding input to the clone", self.player);
        }
    }

    pub fn note_dropped(&mut self, error: &std::io::Error) {
        self.dropped += 1;
        if self.dropped == 1 {
            warn!(
                "player {}: the clone refused a frame ({error}); dropping it and continuing -- \
                 a controller missing an input recovers, a daemon exiting does not",
                self.player
            );
        }
    }

    pub fn release(&mut self) {
        self.still();
        self.source.ungrab();
    }

    /// Stop a driven source's motors now; a pad let go of would otherwise run on.
    pub fn still(&mut self) {
        if let Some(player) = self.source.driven_rumble() {
            player.stop_all();
            self.send_rumble(self.rumble_clock);
        }
    }

    pub fn proxy_upload(&mut self, event: UInputEvent) {
        let player = self.player;
        let Ok(mut upload) = self
            .clone
            .begin_upload(event)
            .inspect_err(|error| warn!("player {player}: effect upload could not begin: {error}"))
        else {
            return;
        };
        // Answered before the pad has it: the game never waits on the pad's driver.
        self.load(upload.effect_id(), upload.effect());
        upload.set_retval(0);
    }

    /// The class of an event bound for the clone.
    fn class_of(&self, event: &InputEvent) -> flood::Class {
        let (kind, code) = (event.event_type().0, event.code());
        if event.event_type() != EventType::ABSOLUTE {
            return flood::Class::of_clone_event(kind, code, None);
        }
        let span = if self.translator.is_some() {
            xbox::AXES
                .iter()
                .find(|axis| axis.0 == code)
                .map(|&(_, minimum, maximum, _, _)| i64::from(maximum) - i64::from(minimum))
        } else {
            self.declared
                .get(&code)
                .map(|declared| i64::from(declared.maximum) - i64::from(declared.minimum))
        };
        flood::Class::of_clone_event(kind, code, span)
    }

    /// Put a clone-bound event where its class goes: a position into its slot,
    /// anything else onto `frame`, to leave with the frame's end.
    pub fn sort(&mut self, event: InputEvent, stale: bool, frame: &mut Vec<InputEvent>) {
        if self.class_of(&event) == flood::Class::Position {
            self.positions.offer(event.code(), event.value(), stale);
        } else {
            frame.push(event);
        }
    }

    /// Move every waiting position onto `frame`.
    pub fn take_positions(&mut self, now_ms: u64, frame: &mut Vec<InputEvent>) -> usize {
        self.positions.take(now_ms, |code, value| {
            frame.push(InputEvent::new(EventType::ABSOLUTE.0, code, value));
        })
    }

    /// What floods have cost this seat so far.
    pub fn flood_counters(&self) -> flood::Counters {
        flood::Counters {
            positions_replaced: self.positions.replaced(),
            positions_stale: self.positions.stale(),
            motion_summed: self.motion_sum.summed(),
            output_replaced: self.output_replaced_before
                + self.source.output_replaced()
                + self
                    .ff_out
                    .as_ref()
                    .map_or(0, crate::ff_out::Writer::replaced),
            clone_dropped: self.dropped,
        }
    }

    /// An evdev source's force feedback writer, started at the first use.
    fn ff(&mut self) -> Option<&crate::ff_out::Writer> {
        if self.ff_out.is_none() {
            use std::os::fd::AsFd;
            let Source::Evdev(device) = &self.source else {
                return None;
            };
            feedback_of(device)?;
            // The same open file as the grab: a play written to any other is dropped by it.
            let fd = device.as_fd().try_clone_to_owned().ok()?;
            let player = self.player;
            self.ff_out = crate::ff_out::Writer::spawn(
                &self.pad.path.display().to_string(),
                std::time::Duration::from_millis(flood::OUTPUT_GAP_MS),
                move || Device::from_fd(fd),
            )
            .inspect_err(|error| warn!("player {player}: no force feedback writer: {error}"))
            .ok();
        }
        self.ff_out.as_ref()
    }

    /// Keep a game's effect, and have its copy on the source made or updated.
    /// A seat whose pad cannot rumble takes the effect and plays nothing.
    fn load(&mut self, id: i16, data: FFEffectData) {
        self.effects.insert(id, data);
        if let Some(player) = self.source.driven_rumble() {
            if let Some(rumble) = rumble_of(&data) {
                player.upload(id, rumble);
            }
            return;
        }
        if let Some(writer) = self.ff() {
            writer.load(id, data);
        }
    }

    pub fn proxy_erase(&mut self, event: UInputEvent) {
        let player = self.player;
        let Ok(mut erase) = self
            .clone
            .begin_erase(event)
            .inspect_err(|error| warn!("player {player}: effect erase could not begin: {error}"))
        else {
            return;
        };
        let id = erase.effect_id() as i16;
        self.effects.remove(&id);
        if let Some(player) = self.source.driven_rumble() {
            player.erase(id);
        }
        if let Some(writer) = &self.ff_out {
            writer.erase(id);
        }
        erase.set_retval(0);
    }

    /// Start (`count` times) or stop (0) one of the game's effects on the source.
    pub fn play(&mut self, virtual_id: u16, count: i32, now_ms: u64) {
        let id = virtual_id as i16;
        let Some(data) = self.effects.get(&id).copied() else {
            return;
        };
        if self.rumble_off {
            return;
        }
        if let Some(driven) = self.source.driven_rumble() {
            // Given again each play: a source that came back has none of the game's effects.
            if let Some(rumble) = rumble_of(&data) {
                driven.upload(id, rumble);
            }
            driven.play(id, count, now_ms);
            self.send_rumble(now_ms);
            return;
        }
        // Posted with its data: a writer started for a source that came back has none of them.
        if let Some(writer) = self.ff() {
            writer.play(id, data, count);
        }
    }

    /// Switch the game's rumble on or off for this seat; off stops what is playing now.
    pub fn set_rumble(&mut self, on: bool) {
        if self.rumble_off == !on {
            return;
        }
        self.rumble_off = !on;
        if on {
            return;
        }
        self.still();
        if let Some(writer) = &self.ff_out {
            writer.stop(self.effects.keys().copied());
        }
    }

    /// Send a driven source's motors what they are due at `now_ms`.
    pub fn send_rumble(&mut self, now_ms: u64) {
        self.rumble_clock = now_ms;
        if let Err(error) = self.source.send_rumble(now_ms) {
            log::debug!("player {}: rumble report not sent: {error}", self.player);
        }
    }

    /// A gain or autocentre setting, passed to the source.
    pub fn set_ff(&mut self, code: u16, value: i32) {
        if let Some(writer) = self.ff() {
            writer.set(code, value);
        }
    }

    /// Let go of every effect's copy on the source, keeping the game's own: each
    /// is made again on its next play, on whatever source is behind the clone then.
    pub fn forget_source_effects(&mut self) {
        if let Some(writer) = self.ff_out.take() {
            self.output_replaced_before += writer.replaced();
        }
    }

    /// How many effects the game holds on this clone, and how many are on the source.
    pub fn effect_counts(&self) -> (usize, usize) {
        let on_source = self
            .ff_out
            .as_ref()
            .map_or(0, crate::ff_out::Writer::on_source);
        (self.effects.len(), on_source)
    }
}

pub fn capabilities(source: &Device) -> (Vec<u16>, Vec<u16>) {
    let keys: Vec<u16> = source
        .supported_keys()
        .map(|set| set.iter().map(|key| key.0).collect())
        .unwrap_or_default();
    let axes: Vec<u16> = source
        .supported_absolute_axes()
        .map(|set| set.iter().map(|axis| axis.0).collect())
        .unwrap_or_default();
    (keys, axes)
}

pub fn axis_spans(source: &Device) -> BTreeMap<u16, AxisSpan> {
    let Ok(absinfo) = source.get_absinfo() else {
        return BTreeMap::new();
    };
    absinfo.map(|(code, info)| (code.0, span(&info))).collect()
}

pub fn held_keys(source: &Device) -> AttributeSet<evdev::KeyCode> {
    source.get_key_state().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_is_as_old_as_its_stamp_and_a_wild_stamp_is_not_believed() {
        use std::time::{Duration, SystemTime};
        let fresh = evdev::InputEvent::new_now(EventType::KEY.0, 0x130, 1);
        assert!(event_age(&fresh) < 0.05, "{}", event_age(&fresh));
        // Stamped at the epoch: a clock that stepped, not a 56-year hold, and not a 2 s one.
        let ancient = evdev::InputEvent::new(EventType::KEY.0, 0x130, 1);
        assert_eq!(event_age(&ancient), 0.0);
        let now = SystemTime::now();
        let ago = |seconds: f64| age_of(now - Duration::from_secs_f64(seconds), now);
        assert_eq!(ago(1.0), 1.0, "a believed stamp dates the press");
        assert_eq!(
            ago(MAX_EVENT_AGE),
            MAX_EVENT_AGE,
            "the cap itself is believed"
        );
        assert_eq!(ago(MAX_EVENT_AGE + 0.01), 0.0, "past the cap is not");
        assert_eq!(
            age_of(now + Duration::from_secs(5), now),
            0.0,
            "nor is the future"
        );
    }

    #[test]
    fn an_identity_is_named_as_it_is_printed_and_nothing_else_parses() {
        for mode in [
            IdentityMode::Mirror,
            IdentityMode::Danstick,
            IdentityMode::Xbox360,
            IdentityMode::Xbox360Numbered,
        ] {
            assert_eq!(IdentityMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(
            IdentityMode::parse(" XBOX360 "),
            Some(IdentityMode::Xbox360)
        );
        assert_eq!(IdentityMode::parse(""), None, "no name is not mirror");
        assert_eq!(IdentityMode::parse("xbox"), None);
    }

    #[test]
    fn the_numbered_360_tells_its_players_apart_by_version_alone() {
        let one = IdentityMode::Xbox360Numbered.xbox_identity(1);
        let two = IdentityMode::Xbox360Numbered.xbox_identity(2);
        assert_ne!(one, two);
        for identity in [one, two].into_iter().flatten() {
            assert_eq!(
                (identity.vendor, identity.product, identity.bustype),
                (
                    Identity::XBOX360.vendor,
                    Identity::XBOX360.product,
                    Identity::XBOX360.bustype
                ),
            );
        }
        assert_eq!(
            IdentityMode::Xbox360.xbox_identity(1),
            Some(Identity::XBOX360)
        );
        assert_eq!(
            IdentityMode::Xbox360.xbox_identity(2),
            Some(Identity::XBOX360)
        );
        assert_eq!(IdentityMode::Mirror.xbox_identity(1), None);
        assert_eq!(IdentityMode::Danstick.xbox_identity(1), None);
        assert!(IdentityMode::Xbox360Numbered.is_xbox_layout());
        assert!(!IdentityMode::Mirror.is_xbox_layout());
    }

    #[test]
    fn a_fixed_slot_is_a_360_whatever_else_was_asked_for() {
        use danstick_core::slots::Mode;
        assert_eq!(
            IdentityMode::Mirror.for_slots(Mode::Fixed),
            IdentityMode::Xbox360Numbered
        );
        assert_eq!(
            IdentityMode::Danstick.for_slots(Mode::Fixed),
            IdentityMode::Xbox360Numbered
        );
        assert_eq!(
            IdentityMode::Xbox360.for_slots(Mode::Fixed),
            IdentityMode::Xbox360
        );
        assert_eq!(
            IdentityMode::Mirror.for_slots(Mode::OnDemand),
            IdentityMode::Mirror
        );
    }

    #[test]
    fn a_clone_is_named_and_physed_predictably() {
        assert_eq!(virtual_name(1), "danstick Player 1");
        assert_eq!(virtual_name(4), "danstick Player 4");
        assert_eq!(virtual_phys(1), "danstick/p1");
        assert!(virtual_name(2).starts_with(VIRTUAL_PREFIX));
    }

    #[test]
    fn identity_mode_defaults_to_mirroring() {
        assert_eq!(IdentityMode::Mirror.as_str(), "mirror");
        assert_eq!(IdentityMode::Danstick.as_str(), "danstick");
    }

    #[test]
    fn dansticks_own_identity_is_on_the_virtual_bus() {
        assert_eq!(Identity::DANSTICK.vendor, 0x1209);
        assert_eq!(Identity::DANSTICK.product, 0x0001);
        assert_eq!(Identity::DANSTICK.bustype, 0x06);
    }

    #[test]
    fn only_the_inbound_event_types_are_forwarded() {
        for kind in [
            EventType::KEY,
            EventType::ABSOLUTE,
            EventType::RELATIVE,
            EventType::MISC,
            EventType::SYNCHRONIZATION,
        ] {
            assert!(forwarded(kind), "{kind:?} must reach the clone");
        }
        for kind in [
            EventType::FORCEFEEDBACK,
            EventType::FORCEFEEDBACKSTATUS,
            EventType::LED,
        ] {
            assert!(!forwarded(kind), "{kind:?} must not be forwarded");
        }
    }
}
