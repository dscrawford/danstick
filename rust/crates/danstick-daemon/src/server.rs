//! The daemon proper: one process, one loop, every long-lived thing; only command dispatch
//! and the tick are guarded against panics.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use danstick_core::announce;
use danstick_core::capture::{self, Chooser, MappingRun, Outcome};
use danstick_core::command::{Command, Refused};
use danstick_core::echo::Origin;
use danstick_core::slots;
use danstick_core::state::{PlayerState, STATE_ASSIGNING, STATE_IDLE, STATE_READY};
use danstick_core::tuning::Request;
use danstick_core::wire::{self, LineReader};
use danstick_core::{emit, scope};
use danstick_input::clone::{self, IdentityMode, Source};
use danstick_input::pad::{self, Pad};
use danstick_input::reactor::{Reactor, Watched};
use danstick_input::republish::Republisher;
use danstick_input::{assignments, profiles, runtime, siblings, triton};
use log::{debug, info, warn};
use serde_json::Value;

use crate::calibration::{CalibrationRun, Phase, Step};
use crate::confirm::ConfirmHold;
use crate::dsu::Motion as DsuMotion;
use crate::hotplug::{self, Attached};
use crate::publish::{self, Slot};
use crate::seating::Seating;
use crate::session::{Raw, Session};
use crate::{clean, events, now};

pub const ENV_NO_AUTOSETUP: &str = "DANSTICK_NO_AUTOSETUP";
pub const ENV_NO_AUTOATTACH: &str = "DANSTICK_NO_AUTOATTACH";
/// Turns off reading keyboards for a held space bar; still available via `seat_keyboard`.
pub const ENV_NO_KEYBOARD_HOLD: &str = "DANSTICK_NO_KEYBOARD_HOLD";

pub const PAD_SCAN_SECONDS: f64 = 1.0;
pub const TRITON_SCAN_SECONDS: f64 = 1.0;
/// Client must be connected this long before daemon will grab pads.
pub const AUTOSETUP_CLIENT_SECONDS: f64 = 3.0;
pub const STALE_CHECK_SECONDS: f64 = 2.0;

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("cannot create the directory for {0}: {1}")]
    Directory(PathBuf, std::io::Error),
    #[error("another danstick daemon is already listening on {0}")]
    Occupied(PathBuf),
    #[error("{0} is in the way and is not a socket danstick can remove: {1}")]
    InTheWay(PathBuf, std::io::Error),
    #[error("cannot listen on {0}: {1}")]
    Listen(PathBuf, std::io::Error),
    #[error("cannot create the event loop: {0}")]
    Reactor(rustix::io::Errno),
}

const MAX_PENDING: usize = 8 * 1024 * 1024;

struct Client {
    stream: UnixStream,
    reader: LineReader,
    connected_at: f64,
    /// Bytes written but not yet accepted by the socket, from the front.
    pending: Vec<u8>,
}

struct Modal<T> {
    run: T,
    pad_path: PathBuf,
}

/// One pad opened and grabbed on its own, for a modal flow with no session.
struct Solo {
    pad: Pad,
    source: Source,
    buffer: Vec<evdev::InputEvent>,
}

/// Where a modal flow's pad is open right now.
#[derive(Debug, Clone, Copy)]
enum Opened {
    Session(usize),
    Published(usize),
    Solo,
}

pub struct Server {
    pub socket_path: PathBuf,
    pub state_path: PathBuf,
    pub prompted_path: PathBuf,

    reactor: Reactor,
    listener: Option<UnixListener>,
    clients: BTreeMap<i32, Client>,

    state: &'static str,
    session: Option<Session>,
    slots_assigned: Vec<Slot>,
    away: Vec<assignments::Assignment>,
    republisher: Option<Republisher>,
    motion: Option<DsuMotion>,
    confirm: ConfirmHold,
    last_progress: BTreeMap<usize, f64>,
    last_confirm: f64,
    slots: u32,
    icon_overrides: BTreeMap<String, String>,
    seating: Seating,
    calibration: Option<CalibrationRun>,
    mapping: Option<Modal<MappingRun>>,
    choice: Option<Modal<Chooser>>,
    solo: Option<Solo>,
    last_finish: f64,
    /// The last `input` event sent under the wizard; the same one is not sent twice.
    last_input: Option<Value>,
    /// Opens tried on a pad that appeared mid-session; a node is readable a beat after it exists.
    late_attempts: BTreeMap<PathBuf, u32>,
    /// The keyboard and mouse nodes of seated and candidate pads, grabbed beside their joysticks.
    held: siblings::Held,
    /// Steam's copy of a seated pad, held with the seat: (player, the seat's pad) -> Steam pad.
    steam_twins: BTreeMap<(u32, PathBuf), Pad>,
    /// The desk's keyboards, read for a held space bar and never grabbed.
    deskkeys: danstick_input::deskkeys::Keyboards,
    keyboard_hold: danstick_core::keyboard::Hold,
    /// What `held` was last computed for: the event nodes and the pads that matter.
    held_for: Option<HeldFor>,
    /// When seating's watched set is worth recomputing.
    seating_gate: hotplug::ScanGate<BTreeSet<String>>,
    /// The pads seating last found, and who was seated then.
    seating_present: Vec<Pad>,
    seating_seated: Vec<PathBuf>,
    /// How many answers SDL's database had given when the files were last written.
    sdl_answers: u64,
    /// Whether the files last written hold a guess made while SDL was asked.
    awaiting_sdl: bool,
    scratch: Vec<evdev::InputEvent>,
    pending_scope: String,
    sdl_lines: Vec<String>,
    /// Each player's files as last written, reused only when somebody joins.
    publish_cache: publish::Cache,
    /// Clones for seats nobody has taken, so a later join reaches an already-bound node.
    reserved: BTreeMap<u32, clone::Reserved>,
    /// Each reserved seat's node, remembered because finding it waits on udev.
    reserved_nodes: BTreeMap<u32, String>,
    mode: IdentityMode,
    /// Whether slots stand before anybody sits in them, and what a leave does.
    slot_policy: slots::Policy,
    /// What is being played: the scope every clone is built from.
    playing: danstick_core::state::Playing,
    /// Clients whose scope lasts as long as they do, each with what was in play before it.
    scope_leases: Vec<(i32, danstick_core::state::Playing)>,
    /// The player a menu holds and hears, for as long as the client that opened it.
    focus: Option<Focus>,
    /// A watcher of every seated pad's own controls, for as long as its client.
    native: Option<Native>,
    /// Seats the game does not hear, each with the client that switched it off.
    ports_off: BTreeMap<u32, i32>,
    /// Seats whose pad plays no rumble, switched off by `rumble` until switched on.
    rumble_off: BTreeSet<u32>,
    /// The connection holding every seat back from the game, while one does.
    held_by: Option<i32>,

    prompted: BTreeSet<String>,
    prompted_stamp: i128,
    last_scan_signature: Option<(BTreeSet<String>, i128)>,
    last_pad_scan: f64,

    attached: Attached,
    last_attach_nodes: Option<Arc<BTreeSet<String>>>,
    /// `/dev/input` as this tick listed it.
    tick_nodes: Arc<BTreeSet<String>>,
    /// What a client's bytes are read into, kept between reads.
    client_buffer: Vec<u8>,
    last_attach_scan: f64,
    last_triton_scan: f64,
    /// Asks each Triton slot whether it is live, off this thread.
    triton_probe: Option<crate::probe::Probe>,
    triton_present: bool,
    triton_checked_for: Option<Arc<BTreeSet<String>>>,
    last_stale_check: f64,
    tick_failures: u64,
    /// The last tick's steps and what each took, for the slow-step log.
    tick_laps: Laps,
    /// The keyboard's seat: no device, no clone, bound in every emulator by name.
    keyboard_seat: Option<u32>,
    /// The `eventN` nodes whose held space bar took the keyboard's seat.
    keyboard_nodes: Vec<String>,
    /// The pid this daemon ends with; None outlives everything, as before.
    follow: Option<u32>,
    last_follow_check: f64,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("socket_path", &self.socket_path)
            .field("state", &self.state)
            .field("players", &self.slots_assigned.len())
            .finish_non_exhaustive()
    }
}

/// What the held nodes were worked out from.
type HeldFor = (Arc<BTreeSet<String>>, Vec<PathBuf>, Vec<PathBuf>, bool);

/// One player's pad held back from its clone and heard as controls, by a menu.
struct Focus {
    player: u32,
    /// The pad held, by its node: a seat that changes hands ends the focus.
    pad: PathBuf,
    /// The level the pad is heard through: a scope's walk, or empty for its own controls.
    level: String,
    /// The client that opened it; the focus ends with it.
    fd: i32,
    /// The pad's events onto the 360 layout, after its walk for the scope in play.
    translator: danstick_core::xbox::Translator,
    /// Each control as last heard, so a repeat is not said twice.
    controls: BTreeMap<&'static str, bool>,
    /// Each stick as last heard.
    sticks: BTreeMap<&'static str, (f64, f64)>,
}

impl std::fmt::Debug for Focus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Focus")
            .field("player", &self.player)
            .field("fd", &self.fd)
            .finish_non_exhaustive()
    }
}

/// Every seated pad's own controls, heard by one client without holding anybody.
struct Native {
    fd: i32,
    /// The level every pad is heard through, as for a focus.
    level: String,
    /// Each seated pad's events onto the 360 layout by its own controls, by player and node.
    translators: BTreeMap<u32, (PathBuf, danstick_core::xbox::Translator)>,
    /// Each watched control as last said, per player.
    down: BTreeMap<(u32, &'static str), bool>,
}

impl std::fmt::Debug for Native {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Native")
            .field("fd", &self.fd)
            .finish_non_exhaustive()
    }
}

/// The consumers' files a seat change leaves to write.
#[derive(Debug)]
enum ToWrite {
    /// The first seat: nothing derived yet worth keeping.
    Afresh,
    /// A join: everybody else's derivations still stand.
    Reusing,
    Nothing,
}

/// A loop step this long is logged: a seated pad's press waits behind it.
const SLOW_STEP: Duration = Duration::from_millis(20);

/// How long each step of a tick took.
#[derive(Debug)]
struct Laps {
    last: Instant,
    laps: Vec<(&'static str, Duration)>,
}

impl Default for Laps {
    fn default() -> Laps {
        Laps {
            last: Instant::now(),
            laps: Vec::new(),
        }
    }
}

impl Laps {
    fn lap(&mut self, name: &'static str) {
        let now = Instant::now();
        self.laps.push((name, now - self.last));
        self.last = now;
    }

    /// The steps that took a few milliseconds or more.
    fn slow(&self) -> String {
        let named: Vec<String> = self
            .laps
            .iter()
            .filter(|(_, took)| *took >= Duration::from_millis(3))
            .map(|(name, took)| format!("{name} {} ms", took.as_millis()))
            .collect();
        if named.is_empty() {
            String::new()
        } else {
            format!(" ({})", named.join(", "))
        }
    }
}

#[derive(Default)]
struct Scan {
    found: Option<pad::Discovery>,
    /// Whether the enumeration failed, as against finding nothing.
    failed: bool,
}

impl Scan {
    fn found(&mut self) -> &pad::Discovery {
        self.found.get_or_insert_with(|| {
            pad::discover_all(pad::Filter::default()).unwrap_or_else(|error| {
                warn!("enumerating input devices: {error}");
                self.failed = true;
                pad::Discovery::default()
            })
        })
    }

    fn pads(&mut self) -> &[Pad] {
        &self.found().pads
    }

    /// Every pad, Steam's included.
    fn seatable(&mut self) -> Vec<Pad> {
        let found = self.found();
        let mut pads = found.pads.clone();
        pads.extend(
            found
                .dropped
                .iter()
                .filter(|dropped| pad::is_steam_virtual(&dropped.pad))
                .map(|dropped| dropped.pad.clone()),
        );
        pads
    }

    /// The pads offered, and any Steam pad discovery left out that somebody is seated on.
    fn present(&mut self, seated: &[PathBuf]) -> Vec<Pad> {
        let found = self.found();
        let mut pads = found.pads.clone();
        pads.extend(
            found
                .dropped
                .iter()
                .filter(|dropped| seated.contains(&dropped.pad.path))
                .map(|dropped| dropped.pad.clone()),
        );
        pads
    }

    fn failed(&self) -> bool {
        self.failed
    }

    /// Whether this tick has already enumerated, so another look costs nothing.
    fn scanned(&self) -> bool {
        self.found.is_some()
    }
}

fn discover() -> Vec<Pad> {
    let mut scan = Scan::default();
    scan.pads().to_vec()
}

fn to_input_assignment(slot: &Slot) -> assignments::Assignment {
    assignments::Assignment {
        player: slot.player,
        path: slot.pad.path.clone(),
        name: slot.pad.name.clone(),
        phys: slot.pad.phys.clone(),
        vid: slot.pad.vid,
        pid: slot.pad.pid,
    }
}

impl Server {
    pub fn new() -> Result<Server, StartError> {
        Server::at(
            runtime::socket_path(),
            runtime::assignments_path(),
            runtime::prompted_path(),
        )
    }

    pub fn at(
        socket_path: PathBuf,
        state_path: PathBuf,
        prompted_path: PathBuf,
    ) -> Result<Server, StartError> {
        let reactor = Reactor::new(crate::TICK).map_err(StartError::Reactor)?;
        let prompted = runtime::read_prompted(&prompted_path);
        let prompted_stamp = stamp_of(&prompted_path);
        Ok(Server {
            socket_path,
            state_path,
            prompted_path,
            reactor,
            listener: None,
            clients: BTreeMap::new(),
            state: STATE_IDLE,
            session: None,
            slots_assigned: Vec::new(),
            away: Vec::new(),
            republisher: None,
            motion: None,
            confirm: ConfirmHold::default(),
            last_progress: BTreeMap::new(),
            last_confirm: 0.0,
            slots: 4,
            icon_overrides: runtime::load_icon_overrides(),
            seating: Seating::with_hold(crate::configured_hold()),
            calibration: None,
            mapping: None,
            choice: None,
            solo: None,
            last_finish: 0.0,
            last_input: None,
            late_attempts: BTreeMap::new(),
            held: siblings::Held::default(),
            steam_twins: BTreeMap::new(),
            deskkeys: danstick_input::deskkeys::Keyboards::default(),
            keyboard_hold: danstick_core::keyboard::Hold::default(),
            held_for: None,
            seating_gate: hotplug::ScanGate::default(),
            seating_present: Vec::new(),
            seating_seated: Vec::new(),
            sdl_answers: 0,
            awaiting_sdl: false,
            scratch: Vec::with_capacity(64),
            pending_scope: String::new(),
            sdl_lines: Vec::new(),
            publish_cache: publish::Cache::default(),
            reserved: BTreeMap::new(),
            reserved_nodes: BTreeMap::new(),
            mode: IdentityMode::from_env(),
            slot_policy: configured_slots(),
            playing: danstick_core::state::Playing::default(),
            scope_leases: Vec::new(),
            focus: None,
            native: None,
            ports_off: BTreeMap::new(),
            rumble_off: BTreeSet::new(),
            held_by: None,
            prompted,
            prompted_stamp,
            last_scan_signature: None,
            last_pad_scan: 0.0,
            attached: Attached::default(),
            last_attach_nodes: None,
            tick_nodes: Arc::default(),
            client_buffer: Vec::new(),
            last_attach_scan: 0.0,
            last_triton_scan: 0.0,
            triton_probe: None,
            triton_present: false,
            triton_checked_for: None,
            last_stale_check: 0.0,
            tick_failures: 0,
            tick_laps: Laps::default(),
            keyboard_seat: None,
            keyboard_nodes: Vec::new(),
            follow: None,
            last_follow_check: 0.0,
        })
    }

    pub fn start(&mut self) -> Result<(), StartError> {
        if let Some(parent) = self.socket_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| StartError::Directory(self.socket_path.clone(), error))?;
        }
        if self.socket_path.exists() {
            // A socket left by a crashed daemon would fail bind() even though nothing listens.
            if daemon_alive(&self.socket_path) {
                return Err(StartError::Occupied(self.socket_path.clone()));
            }
            std::fs::remove_file(&self.socket_path)
                .map_err(|error| StartError::InTheWay(self.socket_path.clone(), error))?;
        }
        let listener = UnixListener::bind(&self.socket_path)
            .map_err(|error| StartError::Listen(self.socket_path.clone(), error))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| StartError::Listen(self.socket_path.clone(), error))?;
        if let Err(error) = self.reactor.watch(listener.as_fd(), Watched::Listener) {
            return Err(StartError::Listen(self.socket_path.clone(), error.into()));
        }
        self.listener = Some(listener);
        info!("listening on {}", self.socket_path.display());
        self.start_motion();
        self.stand_slots();
        Ok(())
    }

    /// Set how slots are published before `start`, as `serve`'s flags ask.
    pub fn configure_slots(&mut self, change: &slots::Change) -> Result<(), String> {
        self.slot_policy = self.slot_policy.with(change)?;
        self.mode = self.mode.for_slots(self.slot_policy.mode);
        Ok(())
    }

    /// Publish every fixed slot nobody holds, and tell the consumers where they are.
    fn stand_slots(&mut self) {
        let standing = self.slot_policy.standing();
        if standing == 0 {
            return;
        }
        self.fill_reserved(standing);
        info!(
            "{} fixed slot(s) standing as {}: {:?}",
            self.reserved.len(),
            self.mode.as_str(),
            self.reserved.keys().collect::<Vec<_>>()
        );
        self.rewrite_consumers();
    }

    fn start_motion(&mut self) {
        let port = match std::env::var("DANSTICK_DSU_PORT") {
            Ok(value) => match value.trim().parse::<u16>() {
                Ok(port) => port,
                Err(_) => {
                    warn!("DANSTICK_DSU_PORT={value:?} is not a port number; using the default");
                    danstick_core::dsu::PORT
                }
            },
            Err(_) => danstick_core::dsu::PORT,
        };
        if port == 0 {
            debug!("motion server disabled by DANSTICK_DSU_PORT=0");
            return;
        }
        match DsuMotion::bind(port) {
            Ok(motion) => {
                if let Err(error) = self.reactor.watch(motion.as_fd(), Watched::Dsu) {
                    warn!("could not watch the motion socket: {error}");
                    return;
                }
                self.motion = Some(motion);
            }
            Err(error) => warn!(
                "no motion server on port {port} ({error}); controllers still work, \
                 their gyros do not"
            ),
        }
    }

    pub fn restore(&mut self) {
        let saved = match assignments::load(&self.state_path) {
            Ok(saved) => saved,
            Err(error) => {
                warn!("ignoring unreadable {}: {error}", self.state_path.display());
                return;
            }
        };
        if saved.is_empty() {
            return;
        }
        self.keyboard_seat = assignments::keyboard_seat(&saved);
        let pads = discover();
        let (found, missing) = assignments::resolve(&saved, &pads);
        let restored: Vec<Slot> = found
            .into_iter()
            .map(|(player, pad)| Slot {
                player,
                pad: pad.clone(),
            })
            .collect();
        self.away = missing.into_iter().cloned().collect();
        for entry in &self.away {
            warn!(
                "player {}: {} ({}) is not here; keeping the seat",
                entry.player,
                clean(&entry.name),
                entry.path.display()
            );
        }
        if restored.is_empty() && self.away.is_empty() && self.keyboard_seat.is_none() {
            return;
        }
        self.slots = restored
            .iter()
            .map(|slot| slot.player)
            .chain(self.away.iter().map(|entry| entry.player))
            .chain(self.keyboard_seat)
            .max()
            .unwrap_or(4)
            .max(4);
        self.slots_assigned = restored;
        match self.start_republisher() {
            Ok(()) => {
                self.state = STATE_READY;
                info!(
                    "restored {} assignment(s) from {}",
                    self.slots_assigned.len(),
                    self.state_path.display()
                );
            }
            Err(error) => {
                warn!("could not republish restored assignments: {error}");
                self.state = STATE_IDLE;
            }
        }
    }

    /// Ends with `pid`; once it is gone the daemon exits and releases every pad.
    pub fn follow(&mut self, pid: u32) {
        self.follow = Some(pid);
        info!("following pid {pid}; ending when it does");
    }

    /// Whether the followed pid has gone away, checked at most every quarter second.
    fn followed_is_gone(&mut self) -> bool {
        let Some(pid) = self.follow else {
            return false;
        };
        let clock = now();
        if clock - self.last_follow_check < FOLLOW_POLL_SECONDS {
            return false;
        }
        self.last_follow_check = clock;
        !process_exists(pid)
    }

    pub fn run(&mut self, stop: &Arc<AtomicBool>) {
        while !stop.load(Ordering::Relaxed) {
            if self.followed_is_gone() {
                info!(
                    "pid {} is gone; ending with it",
                    self.follow.unwrap_or_default()
                );
                return;
            }
            let ready = match self.reactor.wait() {
                Ok(ready) => ready,
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => {
                    warn!("waiting for input: {error}");
                    continue;
                }
            };
            let items: Vec<Watched> = ready.iter().collect();
            for what in items {
                let started = Instant::now();
                match what {
                    Watched::Listener => self.on_accept(),
                    Watched::Client(fd) => self.on_client_read(fd),
                    Watched::Session(index) => self.on_session_read(index),
                    Watched::Solo => self.on_solo_read(),
                    Watched::Seating(index) => self.on_seating_read(index),
                    Watched::Source(index) => self.on_source_read(index),
                    Watched::Motion(index) => self.on_motion_read(index),
                    Watched::Dsu => self.on_dsu_read(),
                    Watched::Clone(index) => {
                        if let Some(republisher) = self.republisher.as_mut() {
                            republisher.feedback(index);
                        }
                    }
                    Watched::Tick => {
                        self.reactor.take_tick();
                        self.guarded_tick();
                    }
                    Watched::Flush => {
                        self.reactor.take_flush();
                        let next = self
                            .republisher
                            .as_mut()
                            .and_then(Republisher::flush_positions);
                        self.reactor.arm_flush(next);
                    }
                }
                let took = started.elapsed();
                if took >= SLOW_STEP {
                    let laps = if what == Watched::Tick {
                        self.tick_laps.slow()
                    } else {
                        String::new()
                    };
                    info!(
                        "slow step: {what:?} held the loop {} ms{laps}",
                        took.as_millis()
                    );
                }
            }
        }
    }

    pub fn close(&mut self) {
        self.held.release_all();
        self.close_seating();
        self.end_session();
        self.release_solo();
        self.stop_republisher();
        let fds: Vec<i32> = self.clients.keys().copied().collect();
        for fd in fds {
            self.drop_client(fd);
        }
        if let Some(listener) = self.listener.take() {
            let _ = self.reactor.unwatch(listener.as_fd());
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }

    fn on_accept(&mut self) {
        loop {
            let accepted = match self.listener.as_ref() {
                Some(listener) => listener.accept(),
                None => return,
            };
            let stream = match accepted {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(error) => {
                    warn!("accept: {error}");
                    return;
                }
            };
            if stream.set_nonblocking(true).is_err() {
                continue;
            }
            let fd = stream.as_raw_fd();
            if let Err(error) = self.reactor.watch(stream.as_fd(), Watched::Client(fd)) {
                warn!("could not watch a client: {error}");
                continue;
            }
            self.clients.insert(
                fd,
                Client {
                    stream,
                    reader: LineReader::new(),
                    connected_at: now(),
                    pending: Vec::new(),
                },
            );
            info!("client connected ({} total)", self.clients.len());
            let greeting = self.state_event();
            self.send(fd, &greeting);
        }
    }

    fn on_client_read(&mut self, fd: i32) {
        // Taken for the read and put back, so a command that reads again finds its own.
        let mut buffer = std::mem::take(&mut self.client_buffer);
        buffer.resize(65536, 0);
        self.read_client(fd, &mut buffer);
        self.client_buffer = buffer;
    }

    fn read_client(&mut self, fd: i32, buffer: &mut [u8]) {
        let read = match self.clients.get_mut(&fd) {
            Some(client) => client.stream.read(buffer),
            None => return,
        };
        let count = match read {
            Ok(0) => {
                self.drop_client(fd);
                return;
            }
            Ok(count) => count,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::Interrupted =>
            {
                return
            }
            Err(_) => {
                self.drop_client(fd);
                return;
            }
        };
        let messages = match self.clients.get_mut(&fd) {
            Some(client) => client.reader.feed(&buffer[..count]),
            None => return,
        };
        for message in messages {
            // A command's answer can drop the client; what it sent after is nobody's.
            if !self.clients.contains_key(&fd) {
                break;
            }
            self.handle_command(fd, Value::Object(message));
        }
    }

    fn drop_client(&mut self, fd: i32) {
        log::debug!(
            "dropping client {fd} (pending {})",
            self.clients.get(&fd).map(|c| c.pending.len()).unwrap_or(0)
        );
        if let Some(client) = self.clients.remove(&fd) {
            let _ = self.reactor.unwatch(client.stream.as_fd());
        }
        self.release_scope(fd);
        self.seating.client_gone(fd);
        if self.focus.as_ref().is_some_and(|focus| focus.fd == fd) {
            info!("the client that focused a player has gone; it is live again");
            self.close_focus(None);
        }
        if self.native.as_ref().is_some_and(|native| native.fd == fd) {
            self.close_native();
        }
        let left_off: Vec<u32> = self
            .ports_off
            .iter()
            .filter(|(_, holder)| **holder == fd)
            .map(|(seat, _)| *seat)
            .collect();
        if self.held_by == Some(fd) {
            info!("the client that held every seat has gone; the game hears them again");
            self.held_by = None;
            self.sync_republish_pause();
            let state = self.state_event();
            self.broadcast(&state);
        }
        if !left_off.is_empty() {
            info!("the client that switched seats {left_off:?} off has gone; they are on");
            self.ports_off.retain(|_, holder| *holder != fd);
            self.sync_republish_pause();
            let state = self.state_event();
            self.broadcast(&state);
        }
        // A session holds every pad and a modal flow holds one; neither may outlive its client.
        if self.clients.is_empty() && (self.session.is_some() || self.modal_open()) {
            info!("last client disconnected mid-session; releasing pads");
            self.cancel();
        }
    }

    fn send(&mut self, fd: i32, message: &Value) {
        match self.clients.get_mut(&fd) {
            Some(client) => client.pending.extend_from_slice(&wire::encode(message)),
            None => return,
        }
        self.flush(fd);
    }

    /// Write pending bytes.
    fn flush(&mut self, fd: i32) {
        let gone = {
            let Some(client) = self.clients.get_mut(&fd) else {
                return;
            };
            let mut written = 0;
            let mut failed = false;
            while written < client.pending.len() {
                match client.stream.write(&client.pending[written..]) {
                    Ok(0) => {
                        failed = true;
                        break;
                    }
                    Ok(count) => written += count,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
            }
            client.pending.drain(..written);
            failed || client.pending.len() > MAX_PENDING
        };
        if gone {
            self.drop_client(fd);
        }
    }

    fn flush_all(&mut self) {
        for fd in self.clients.keys().copied().collect::<Vec<_>>() {
            if self.clients.get(&fd).is_some_and(|c| !c.pending.is_empty()) {
                self.flush(fd);
            }
        }
    }

    fn broadcast(&mut self, message: &Value) {
        let fds: Vec<i32> = self.clients.keys().copied().collect();
        for fd in fds {
            self.send(fd, message);
        }
    }

    fn handle_command(&mut self, fd: i32, message: Value) {
        let name = message
            .get("cmd")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let parsed = Command::parse(&message);
        let result = catch_unwind(AssertUnwindSafe(|| match parsed {
            Ok(command) => {
                self.dispatch(fd, command);
                self.sync_republish_pause();
                None
            }
            Err(Refused::Unknown(_)) => Some(format!("unknown command {name:?}")),
            Err(refused) => Some(format!("{name:?} failed: {refused}")),
        }));
        let failure = match result {
            Ok(None) => return,
            Ok(Some(message)) => message,
            Err(panic) => {
                let what = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_else(|| "panic".to_owned());
                warn!("command {name:?} failed: {what}");
                format!("{name:?} failed: {what}")
            }
        };
        self.send(fd, &events::error(failure));
    }

    fn dispatch(&mut self, fd: i32, command: Command) {
        match command {
            Command::Begin { players } => self.begin(players.max(1) as u32),
            Command::Reset => self.reset(),
            Command::Accept => self.accept(),
            Command::Cancel => self.cancel(),
            Command::Map {
                player,
                layout,
                scope,
                strict,
            } => self.begin_mapping(as_player(player), &layout, &scope, strict),
            Command::ChooseLayout { player } => self.begin_layout_choice(as_player(player)),
            Command::ChooseScope { player } => self.begin_scope_choice(as_player(player)),
            Command::MapForGame {
                player,
                console,
                key,
                title,
            } => self.begin_game_scope_choice(as_player(player), &console, &key, &title),
            Command::ForgetPad { player } => self.forget_pad(as_player(player)),
            Command::Forget {
                player,
                scope,
                control,
            } => self.forget_binding(as_player(player), &scope, control.as_deref()),
            Command::Bindings { player, scope } => {
                let reply = self.bindings_of(as_player(player), scope.as_deref());
                self.send(fd, &reply);
            }
            Command::SkipControl => self.skip_control(),
            Command::Calibrate { player } => self.begin_calibration(as_player(player)),
            Command::ConfigureEnd => {
                if self.calibration.is_some() {
                    self.finish_calibration();
                }
                if self.choice.is_some() {
                    self.end_layout_choice();
                }
                if self.mapping.is_some() {
                    self.finish_mapping(false);
                }
            }
            Command::SetIcon { player, icon } => self.set_icon(as_player(player), &icon),
            Command::Tune {
                player,
                signature,
                request,
            } => self.tune(fd, as_player(player), &signature, &request),
            Command::Seating {
                open,
                players,
                hold,
                arrive,
            } => {
                if open {
                    self.seating.open(
                        players.clamp(1, i64::from(u16::MAX)) as u32,
                        hold,
                        arrive,
                        Some(fd),
                    );
                    info!(
                        "seating open: {} seat(s), {:.2}s hold",
                        self.seating.seats(),
                        self.seating.hold_seconds()
                    );
                    // Opening is a change in itself: look at once.
                    self.seating_gate.reset();
                    self.refresh_seating(&mut Scan::default());
                } else {
                    self.close_seating();
                    info!("seating closed");
                }
                let state = self.state_event();
                self.broadcast(&state);
            }
            Command::Unseat { player } => self.unseat(as_player(player)),
            Command::SeatPad { node } => {
                if !self.seating.summon(&node) {
                    self.broadcast(&events::error(format!("no unseated pad at {node} to seat")));
                }
            }
            Command::SeatKeyboard => self.seat_keyboard(Vec::new()),
            Command::Reserve { players } => self.reserve_seats(players),
            Command::Identity { mode } => self.set_identity(&mode),
            Command::Slots(change) => self.set_slots(&change),
            Command::Scope {
                console,
                game,
                lease,
            } => {
                if lease {
                    self.lease_scope(fd);
                }
                remember_game(&console, &game);
                self.set_scope(console, game);
            }
            Command::Focus {
                player,
                open,
                scope,
            } => {
                if open {
                    self.open_focus(fd, as_player(player), scope);
                } else {
                    self.close_focus(Some(as_player(player)));
                }
            }
            Command::Move { player, to } => self.move_seat(as_player(player), as_player(to)),
            Command::Native { open, scope } => {
                if open {
                    self.open_native(fd, scope);
                } else {
                    self.close_native();
                }
            }
            Command::Port { player, open } => self.switch_port(fd, as_player(player), open),
            Command::Hold { open } => self.switch_hold(fd, open),
            Command::Rumble { player, on } => self.switch_rumble(as_player(player), on),
            Command::Bind {
                player,
                control,
                scope,
                add,
                strict,
            } => self.begin_bind(as_player(player), &control, &scope, add, strict),
            Command::Status => {
                let state = self.state_event();
                self.send(fd, &state);
                let lines = events::sdl_mapping(&self.sdl_lines);
                self.send(fd, &lines);
            }
        }
    }

    fn begin(&mut self, players: u32) {
        self.release_solo();
        if self.focus.is_some() {
            self.close_focus(None);
        }
        self.stop_republisher();
        self.end_session();

        let pads = discover();
        if pads.is_empty() {
            self.broadcast(&events::error("no joypads found"));
            return;
        }
        self.icon_overrides = runtime::load_icon_overrides();

        // Seating must release pads before session grabs them.
        for source in self.seating.sources() {
            let _ = self.reactor.unwatch(source.as_fd());
        }
        self.seating.refresh(Vec::new(), now());
        let session = match Session::open(pads) {
            Ok(session) => session,
            Err(error) => {
                self.broadcast(&events::error(error.to_string()));
                self.resume_republishing();
                let state = self.state_event();
                self.broadcast(&state);
                return;
            }
        };
        for (index, source) in session.sources().iter().enumerate() {
            if let Err(error) = self.reactor.watch(source.as_fd(), Watched::Session(index)) {
                warn!("could not watch session pad {index}: {error}");
            }
        }
        let count = session.len();
        let grab_failures = session.grab_failures.clone();
        self.session = Some(session);
        self.calibration = None;
        self.choice = None;
        self.mapping = None;
        self.slots = players;
        self.confirm.clear();
        self.last_progress.clear();
        self.last_confirm = 0.0;
        self.state = STATE_ASSIGNING;
        info!(
            "session open: {count} pad(s), {} slot(s), {} already assigned",
            self.slots,
            self.slots_assigned.len()
        );
        if !grab_failures.is_empty() {
            warn!(
                "session: {} pad(s) not grabbed exclusively ({}) -- presses also reach the front-end",
                grab_failures.len(),
                grab_failures.join(", ")
            );
        }
        self.broadcast(&events::pads(count));
        let state = self.state_event();
        self.broadcast(&state);
    }

    fn resume_republishing(&mut self) {
        if self.republisher.is_none() && !self.slots_assigned.is_empty() {
            if let Err(error) = self.start_republisher() {
                warn!("could not resume republishing: {error}");
            }
        }
        self.state = if self.republisher.is_some() {
            STATE_READY
        } else {
            STATE_IDLE
        };
    }

    fn reset(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        session.reset();
        self.confirm.clear();
        let state = self.state_event();
        self.broadcast(&state);
    }

    fn cancel(&mut self) {
        let had_session = self.session.is_some();
        if let Some(session) = &self.session {
            info!(
                "session cancelled after {} claim(s)",
                session.claims().len()
            );
        }
        if self.choice.is_some() {
            self.end_layout_choice();
        }
        if self.mapping.is_some() {
            self.finish_mapping(false);
        }
        self.end_session();
        self.calibration = None;
        if had_session {
            self.resume_republishing();
        }
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// Drops one seat, or every seat for player 0.
    fn unseat(&mut self, player: u32) {
        if self.session.is_some() {
            self.broadcast(&events::error("a session is open; cancel it first"));
            return;
        }
        if self.modal_open() {
            self.broadcast(&events::error(
                "a controller is being set up; finish that first",
            ));
            return;
        }
        let targets: Vec<u32> = self
            .taken_seats()
            .into_iter()
            .filter(|seat| player == 0 || *seat == player)
            .collect();
        if targets.is_empty() {
            let why = if player == 0 {
                "nobody is seated".to_owned()
            } else {
                format!("no controller assigned to player {player}")
            };
            self.broadcast(&events::error(why));
            return;
        }
        let removed: Vec<Slot> = self
            .slots_assigned
            .iter()
            .filter(|slot| targets.contains(&slot.player))
            .cloned()
            .collect();
        self.slots_assigned
            .retain(|slot| !targets.contains(&slot.player));
        self.away.retain(|entry| !targets.contains(&entry.player));
        if self
            .keyboard_seat
            .is_some_and(|seat| targets.contains(&seat))
        {
            info!(
                "player {}: the keyboard unseated",
                self.keyboard_seat.unwrap_or_default()
            );
            self.keyboard_seat = None;
            self.keyboard_nodes.clear();
        }
        for slot in &removed {
            self.seating.turn_away(&slot.pad);
            self.attached
                .live
                .remove(&profiles::signature_of(&slot.pad));
            info!("player {}: unseated {}", slot.player, clean(&slot.pad.name));
        }
        for seat in targets
            .iter()
            .filter(|seat| !removed.iter().any(|slot| slot.player == **seat))
        {
            info!("player {seat}: unseated (was away)");
        }
        self.close_focus_on(&targets);
        self.leave_republisher(&targets);
        self.replace_left_slots(&targets);
        if self.slots_assigned.is_empty() {
            // Fixed slots are still there to be bound, seated or not.
            self.stop_republisher();
            self.rewrite_consumers();
            self.state = STATE_IDLE;
        } else {
            if self.republisher.is_none() {
                if let Err(error) = self.start_republisher() {
                    warn!("could not republish after unseating: {error}");
                }
            } else {
                self.rewrite_consumers();
            }
            self.state = if self.republisher.is_some() {
                STATE_READY
            } else {
                STATE_IDLE
            };
        }
        self.save_assignments();
        for slot in &removed {
            let event =
                self.controller_event(announce::ACTION_REMOVED, slot.player, &slot.pad, "unseated");
            self.broadcast(&event);
        }
        self.refresh_seating(&mut Scan::default());
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// Takes the seats `left` out of the republisher; every other seat keeps its
    /// clone and its source as they are, so a game playing on them notices nothing.
    fn leave_republisher(&mut self, left: &[u32]) {
        let Some(republisher) = self.republisher.as_mut() else {
            return;
        };
        for vpad in &republisher.pads {
            let _ = self.reactor.unwatch(vpad.source.as_fd());
            let _ = self.reactor.unwatch(vpad.clone.asked_fd());
            if let Some(sensor) = vpad.sensor.as_ref() {
                let _ = self.reactor.unwatch(sensor.as_fd());
            }
        }
        let mut gone = Vec::new();
        while let Some(at) = republisher
            .pads
            .iter()
            .position(|vpad| left.contains(&vpad.player))
        {
            gone.extend(republisher.remove(at));
        }
        for (index, vpad) in republisher.pads.iter().enumerate() {
            let watched = self
                .reactor
                .watch(vpad.source.as_fd(), Watched::Source(index))
                .and_then(|()| {
                    self.reactor
                        .watch(vpad.clone.asked_fd(), Watched::Clone(index))
                });
            if let Err(error) = watched {
                warn!(
                    "player {}: could not watch its pad again: {error}",
                    vpad.player
                );
            }
            if let Some(sensor) = vpad.sensor.as_ref() {
                if let Err(error) = self.reactor.watch(sensor.as_fd(), Watched::Motion(index)) {
                    warn!(
                        "player {}: could not watch its motion sensor again: {error}",
                        vpad.player
                    );
                }
            }
        }
        if republisher.pads.is_empty() {
            self.republisher = None;
        }
        // A fixed slot's clone outlives its pad: back to waiting, quiet, at its node.
        let standing = self.slot_policy.standing();
        let mut kept: BTreeMap<u32, clone::Reserved> = BTreeMap::new();
        for vpad in gone {
            let player = vpad.player;
            if player > standing {
                continue;
            }
            let mut device = vpad.into_reserved();
            if let Err(error) = clone::quiet(&mut device.device) {
                warn!("slot {player}: could not quiet its clone: {error}");
            }
            kept.insert(player, device);
        }
        let nodes = clone::nodes_of(&mut kept);
        for (player, device) in kept {
            match nodes.get(&player) {
                Some(node) => {
                    self.reserved_nodes.insert(player, node.clone());
                    self.reserved.insert(player, device);
                }
                None => warn!("slot {player}: its clone has no node; it is made again"),
            }
        }
        self.sync_republish_pause();
    }

    /// Replaces the fixed slots that `left` vacated, according to the leave policy.
    fn replace_left_slots(&mut self, left: &[u32]) {
        let standing = self.slot_policy.standing();
        if standing == 0 || self.slot_policy.on_leave == slots::OnLeave::Stay {
            return;
        }
        for player in left.iter().filter(|player| **player <= standing) {
            if self.reserved.remove(player).is_some() {
                info!("slot {player}: destroyed as its player left, and made again");
            }
            self.reserved_nodes.remove(player);
        }
        self.fill_reserved(standing);
    }

    fn accept(&mut self) {
        let claims: Vec<Slot> = match &self.session {
            Some(session) => session
                .claimed_pads()
                .into_iter()
                .map(|(player, pad)| Slot {
                    player,
                    pad: pad.clone(),
                })
                .collect(),
            None => Vec::new(),
        };
        if claims.is_empty() {
            self.broadcast(&events::error("nothing assigned yet"));
            return;
        }
        self.slots_assigned = claims;
        // A new roster is every seat changing hands.
        self.ports_off.clear();
        self.end_session();
        self.save_assignments();
        if let Err(error) = self.start_republisher() {
            warn!("could not start republishing: {error}");
            self.broadcast(&events::error(format!(
                "a controller went away before it could be published: {error}"
            )));
        }
        self.state = if self.republisher.is_some() {
            STATE_READY
        } else {
            STATE_IDLE
        };
        let accepted = events::accepted(self.players_payload());
        self.broadcast(&accepted);
        let state = self.state_event();
        self.broadcast(&state);
    }

    fn end_session(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        for source in session.sources() {
            let _ = self.reactor.unwatch(source.as_fd());
        }
        drop(session);
        self.confirm.clear();
    }

    fn pad_for_player(&self, player: u32) -> Option<Pad> {
        if let Some(session) = &self.session {
            if let Some(pad) = session.claimed_pads().get(&player) {
                return Some((*pad).clone());
            }
        }
        self.slots_assigned
            .iter()
            .find(|slot| slot.player == player)
            .map(|slot| slot.pad.clone())
    }

    fn session_pad(&self, player: u32, what: &str) -> Result<(Pad, usize), Value> {
        let Some(session) = &self.session else {
            return Err(events::error(format!("{what} needs an open session")));
        };
        let Some(pad) = self.pad_for_player(player) else {
            return Err(events::error(format!(
                "no controller assigned to player {player}"
            )));
        };
        let Some(index) = session.index_of(&pad.path) else {
            return Err(events::error("controller is no longer open"));
        };
        Ok((pad, index))
    }

    /// A player's pad, open for a modal flow, however it must be reached.
    fn modal_pad(&mut self, player: u32, what: &str) -> Result<(Pad, Opened), Value> {
        if self.session.is_some() {
            return self
                .session_pad(player, what)
                .map(|(pad, index)| (pad, Opened::Session(index)));
        }
        let Some(pad) = self.pad_for_player(player) else {
            return Err(events::error(format!(
                "no controller assigned to player {player}"
            )));
        };
        let published = self.republisher.as_ref().and_then(|republisher| {
            republisher
                .pads
                .iter()
                .position(|vpad| vpad.pad.path == pad.path && !vpad.gone)
        });
        if let Some(index) = published {
            return Ok((pad, Opened::Published(index)));
        }
        if self
            .solo
            .as_ref()
            .is_some_and(|solo| solo.pad.path == pad.path)
        {
            return Ok((pad, Opened::Solo));
        }
        self.release_solo();
        let source = clone::open_source(&pad, true).map_err(|error| {
            events::error(format!(
                "{what}: could not open {}: {error}",
                clean(&pad.name)
            ))
        })?;
        if let Err(error) = self.reactor.watch(source.as_fd(), Watched::Solo) {
            return Err(events::error(format!(
                "{what}: could not watch {}: {error}",
                clean(&pad.name)
            )));
        }
        info!(
            "player {player}: {} grabbed on its own for {what}",
            clean(&pad.name)
        );
        self.solo = Some(Solo {
            pad: pad.clone(),
            source,
            buffer: Vec::with_capacity(64),
        });
        Ok((pad, Opened::Solo))
    }

    fn opened_source(&mut self, opened: Opened) -> Option<&mut Source> {
        match opened {
            Opened::Session(index) => self
                .session
                .as_mut()
                .and_then(|session| session.source_mut(index)),
            Opened::Published(index) => self
                .republisher
                .as_mut()
                .and_then(|republisher| republisher.pads.get_mut(index))
                .map(|vpad| &mut vpad.source),
            Opened::Solo => self.solo.as_mut().map(|solo| &mut solo.source),
        }
    }

    fn modal_open(&self) -> bool {
        self.mapping.is_some() || self.choice.is_some() || self.calibration.is_some()
    }

    /// The pads modal flows are reading right now.
    fn modal_paths(&self) -> [Option<&Path>; 3] {
        [
            self.mapping.as_ref().map(|modal| modal.pad_path.as_path()),
            self.choice.as_ref().map(|modal| modal.pad_path.as_path()),
            self.calibration
                .as_ref()
                .map(|run| Path::new(run.pad_path.as_str())),
        ]
    }

    /// Whether a modal flow is reading the pad at `path`.
    fn modal_reads(&self, path: &Path) -> bool {
        self.modal_paths().into_iter().flatten().any(|p| p == path)
    }

    /// Let go of a pad grabbed on its own; dropping the descriptor ungrabs it.
    fn release_solo(&mut self) {
        let Some(solo) = self.solo.take() else {
            return;
        };
        let _ = self.reactor.unwatch(solo.source.as_fd());
        info!("{} released", clean(&solo.pad.name));
        drop(solo);
    }

    fn held_keys(&mut self, opened: Opened) -> BTreeSet<u16> {
        self.opened_source(opened)
            .map(|source| source.held_keys().into_iter().collect())
            .unwrap_or_default()
    }

    /// Get axis ranges and resting positions.
    fn absolute_ranges(
        &mut self,
        opened: Opened,
        pad: &Pad,
    ) -> BTreeMap<u16, danstick_core::sdl::AxisSpan> {
        let calibrated = profiles::load(pad, None)
            .map(|profile| profile.axes)
            .unwrap_or_default();
        let spans = self
            .opened_source(opened)
            .map(|source| source.axis_spans())
            .unwrap_or_default()
            .into_iter()
            .map(|(code, span)| {
                let rest = if span.minimum <= span.rest && span.rest <= span.maximum {
                    span.rest
                } else {
                    (span.minimum + span.maximum).div_euclid(2)
                };
                (
                    code,
                    danstick_core::sdl::AxisSpan::new(span.minimum, span.maximum, rest),
                )
            })
            .collect();
        capture::calibrated_rests(spans, &calibrated)
    }

    /// Where each axis sits right now, as the pad reports it.
    fn axis_values(&mut self, opened: Opened) -> BTreeMap<u16, i32> {
        self.opened_source(opened)
            .map(|source| source.axis_spans())
            .unwrap_or_default()
            .into_iter()
            .map(|(code, span)| (code, span.rest))
            .collect()
    }

    fn begin_calibration(&mut self, player: u32) {
        let (pad, opened) = match self.modal_pad(player, "calibration") {
            Ok(found) => found,
            Err(event) => {
                self.broadcast(&event);
                return;
            }
        };
        let declared = self
            .opened_source(opened)
            .map(|source| source.declared_axes())
            .unwrap_or_default();
        let axes: BTreeMap<u16, danstick_core::calibration::Declared> = declared
            .into_iter()
            .filter(|(code, axis)| axis.calibratable(*code))
            .collect();
        let name = clean(&pad.name);
        if axes.is_empty() {
            publish::store_calibration(&pad, BTreeMap::new());
            let mut run = CalibrationRun::new(
                player,
                pad.path.display().to_string(),
                BTreeMap::new(),
                now(),
            );
            run.begin_phase(Phase::Icon, now());
            self.calibration = Some(run);
            self.confirm.clear();
            self.broadcast(&events::calibration(
                Phase::Icon.as_str(),
                1.0,
                player,
                Some(&name),
                Some(0),
            ));
            return;
        }
        let run = CalibrationRun::new(player, pad.path.display().to_string(), axes, now());
        self.calibration = Some(run);
        self.confirm.clear();
        self.emit_calibration();
    }

    fn emit_calibration(&mut self) {
        let Some(run) = &self.calibration else {
            return;
        };
        let name = self
            .pad_for_player(run.player)
            .map(|pad| clean(&pad.name))
            .unwrap_or_default();
        let event = events::calibration(
            run.phase.as_str(),
            run.fraction(now()),
            run.player,
            Some(&name),
            None,
        );
        self.broadcast(&event);
    }

    fn tick_calibration(&mut self) {
        let Some(run) = self.calibration.as_mut() else {
            return;
        };
        match run.tick(now()) {
            Step::Quiet => {}
            Step::Progress | Step::Advanced => self.emit_calibration(),
            Step::Measured(axes) => {
                let player = run.player;
                let count = axes.len();
                if let Some(pad) = self.pad_for_player(player) {
                    publish::store_calibration(&pad, axes);
                }
                self.broadcast(&events::calibration(
                    Phase::Icon.as_str(),
                    1.0,
                    player,
                    None,
                    Some(count),
                ));
            }
        }
    }

    fn finish_calibration(&mut self) {
        let run = self.calibration.take();
        self.confirm.clear();
        self.last_confirm = 0.0;
        let player = run.map(|r| r.player).unwrap_or(0);
        self.broadcast(&events::calibration("done", 1.0, player, None, None));
        let state = self.state_event();
        self.broadcast(&state);
    }

    fn begin_layout_choice(&mut self, player: u32) {
        let (pad, opened) = match self.modal_pad(player, "choosing a layout") {
            Ok(found) => found,
            Err(event) => {
                self.broadcast(&event);
                return;
            }
        };
        let axes = self.absolute_ranges(opened, &pad);
        let held = self.held_keys(opened);
        let stored = publish::stored_layout(&pad);
        let guess = if stored.is_empty() {
            publish::icon_for(&pad, &self.icon_overrides).to_owned()
        } else {
            stored
        };
        let options = capture::layout_options(&publish::mapped_layouts(&pad));
        let mut chooser = Chooser::new(
            player,
            options,
            capture::ChoiceKind::Layout,
            "Which controller is this?".to_owned(),
            axes,
            held,
        );
        chooser.move_by(danstick_core::layout::index_of(&guess) as i32);
        self.confirm.clear();
        self.broadcast(&events::layout_choice(&chooser));
        self.choice = Some(Modal {
            run: chooser,
            pad_path: pad.path,
        });
    }

    fn begin_scope_choice(&mut self, player: u32) {
        let (pad, opened) = match self.modal_pad(player, "choosing a scope") {
            Ok(found) => found,
            Err(event) => {
                self.broadcast(&event);
                return;
            }
        };
        let scopes: BTreeSet<String> = profiles::load(&pad, None)
            .map(|profile| profile.mappings.keys().cloned().collect())
            .unwrap_or_default();
        let stored = publish::stored_layout(&pad);
        let guess = if stored.is_empty() {
            publish::icon_for(&pad, &self.icon_overrides).to_owned()
        } else {
            stored
        };
        let recent: Vec<capture::RecentGame> = runtime::read_recent_games()
            .into_iter()
            .map(|game| (game.console, game.key, game.title))
            .collect();
        let options = capture::scope_options(&scopes, &guess, &recent);
        let axes = self.absolute_ranges(opened, &pad);
        let held = self.held_keys(opened);
        self.pending_scope.clear();
        let chooser = Chooser::new(
            player,
            options,
            capture::ChoiceKind::Scope,
            "What is this mapping for?".to_owned(),
            axes,
            held,
        );
        self.confirm.clear();
        self.broadcast(&events::layout_choice(&chooser));
        self.choice = Some(Modal {
            run: chooser,
            pad_path: pad.path,
        });
    }

    fn begin_game_scope_choice(&mut self, player: u32, console: &str, key: &str, title: &str) {
        let (pad, opened) = match self.modal_pad(player, "mapping") {
            Ok(found) => found,
            Err(event) => {
                self.broadcast(&event);
                return;
            }
        };
        let scopes: BTreeSet<String> = profiles::load(&pad, None)
            .map(|profile| profile.mappings.keys().cloned().collect())
            .unwrap_or_default();
        let options = capture::game_scope_options(console, key, title, &scopes);
        if options.is_empty() {
            self.broadcast(&events::error("no console known for this game"));
            return;
        }
        let axes = self.absolute_ranges(opened, &pad);
        let held = self.held_keys(opened);
        self.pending_scope.clear();
        let chooser = Chooser::new(
            player,
            options,
            capture::ChoiceKind::Scope,
            if title.is_empty() {
                "What is this mapping for?".to_owned()
            } else {
                format!("Map for {title}?")
            },
            axes,
            held,
        );
        self.confirm.clear();
        self.broadcast(&events::layout_choice(&chooser));
        self.choice = Some(Modal {
            run: chooser,
            pad_path: pad.path,
        });
    }

    fn choice_confirmed(&mut self) {
        let Some(modal) = self.choice.take() else {
            return;
        };
        let player = modal.run.player;
        let chosen = modal.run.chosen().to_owned();
        let layout = modal.run.chosen_layout().to_owned();
        let kind = modal.run.kind;
        self.choice = Some(modal);
        self.end_layout_choice();

        if kind == capture::ChoiceKind::Layout {
            let scope = std::mem::take(&mut self.pending_scope);
            self.begin_mapping(player, &chosen, &scope, false);
            return;
        }
        self.pending_scope = chosen.clone();
        if chosen == scope::UNIVERSAL {
            self.begin_layout_choice(player);
        } else {
            self.begin_mapping(player, &layout, &chosen, false);
        }
    }

    fn end_layout_choice(&mut self) {
        let modal = self.choice.take();
        self.confirm.clear();
        self.last_confirm = 0.0;
        self.broadcast(&events::layout_choice_ended(modal.as_ref().map(|m| &m.run)));
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// Drops one control's stored inputs under `scope`, or that scope's whole walk; no picker.
    fn forget_binding(&mut self, player: u32, scope: &str, control: Option<&str>) {
        let wanted = match control.map(str::parse::<danstick_core::Control>) {
            None => None,
            Some(Ok(wanted)) => Some(wanted),
            Some(Err(_)) => {
                self.broadcast(&events::error(format!(
                    "no control called {:?}",
                    control.unwrap_or_default()
                )));
                return;
            }
        };
        let Some(pad) = self.pad_for_player(player) else {
            self.broadcast(&events::error(format!(
                "no controller assigned to player {player}"
            )));
            return;
        };
        if !publish::forget_binding(&pad, scope, wanted) {
            self.broadcast(&events::error(format!(
                "player {player} has nothing stored for {} under {scope:?}",
                wanted.map_or("a walk".to_owned(), |control| control.to_string())
            )));
            return;
        }
        info!(
            "player {player}: forgot {} under {scope:?} on {}",
            wanted.map_or("the walk".to_owned(), |control| control.to_string()),
            clean(&pad.name)
        );
        self.remap_clone(player);
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// A seat's inputs per control under `scope`, or the scope its clone is driven by.
    fn bindings_of(&self, player: u32, scope: Option<&str>) -> serde_json::Value {
        let Some(pad) = self.pad_for_player(player) else {
            return events::error(format!("no controller assigned to player {player}"));
        };
        // An empty scope shows what the clone falls back to, not nothing.
        let in_play = publish::in_play(&pad, &self.playing.console, &self.playing.game);
        let (asked, (scope, mapping)) = match scope {
            Some(asked) => {
                let profile = profiles::load(&pad, None).unwrap_or_default();
                let found = danstick_core::report::fallback(asked, &self.playing.console)
                    .into_iter()
                    .find_map(|key| profile.usable(&key).cloned().map(|m| (key, m)))
                    .unwrap_or_else(|| (asked.to_owned(), Default::default()));
                (asked.to_owned(), found)
            }
            // The pad's own controls are reported as its own, not as a walk.
            None if in_play.own => (
                in_play.scope.clone(),
                (in_play.scope.clone(), Default::default()),
            ),
            None => (
                in_play.scope.clone(),
                (in_play.scope.clone(), in_play.mapping.clone()),
            ),
        };
        danstick_core::report::bindings(
            player,
            &asked,
            &scope,
            &mapping,
            &self.own_bindings(player),
            in_play.own,
        )
    }

    fn forget_pad(&mut self, player: u32) {
        let Some(pad) = self.pad_for_player(player) else {
            self.broadcast(&events::error(format!(
                "no controller assigned to player {player}"
            )));
            return;
        };
        let removed = profiles::forget(&pad, None);
        let signature = profiles::signature_of(&pad);
        if self.prompted.remove(&signature) {
            self.save_prompted();
        }
        info!(
            "player {player}: forgot {} ({})",
            clean(&pad.name),
            if removed {
                "profile removed"
            } else {
                "nothing stored"
            }
        );
        self.begin_layout_choice(player);
    }

    fn begin_mapping(&mut self, player: u32, layout_id: &str, scope: &str, strict: bool) {
        let (pad, opened) = match self.modal_pad(player, "mapping") {
            Ok(found) => found,
            Err(event) => {
                self.broadcast(&event);
                return;
            }
        };
        let chosen = if layout_id.is_empty() {
            publish::icon_for(&pad, &self.icon_overrides).to_owned()
        } else {
            layout_id.to_owned()
        };
        let layout = danstick_core::layout::for_icon(&chosen);
        let mut keys: Vec<u16> = self
            .opened_source(opened)
            .map(|source| source.capabilities().0)
            .unwrap_or_default();
        keys.sort_unstable();
        let axes = self.absolute_ranges(opened, &pad);
        let held = self.held_keys(opened);
        let values = self.axis_values(opened);
        let stored = publish::stored_mapping(&pad, scope, &layout.id);
        let run = MappingRun::new(player, layout, keys, scope.to_owned(), axes, held)
            .seeded(&stored)
            .opened_at(&values)
            .settles()
            .strict(strict);
        self.pending_scope.clear();
        self.confirm.clear();
        self.last_finish = 0.0;
        info!(
            "mapping {} as {} for scope {scope:?}{}",
            clean(&pad.name),
            layout.id,
            if stored.is_empty() {
                String::new()
            } else {
                format!(", starting from {} stored control(s)", stored.len())
            }
        );
        self.broadcast(&events::mapping(&run));
        self.mapping = Some(Modal {
            run,
            pad_path: pad.path,
        });
    }

    fn skip_control(&mut self) {
        let Some(modal) = self.mapping.as_mut() else {
            return;
        };
        modal.run.skip(now());
        let event = events::mapping(&modal.run);
        let finished = modal.run.finished();
        self.broadcast(&event);
        if finished {
            self.finish_mapping(true);
        }
    }

    /// Captures the next press onto one control, replacing its binding or adding to it with `add`.
    fn begin_bind(&mut self, player: u32, control: &str, scope: &str, add: bool, strict: bool) {
        let Ok(wanted) = control.parse::<danstick_core::Control>() else {
            self.broadcast(&events::error(format!("no control called {control:?}")));
            return;
        };
        let (pad, opened) = match self.modal_pad(player, "binding") {
            Ok(found) => found,
            Err(event) => {
                self.broadcast(&event);
                return;
            }
        };
        let current = self.mapping_in_play(&pad);
        let chosen = if current.layout.is_empty() {
            publish::icon_for(&pad, &self.icon_overrides).to_owned()
        } else {
            current.layout.clone()
        };
        let layout = danstick_core::layout::for_icon(&chosen);
        let mut keys: Vec<u16> = self
            .opened_source(opened)
            .map(|source| source.capabilities().0)
            .unwrap_or_default();
        keys.sort_unstable();
        let axes = self.absolute_ranges(opened, &pad);
        let held = self.held_keys(opened);
        let values = self.axis_values(opened);
        let stored = publish::stored_mapping(&pad, scope, &layout.id);
        let run = MappingRun::new(player, layout, keys, scope.to_owned(), axes, held)
            .seeded(&stored)
            .opened_at(&values)
            .settles()
            .strict(strict);
        let Some(mut run) = run.only(wanted) else {
            self.release_solo();
            self.broadcast(&events::error(format!(
                "the {} layout has no {control}",
                layout.id
            )));
            return;
        };
        if add {
            run = run.adding();
        }
        self.pending_scope.clear();
        self.confirm.clear();
        self.last_finish = 0.0;
        info!(
            "player {player}: binding {control} on {} ({}){}",
            clean(&pad.name),
            layout.id,
            if add { ", as a second input" } else { "" }
        );
        self.broadcast(&events::mapping(&run));
        self.mapping = Some(Modal {
            run,
            pad_path: pad.path,
        });
    }

    fn finish_mapping(&mut self, store: bool) {
        let modal = self.mapping.take();
        self.confirm.clear();
        self.last_confirm = 0.0;
        self.pending_scope.clear();
        if self.last_finish != 0.0 {
            self.last_finish = 0.0;
            if let Some(modal) = &modal {
                self.broadcast(&events::finish(modal.run.player, 0.0));
            }
        }
        let asked = store;
        let store = asked
            && modal
                .as_ref()
                .is_some_and(|modal| modal.run.add || modal.run.worth_keeping());
        if let Some(modal) = &modal {
            if store && modal.run.add {
                // One press, one more input for one control; nothing else moves.
                if let (Some(control), Some(pad)) =
                    (modal.run.single(), self.pad_for_player(modal.run.player))
                {
                    let own = self.own_bindings(modal.run.player);
                    if own.is_empty() {
                        warn!(
                            "player {}: no published pad to start the walk from; the input is not added",
                            modal.run.player
                        );
                    } else if let Some(binding) = modal.run.bindings().get(&control) {
                        publish::add_binding(
                            &pad,
                            &modal.run.layout.id,
                            &own,
                            control,
                            *binding,
                            &modal.run.scope,
                        );
                        info!(
                            "player {}: {control} on {} answers to one more input",
                            modal.run.player,
                            clean(&pad.name)
                        );
                    }
                }
            } else if asked && !store {
                warn!(
                    "player {}: the walk ended with {} control(s), too few to drive a menu; \
                     nothing saved, the previous mapping stays",
                    modal.run.player,
                    modal.run.bindings().len()
                );
                self.broadcast(&events::error(format!(
                    "walk ended after {} control(s); not saved: it needs A, B and four directions",
                    modal.run.bindings().len()
                )));
            } else if store && !modal.run.bindings().is_empty() {
                if let Some(pad) = self.pad_for_player(modal.run.player) {
                    let missing = publish::store_mapping(
                        &pad,
                        &modal.run.layout.id,
                        modal.run.bindings(),
                        &modal.run.scope,
                    );
                    info!(
                        "mapped {} for scope {:?}: {} control(s){}",
                        clean(&pad.name),
                        modal.run.scope,
                        modal.run.bindings().len(),
                        if missing.is_empty() {
                            String::new()
                        } else {
                            format!("; {} unmapped: {}", missing.len(), missing.join(", "))
                        }
                    );
                }
            }
        }
        if store {
            if let Some(player) = modal.as_ref().map(|modal| modal.run.player) {
                self.remap_clone(player);
            }
        }
        self.broadcast(&events::mapping_done(modal.as_ref().map(|m| &m.run), store));
        let state = self.state_event();
        self.broadcast(&state);
    }

    fn set_icon(&mut self, player: u32, icon: &str) {
        if !danstick_core::icons::known(icon) {
            self.broadcast(&events::error(format!("unknown icon {icon:?}")));
            return;
        }
        let Some(pad) = self.pad_for_player(player) else {
            return;
        };
        publish::store_icon(&pad, icon);
        if self
            .calibration
            .as_ref()
            .is_some_and(|run| run.player == player)
        {
            self.finish_calibration();
        } else {
            let state = self.state_event();
            self.broadcast(&state);
        }
    }

    fn tune(&mut self, fd: i32, player: u32, signature: &str, request: &Request) {
        let pad = match self.pad_for_player(player).or_else(|| {
            (!signature.is_empty())
                .then(|| pad::discover(pad::Filter::default()).unwrap_or_default())
                .and_then(|pads| {
                    pads.into_iter()
                        .find(|pad| profiles::signature_of(pad) == signature)
                })
        }) {
            Some(pad) => pad,
            None => {
                self.send(
                    fd,
                    &events::error(if player > 0 {
                        format!("player {player} has no controller")
                    } else {
                        format!("no controller with signature {signature:?} is plugged in")
                    }),
                );
                return;
            }
        };
        let declared: Vec<u16> = self
            .republisher
            .as_ref()
            .and_then(|republisher| {
                republisher
                    .pads
                    .iter()
                    .find(|vpad| vpad.pad.path == pad.path)
                    .map(|vpad| vpad.declared.keys().copied().collect())
            })
            .or_else(|| {
                clone::open_source(&pad, false)
                    .ok()
                    .map(|source| source.declared_axes().keys().copied().collect())
            })
            .unwrap_or_default();
        if request.deadzone_all.is_some() && declared.is_empty() {
            self.send(
                fd,
                &events::error(format!(
                    "{}: could not read its axes to set a deadzone on them",
                    clean(&pad.name)
                )),
            );
            return;
        }
        let tuning = request.apply(&publish::tuning_for(&pad), &declared);
        if let Err(error) = publish::store_tuning(&pad, tuning.clone()) {
            self.send(
                fd,
                &events::error(format!(
                    "could not save tuning for {}: {error}",
                    clean(&pad.name)
                )),
            );
            return;
        }
        info!("tuned {}: {tuning:?}", clean(&pad.name));
        // Swap into running clone; rebuilding would disconnect games.
        if let Some(republisher) = self.republisher.as_mut() {
            if let Some(index) = republisher
                .pads
                .iter()
                .position(|vpad| vpad.pad.path == pad.path)
            {
                republisher.retune(index, tuning.clone());
            }
        }
        let seat = self
            .slots_assigned
            .iter()
            .find(|slot| slot.pad.path == pad.path)
            .map(|slot| slot.player)
            .unwrap_or(0);
        self.broadcast(&events::tuned(seat, &profiles::signature_of(&pad), &tuning));
    }

    fn on_session_read(&mut self, index: usize) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let raw = session.read(index);
        if session.is_gone(index) {
            // A dead node reports readable forever; stop asking.
            if let Some(source) = session.sources().get(index) {
                let _ = self.reactor.unwatch(source.as_fd());
            }
            let count = session.present();
            self.broadcast(&events::pads(count));
            return;
        }
        if raw.is_empty() {
            return;
        }
        let pad_path = session.pads.get(index).map(|pad| pad.path.clone());
        let claimed = session.is_claimed(index);
        let clock = now();
        for event in &raw {
            if let Some(path) = &pad_path {
                self.feed_modal(path, *event, clock);
            }
        }
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if claimed {
            if let Some(path) = &pad_path {
                let path = path.display().to_string();
                for event in raw.iter().filter(|e| e.is_press_or_release()) {
                    self.confirm.feed(&path, event.code, event.value, clock);
                }
            }
            return;
        }
        for event in &raw {
            session
                .assigner
                .feed(index, event.kind, event.code, event.value, clock);
        }
    }

    fn feed_modal(&mut self, pad_path: &Path, event: Raw, clock: f64) {
        if let Some(run) = self.calibration.as_mut() {
            if run.pad_path == pad_path.display().to_string() {
                run.feed(event.kind, event.code, event.value);
            }
        }
        if !event.is_input() {
            return;
        }
        let capture_event = capture::Event {
            kind: event.kind,
            code: event.code,
            value: event.value,
        };
        if let Some(modal) = self.choice.as_mut() {
            if modal.pad_path == pad_path && modal.run.feed(capture_event, clock) {
                if modal.run.confirmed() {
                    self.choice_confirmed();
                } else {
                    let update = events::layout_choice(&modal.run);
                    self.broadcast(&update);
                }
            }
        }
        let pressed = self
            .mapping
            .as_ref()
            .filter(|modal| modal.pad_path == pad_path)
            .map(|modal| (modal.run.player, modal.run.describe(capture_event)));
        if let Some((player, Some(pressed))) = pressed {
            let event = events::input(player, pressed);
            if self.last_input.as_ref() != Some(&event) {
                self.last_input = Some(event.clone());
                self.broadcast(&event);
            }
        }
        if let Some(modal) = self.mapping.as_mut() {
            if modal.pad_path == pad_path {
                let before = modal.run.conflict();
                let outcome = modal.run.feed(capture_event, clock);
                if outcome == Outcome::Finished {
                    self.finish_by_hold();
                } else if outcome.advanced() {
                    let update = events::mapping(&modal.run);
                    let finished = modal.run.finished();
                    self.broadcast(&update);
                    if finished {
                        self.finish_mapping(true);
                    }
                } else if modal.run.conflict().is_some() && modal.run.conflict() != before {
                    let update = events::mapping(&modal.run);
                    self.broadcast(&update);
                }
            }
        }
    }

    /// The finish hold reached its tier: the ring is full, keep what is bound.
    fn finish_by_hold(&mut self) {
        let Some(player) = self.mapping.as_ref().map(|modal| modal.run.player) else {
            return;
        };
        info!("player {player}: finished the wizard from the pad");
        self.last_finish = 1.0;
        self.broadcast(&events::finish(player, 1.0));
        self.last_finish = 0.0;
        self.finish_mapping(true);
    }

    /// Time passing under the wizard: the finish hold fills, and ends the run when full.
    fn tick_mapping(&mut self, clock: f64) {
        let Some(modal) = self.mapping.as_mut() else {
            return;
        };
        if modal.run.tick(clock) == Outcome::Finished {
            self.finish_by_hold();
            return;
        }
        let player = modal.run.player;
        let fraction = modal.run.finish_hold(clock).unwrap_or(0.0);
        if fraction != self.last_finish {
            self.last_finish = fraction;
            self.broadcast(&events::finish(player, fraction));
        }
    }

    fn on_solo_read(&mut self) {
        let clock = now();
        let (path, raw) = {
            let Some(solo) = self.solo.as_mut() else {
                return;
            };
            solo.buffer.clear();
            match solo.source.fetch_events(&mut solo.buffer) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(error) => {
                    warn!(
                        "{} went away under a modal flow ({error}); ending it",
                        clean(&solo.pad.name)
                    );
                    self.release_solo();
                    self.end_modals();
                    return;
                }
            }
            (solo.pad.path.clone(), raw_events(&solo.buffer))
        };
        for event in raw {
            self.feed_modal(&path, event, clock);
        }
    }

    /// A published pad under a modal flow: its presses go to the flow, not to its clone.
    fn read_published_for_modal(&mut self, index: usize) {
        let clock = now();
        let (path, raw) = {
            let Some(republisher) = self.republisher.as_mut() else {
                return;
            };
            let Some(vpad) = republisher.pads.get_mut(index) else {
                return;
            };
            self.scratch.clear();
            match vpad.source.fetch_events(&mut self.scratch) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(error) => {
                    warn!(
                        "player {}: source disappeared under a modal flow ({error})",
                        vpad.player
                    );
                    vpad.gone = true;
                    let _ = self.reactor.unwatch(vpad.source.as_fd());
                    self.end_modals();
                    return;
                }
            }
            // Read for the flow, not forwarded, but Steam may still repeat it.
            if let Some(press) = self.scratch.iter().find(|event| {
                danstick_core::assign::is_press(event.event_type().0, event.code(), event.value())
            }) {
                let steam = pad::is_steam_virtual(&vpad.pad);
                let at = clock - clone::event_age(press);
                self.seating.note(
                    Origin::Seated {
                        player: vpad.player,
                        steam,
                    },
                    at,
                );
                self.seating.heard(&vpad.pad.path);
            }
            (vpad.pad.path.clone(), raw_events(&self.scratch))
        };
        for event in raw {
            self.feed_modal(&path, event, clock);
        }
    }

    /// End every modal flow without keeping anything, as `cancel` does.
    fn end_modals(&mut self) {
        if self.choice.is_some() {
            self.end_layout_choice();
        }
        if self.mapping.is_some() {
            self.finish_mapping(false);
        }
        if self.calibration.is_some() {
            self.finish_calibration();
        }
    }

    fn on_seating_read(&mut self, index: usize) {
        let clock = now();
        if self.seating.read(index, clock) {
            return;
        }
        // A gone node reads as ready for ever: stop watching it, and let the next tick drop it.
        if let Some(source) = self.seating.sources().get(index) {
            let _ = self.reactor.unwatch(source.as_fd());
        }
        self.seating_gate.reset();
    }

    fn close_seating(&mut self) {
        for source in self.seating.sources() {
            let _ = self.reactor.unwatch(source.as_fd());
        }
        self.seating.close();
        self.seating_gate.reset();
        self.seating_seated.clear();
    }

    fn refresh_seating(&mut self, scan: &mut Scan) {
        self.tick_nodes = hotplug::event_nodes_since(&self.tick_nodes);
        self.refresh_seating_listed(scan);
    }

    /// [`refresh_seating`] on the tick, which has just listed `/dev/input`.
    fn refresh_seating_listed(&mut self, scan: &mut Scan) {
        if !self.seating.is_open() {
            return;
        }
        if self.state == STATE_ASSIGNING {
            if !self.seating.pads().is_empty() {
                for source in self.seating.sources() {
                    let _ = self.reactor.unwatch(source.as_fd());
                }
                self.seating.refresh(Vec::new(), now());
            }
            return;
        }
        let seated: Vec<PathBuf> = self
            .slots_assigned
            .iter()
            .map(|slot| slot.pad.path.clone())
            .collect();
        // Discovery opens devices; run it only when a non-danstick node appears or goes.
        let own = self.own_nodes();
        let nodes = || self.tick_nodes.iter().filter(|node| !own.contains(*node));
        let unchanged = self
            .seating_gate
            .seen()
            .is_some_and(|seen| nodes().eq(seen.iter()));
        let due = if unchanged {
            self.seating_gate.due_unchanged(now())
        } else {
            self.seating_gate.due(nodes().cloned().collect(), now())
        };
        let present: Vec<Pad> = if due || scan.scanned() {
            let found = scan.seatable();
            self.tick_laps.lap("seating_discover");
            // A failed enumeration is not everybody unplugging; acting on it would drop holds.
            if scan.failed() {
                return;
            }
            self.seating_present = found.clone();
            found
        } else if seated != self.seating_seated || self.seating.reopen_due(now()) {
            self.seating_present.clone()
        } else {
            return;
        };
        self.seating_seated = seated.clone();
        let wanted = self.seating.wanted(&present, &seated);
        // Only touch epoll when the set changes, to avoid unwatch/rewatch churn every tick.
        if !self.seating.would_change(&wanted, now()) {
            return;
        }
        for source in self.seating.sources() {
            let _ = self.reactor.unwatch(source.as_fd());
        }
        self.seating.refresh(wanted, now());
        for (index, source) in self.seating.sources().iter().enumerate() {
            if let Err(error) = self.reactor.watch(source.as_fd(), Watched::Seating(index)) {
                warn!("seating: could not watch pad {index}: {error}");
            }
        }
        debug!(
            "seating: listening on {:?}",
            self.seating
                .pads()
                .iter()
                .map(|pad| pad.event())
                .collect::<Vec<_>>()
        );
    }

    fn tick_seating(&mut self) {
        if !self.seating.is_open() || self.state == STATE_ASSIGNING {
            return;
        }
        let claimed = self.seating.tick(now());
        self.lap("seating_read");
        // Named and seated before broadcasting, so simultaneous holds are told apart by pad.
        let seats =
            danstick_core::announce::next_players(&self.taken_seats(), claimed.progress.len());
        let filling: Vec<(f64, String, String, Option<u32>)> = claimed
            .progress
            .iter()
            .zip(seats)
            .filter_map(|((index, fraction), player)| {
                let pad = self.seating.pads().get(*index)?;
                Some((
                    *fraction,
                    clean(&pad.name),
                    pad.event().to_owned(),
                    Some(player),
                ))
            })
            .chain(claimed.released.iter().filter_map(|index| {
                let pad = self.seating.pads().get(*index)?;
                Some((0.0, clean(&pad.name), pad.event().to_owned(), None))
            }))
            .collect();
        for (fraction, name, node, player) in filling {
            self.broadcast(&events::progress(fraction, &name, &node, player));
        }
        // Resolved to pads first: the refresh after each claim renumbers the list.
        let taking: Vec<Pad> = claimed
            .pads
            .iter()
            .filter_map(|index| self.seating.pads().get(*index).cloned())
            .collect();
        for pad in taking {
            let player = danstick_core::announce::next_player(&self.taken_seats());
            if player > self.seating.seats() {
                if self.seating.arrives(&pad) {
                    // A stream client sent more pads than there are seats.
                    log::error!(
                        "{} ({}) arrived, but all {} seats are taken: more pads arrived than there are seats",
                        clean(&pad.name),
                        pad.event(),
                        self.seating.seats()
                    );
                } else {
                    info!("{} held a button but every seat is taken", clean(&pad.name));
                }
                // This pad's hold only; a full seat must not cancel another pad's join.
                self.seating.forget(&pad.path);
                let seats = self.seating.seats();
                let event = events::full(&clean(&pad.name), pad.event(), seats);
                self.broadcast(&event);
                continue;
            }
            info!(
                "seating: player {player} <- {} ({})",
                clean(&pad.name),
                pad.event()
            );
            self.slots_assigned.push(Slot {
                player,
                pad: pad.clone(),
            });
            self.seating.seated(&pad.path);
            self.attached
                .live
                .insert(profiles::signature_of(&pad), player);
            let event = events::claim(
                player,
                &clean(&pad.name),
                pad.event(),
                publish::icon_for(&pad, &self.icon_overrides),
                profiles::is_known(&pad, None),
            );
            self.broadcast(&event);
            let write = self.join_republisher(player).unwrap_or_else(|error| {
                warn!(
                    "seating: could not republish after {} joined: {error}",
                    clean(&pad.name)
                );
                ToWrite::Nothing
            });
            if self.republisher.is_some() {
                self.state = STATE_READY;
            }
            // The seat first; `state` doesn't depend on the emulators' files, `controller` does.
            let state = self.state_event();
            self.broadcast(&state);
            self.forward_ready_presses();
            self.write_after_join(write);
            self.save_assignments();
            self.forward_ready_presses();
            let announced =
                self.controller_event(danstick_core::announce::ACTION_ADDED, player, &pad, "");
            self.broadcast(&announced);
            self.forward_ready_presses();
            // No reset: `tick` dropped this hold, and the refresh carries the rest.
            self.refresh_seating(&mut Scan::default());
            self.forward_ready_presses();
        }
        self.note_twins(claimed.twins);
        for pad in claimed.knocking {
            self.give_silent_seat(&pad);
        }
    }

    /// An arriving pad somebody presses takes the seat of one nobody has pressed, when
    /// every seat is taken: a stream client's pad nobody holds must not keep out one held.
    fn give_silent_seat(&mut self, pad: &Pad) {
        if danstick_core::announce::next_player(&self.taken_seats()) <= self.seating.seats() {
            return;
        }
        let Some(silent) = self
            .slots_assigned
            .iter()
            .filter(|slot| self.seating.silent(&slot.pad))
            .min_by_key(|slot| slot.player)
            .cloned()
        else {
            return;
        };
        warn!(
            "player {}: {} ({}) has sent nothing, and {} ({}) is pressed: it takes the seat",
            silent.player,
            clean(&silent.pad.name),
            silent.pad.event(),
            clean(&pad.name),
            pad.event()
        );
        self.unseat(silent.player);
        if !self.taken_seats().contains(&silent.player) {
            // Seated by the next tick's arrivals, in the seat just freed.
            self.seating.readmit(&pad.path);
        }
    }

    /// Hold each claiming pad's Steam pad with its seat.
    fn note_twins(&mut self, twins: Vec<(PathBuf, Pad)>) {
        for (pad, steam) in twins {
            let Some(slot) = self.slots_assigned.iter().find(|slot| slot.pad.path == pad) else {
                continue;
            };
            info!(
                "player {}: {} is Steam's copy of {}; holding it with the seat",
                slot.player,
                steam.path.display(),
                clean(&slot.pad.name)
            );
            self.steam_twins.insert((slot.player, pad), steam);
        }
    }

    fn on_source_read(&mut self, index: usize) {
        if self.focus_index() == Some(index) && !self.modal_open_on(index) {
            self.on_focus_read(index);
            return;
        }
        if self
            .republisher
            .as_ref()
            .is_some_and(|republisher| republisher.held_back(index))
            && self.modal_open_on(index)
        {
            self.read_published_for_modal(index);
            return;
        }
        let Some(republisher) = self.republisher.as_mut() else {
            return;
        };
        // Before the write, so Steam's repeat of the clone never looks earlier than it.
        let clock = now();
        let pumped = republisher.forward(index);
        self.reactor.arm_flush_by(republisher.position_wait(index));
        if self.native.is_some() {
            let tapped = republisher.take_tapped();
            let player = republisher.pads.get(index).map(|vpad| vpad.player);
            if let Some(player) = player {
                self.hear_natively(index, player, &tapped);
                if pumped.gone {
                    self.forget_natively(player);
                }
            }
            if let Some(republisher) = self.republisher.as_mut() {
                republisher.return_tapped(tapped);
            }
        }
        let Some(republisher) = self.republisher.as_mut() else {
            return;
        };
        let pumped_gone = pumped.gone;
        if let Some(vpad) = republisher.pads.get(index) {
            let player = vpad.player;
            if let Some(age) = pumped.pressed {
                let steam = pad::is_steam_virtual(&vpad.pad);
                self.seating
                    .note(Origin::Seated { player, steam }, clock - age);
                self.seating.heard(&vpad.pad.path);
            }
            if pumped.clone_pressed {
                self.seating.note(Origin::Clone { player }, clock);
            }
        }
        if pumped_gone {
            if let Some(vpad) = republisher.pads.get(index) {
                let _ = self.reactor.unwatch(vpad.source.as_fd());
            }
        } else if republisher
            .pads
            .get(index)
            .is_some_and(crate::dsu::has_slot)
        {
            self.publish_motion();
        }
    }

    /// Watch every seated pad's own controls for `fd`, holding nobody.
    fn open_native(&mut self, fd: i32, level: String) {
        self.native = Some(Native {
            fd,
            level,
            translators: BTreeMap::new(),
            down: BTreeMap::new(),
        });
        if let Some(republisher) = self.republisher.as_mut() {
            republisher.tap(true);
        }
        info!("every seated pad's own controls are watched");
        let state = self.state_event();
        self.broadcast(&state);
    }

    fn close_native(&mut self) {
        if self.native.take().is_none() {
            return;
        }
        if let Some(republisher) = self.republisher.as_mut() {
            republisher.tap(false);
        }
        info!("nobody watches the pads' own controls any more");
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// A pad that went: what the watcher heard down of it is up, and its translator goes.
    fn forget_natively(&mut self, player: u32) {
        let Some(native) = self.native.as_mut() else {
            return;
        };
        native.translators.remove(&player);
        let ups: Vec<Value> = native
            .down
            .iter()
            .filter(|((seat, _), down)| *seat == player && **down)
            .map(|((seat, name), _)| events::native(*seat, name, false))
            .collect();
        native.down.retain(|(seat, _), _| *seat != player);
        for up in ups {
            self.broadcast(&up);
        }
    }

    /// Say which of `player`'s own watched controls `events` changed.
    fn hear_natively(&mut self, index: usize, player: u32, events: &[evdev::InputEvent]) {
        if events.is_empty() || self.native.is_none() {
            return;
        }
        // The translator is the pad's; a seat that changed pads gets a new one.
        let stale = {
            let known = self
                .native
                .as_ref()
                .and_then(|native| native.translators.get(&player))
                .map(|(path, _)| path);
            let now = self
                .republisher
                .as_ref()
                .and_then(|republisher| republisher.pads.get(index))
                .map(|vpad| &vpad.pad.path);
            match (known, now) {
                (Some(known), Some(now)) => known != now,
                (_, None) => return,
                (None, Some(_)) => true,
            }
        };
        if stale {
            // A seat with another pad in it: what the old one held is up.
            self.forget_natively(player);
            let path = self
                .republisher
                .as_ref()
                .and_then(|republisher| republisher.pads.get(index))
                .map(|vpad| vpad.pad.path.clone());
            let level = self
                .native
                .as_ref()
                .map(|native| native.level.clone())
                .unwrap_or_default();
            let Some((path, translator)) = path.zip(self.own_translator(player, &level)) else {
                return;
            };
            if let Some(native) = self.native.as_mut() {
                native.translators.insert(player, (path, translator));
            }
        }
        let Some(native) = self.native.as_mut() else {
            return;
        };
        let Some((_, translator)) = native.translators.get_mut(&player) else {
            return;
        };
        let mut said = Vec::new();
        for event in events {
            let (kind, code) = (event.event_type().0, event.code());
            if !translator.may_watch(kind, code) {
                continue;
            }
            for out in translator.translate(kind, code, event.value()) {
                for heard in danstick_core::xbox::heard(out) {
                    let danstick_core::xbox::Heard::Control { name, down } = heard else {
                        continue;
                    };
                    if !danstick_core::xbox::WATCHED.contains(&name) {
                        continue;
                    }
                    if native.down.insert((player, name), down) != Some(down) {
                        said.push(events::native(player, name, down));
                    }
                }
            }
        }
        for event in said {
            self.broadcast(&event);
        }
    }

    fn on_motion_read(&mut self, index: usize) {
        let Some(republisher) = self.republisher.as_mut() else {
            return;
        };
        if republisher.read_motion(index).gone {
            if let Some(sensor) = republisher
                .pads
                .get(index)
                .and_then(|vpad| vpad.sensor.as_ref())
            {
                let _ = self.reactor.unwatch(sensor.as_fd());
            }
            republisher.drop_sensor(index);
            return;
        }
        self.publish_motion();
    }

    fn on_dsu_read(&mut self) {
        let ports = self.motion_ports();
        if let Some(motion) = self.motion.as_mut() {
            motion.serve(&ports);
        }
        self.publish_motion();
    }

    /// What danstick would tell a consumer about each slot right now.
    fn motion_ports(&self) -> Vec<danstick_core::dsu::Port> {
        let Some(republisher) = self.republisher.as_ref() else {
            return Vec::new();
        };
        crate::dsu::ports_of(&republisher.pads)
    }

    fn publish_motion(&mut self) {
        let Some(motion) = self.motion.as_mut() else {
            return;
        };
        let Some(republisher) = self.republisher.as_ref() else {
            return;
        };
        motion.publish_seated(&republisher.pads);
    }

    fn guarded_tick(&mut self) {
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| self.tick())) {
            self.tick_failures += 1;
            if self.tick_failures == 1
                || self.tick_failures == 100
                || self.tick_failures.is_multiple_of(1000)
            {
                let what = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_else(|| "panic".to_owned());
                warn!("tick failed ({} so far): {what}", self.tick_failures);
            }
        }
    }

    fn tick(&mut self) {
        self.tick_laps = Laps::default();
        self.flush_all();
        for fd in self.clients.keys().copied().collect::<Vec<_>>() {
            self.on_client_read(fd);
        }
        self.step_done("clients");
        let mut scan = Scan::default();
        self.poll_controller_changes(&mut scan);
        self.step_done("controller_changes");
        self.poll_new_controllers(&mut scan);
        self.step_done("new_controllers");
        self.sync_republish_pause();
        self.reap_dead_pads();
        if let Some(republisher) = self.republisher.as_mut() {
            republisher.flush_debounce();
            republisher.tick_rumble();
        }
        for device in self.reserved.values_mut() {
            device.answer();
        }
        self.publish_motion();
        self.step_done("republisher");
        self.republish_if_stale();
        self.step_done("stale");
        self.refresh_seating_listed(&mut scan);
        self.step_done("refresh_seating");
        self.tick_seating();
        self.step_done("seating");
        self.hold_siblings();
        self.step_done("siblings");
        self.tick_keyboard_hold();
        self.step_done("keyboard_hold");
        self.upgrade_guessed_mappings();
        self.step_done("guessed_mappings");

        let clock = now();
        self.tick_mapping(clock);
        if self.choice.is_none() && self.mapping.is_none() && self.calibration.is_some() {
            self.tick_calibration();
        }
        if self.solo.is_some() && !self.modal_open() {
            self.release_solo();
        }
        if self.session.is_none() || self.modal_open() {
            return;
        }

        let (before, ticked) = {
            let Some(session) = self.session.as_mut() else {
                return;
            };
            let before = session.claims().len();
            (before, session.assigner.tick(clock))
        };
        let seated = self
            .session
            .as_ref()
            .map(|session| session.claims().len())
            .unwrap_or(0);
        let filling: Vec<(usize, f64, u32)> = ticked
            .progress
            .iter()
            .enumerate()
            .map(|(queued, (pad, fraction))| {
                (*pad, fraction.min(1.0), (seated + queued + 1) as u32)
            })
            .collect();
        for claim in &ticked.claimed {
            let Some(pad) = self
                .session
                .as_ref()
                .and_then(|session| session.pads.get(claim.pad).cloned())
            else {
                continue;
            };
            info!(
                "claim: player {} <- {} ({})",
                claim.player,
                clean(&pad.name),
                pad.event()
            );
            let event = events::claim(
                claim.player,
                &clean(&pad.name),
                pad.event(),
                publish::icon_for(&pad, &self.icon_overrides),
                profiles::is_known(&pad, None),
            );
            self.broadcast(&event);
        }
        let named: Vec<(f64, String, String, Option<u32>)> = filling
            .iter()
            .filter(|(pad, fraction, _)| self.last_progress.get(pad) != Some(fraction))
            .filter_map(|(pad, fraction, player)| {
                let found = self
                    .session
                    .as_ref()
                    .and_then(|session| session.pads.get(*pad))?;
                Some((
                    *fraction,
                    clean(&found.name),
                    found.event().to_owned(),
                    Some(*player),
                ))
            })
            .chain(ticked.released.iter().filter_map(|pad| {
                let found = self
                    .session
                    .as_ref()
                    .and_then(|session| session.pads.get(*pad))?;
                Some((0.0, clean(&found.name), found.event().to_owned(), None))
            }))
            .collect();
        self.last_progress = filling
            .iter()
            .map(|(pad, fraction, _)| (*pad, *fraction))
            .collect();
        for (fraction, name, node, player) in named {
            self.broadcast(&events::progress(fraction, &name, &node, player));
        }
        let after = self.session.as_ref().map(|s| s.claims().len()).unwrap_or(0);
        if after != before {
            let state = self.state_event();
            self.broadcast(&state);
        }
        self.tick_confirm(clock);
    }

    /// Marks the end of one step of this tick, for the slow-step log.
    fn lap(&mut self, name: &'static str) {
        self.tick_laps.lap(name);
    }

    /// Ends a step of the tick, and forwards what the seated pads sent meanwhile.
    fn step_done(&mut self, name: &'static str) {
        self.tick_laps.lap(name);
        self.forward_ready_presses();
    }

    /// Forwards every seated pad with input waiting, so a press never waits out a device change.
    fn forward_ready_presses(&mut self) {
        let Ok(ready) = self.reactor.ready_now() else {
            return;
        };
        let ready: Vec<Watched> = ready.iter().collect();
        // A game's rumble reaches its pad between steps, not after the tick.
        if let Some(republisher) = self.republisher.as_mut() {
            for what in &ready {
                if let Watched::Clone(index) = *what {
                    republisher.feedback(index);
                }
            }
        }
        let sources: Vec<usize> = ready
            .iter()
            .filter_map(|what| match *what {
                Watched::Source(index) => Some(index),
                _ => None,
            })
            .collect();
        for index in sources {
            // A pad steering a menu waits for the loop: what it does may end this tick's plans.
            if self.focus_index() == Some(index) || self.modal_open_on(index) {
                continue;
            }
            self.on_source_read(index);
        }
    }

    fn tick_confirm(&mut self, clock: f64) {
        let Some(fraction) = self.confirm.fraction(clock) else {
            if self.last_confirm != 0.0 {
                self.last_confirm = 0.0;
                self.broadcast(&events::confirm(0.0));
            }
            return;
        };
        if fraction != self.last_confirm {
            self.last_confirm = fraction;
            self.broadcast(&events::confirm(fraction));
        }
        if fraction >= 1.0 {
            self.accept();
        }
    }

    /// Sets the clone identity mode, republishing every clone under it.
    fn set_identity(&mut self, mode: &str) {
        if self.session.is_some() {
            self.broadcast(&events::error("a session is open; cancel it first"));
            return;
        }
        let Some(wanted) = IdentityMode::parse(mode) else {
            self.broadcast(&events::error(format!(
                "unknown identity {mode:?}; one of mirror, danstick, xbox360, xbox360-numbered"
            )));
            return;
        };
        if wanted.for_slots(self.slot_policy.mode) != wanted {
            self.broadcast(&events::error(format!(
                "fixed slots stand before their pads, so they need a 360 identity \
                 (xbox360, xbox360-numbered), not {}; switch slots to on-demand first",
                wanted.as_str()
            )));
            return;
        }
        if wanted != self.mode {
            info!("identity: {} -> {}", self.mode.as_str(), wanted.as_str());
            let running = self.republisher.is_some();
            self.stop_republisher();
            // Every reserved clone wears the old identity; a 360 one is made again.
            let had = self.reserved_nodes.keys().max().copied().unwrap_or(0);
            self.reserved.clear();
            self.reserved_nodes.clear();
            self.mode = wanted;
            if wanted.is_xbox_layout() {
                self.fill_reserved(had.max(self.slot_policy.standing()));
            }
            // Every derivation names the old identity's GUIDs.
            self.publish_cache.clear();
            if running {
                if let Err(error) = self.start_republisher() {
                    warn!("could not republish under {}: {error}", wanted.as_str());
                }
            } else {
                self.rewrite_consumers();
            }
        }
        let state = self.state_event();
        self.broadcast(&state);
    }

    fn reserve_seats(&mut self, players: i64) {
        let wanted = players.clamp(0, i64::from(danstick_core::slots::MAX_COUNT)) as u32;
        if !self.mode.is_xbox_layout() {
            // Only the 360 identity's layout is known before the pad; mirror's is not.
            self.broadcast(&events::error(format!(
                "reserving seats needs a 360 identity (xbox360, xbox360-numbered); \
                 this daemon publishes {}",
                self.mode.as_str()
            )));
            return;
        }
        // A fixed slot outlives every launch, so giving a launch's seats back keeps it.
        let wanted = self.slot_policy.reserving(wanted);
        self.reserved.retain(|player, _| *player <= wanted);
        self.reserved_nodes.retain(|player, _| *player <= wanted);
        self.fill_reserved(wanted);
        info!(
            "reserved {} seat(s) for a launch: {:?}",
            self.reserved.len(),
            self.reserved.keys().collect::<Vec<_>>()
        );
        self.rewrite_consumers();
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// Publishes a clone for every unclaimed seat from 1 to `wanted`, under the identity in force.
    fn fill_reserved(&mut self, wanted: u32) {
        let taken: Vec<u32> = self.slots_assigned.iter().map(|slot| slot.player).collect();
        // Published first and waited for once, since finding a node waits on udev.
        let mut made: BTreeMap<u32, clone::Reserved> = BTreeMap::new();
        for player in 1..=wanted {
            if taken.contains(&player) || self.reserved.contains_key(&player) {
                continue;
            }
            let Some(identity) = self.mode.xbox_identity(player) else {
                continue;
            };
            match clone::reserve(player, identity) {
                Ok(device) => {
                    made.insert(player, device);
                }
                Err(error) => warn!("could not reserve seat {player}: {error}"),
            }
        }
        let nodes = clone::nodes_of(&mut made);
        for (player, device) in made {
            match nodes.get(&player) {
                Some(node) => {
                    self.reserved_nodes.insert(player, node.clone());
                    self.reserved.insert(player, device);
                }
                // Dropped on purpose: a device with no node is one no launch can bind.
                None => warn!("seat {player}: no node appeared for it; not reserved"),
            }
        }
    }

    /// What drives a pad in the picker and the overlay's menu: its own controls, which no walk moves.
    ///
    /// Only a pad without the kernel's gamepad buttons (an N64 adapter) has nothing of its
    /// own to steer with; its generic walk stands in, and only one whole enough for a menu.
    fn ui_mapping(&self, pad: &Pad, keys: Option<&[u16]>) -> danstick_core::profile::Mapping {
        let standard = match keys {
            Some(keys) => danstick_core::standard::is_standard(keys),
            None => self.has_standard_buttons(pad),
        };
        if standard {
            return danstick_core::profile::Mapping::default();
        }
        profiles::load(pad, None)
            .and_then(|profile| profile.usable(scope::UNIVERSAL).cloned())
            .unwrap_or_default()
    }

    /// Whether a pad has BTN_SOUTH and BTN_EAST, from its published source or its node.
    fn has_standard_buttons(&self, pad: &Pad) -> bool {
        if let Some(vpad) = self.republisher.as_ref().and_then(|republisher| {
            republisher
                .pads
                .iter()
                .find(|vpad| vpad.pad.path == pad.path && !vpad.gone)
        }) {
            return danstick_core::standard::is_standard(&vpad.source.capabilities().0);
        }
        // The hidraw sources declare a Deck's node, which has them.
        if pad.path.to_string_lossy().starts_with("/dev/hidraw") {
            return true;
        }
        evdev::Device::open(&pad.path)
            .ok()
            .and_then(|device| {
                device
                    .supported_keys()
                    .map(|keys| keys.iter().map(|key| key.code()).collect::<Vec<u16>>())
            })
            .is_some_and(|keys| danstick_core::standard::is_standard(&keys))
    }

    /// The pad's own controls as a capture, for one more input to join; empty if unpublished.
    fn own_bindings(
        &self,
        player: u32,
    ) -> BTreeMap<danstick_core::Control, danstick_core::binding::Binding> {
        let Some(vpad) = self.republisher.as_ref().and_then(|republisher| {
            republisher
                .pads
                .iter()
                .find(|vpad| vpad.player == player && !vpad.gone)
        }) else {
            return BTreeMap::new();
        };
        danstick_core::xbox::own_bindings(
            &vpad.source.capabilities().0,
            &vpad.source.axis_spans(),
            vpad.source.faces(),
        )
    }

    /// The capture a pad's clone is driven by, most specific scope first.
    fn mapping_in_play(&self, pad: &Pad) -> danstick_core::profile::Mapping {
        let arrives = self.seating.arrives(pad);
        if !arrives && self.playing.console.is_empty() && self.playing.game.is_empty() {
            return self.ui_mapping(pad, None);
        }
        let publish::InPlay {
            scope,
            mapping,
            own,
        } = publish::in_play(pad, &self.playing.console, &self.playing.game);
        if own {
            info!(
                "{}: no walk for {scope:?}; clone driven by the pad's own controls",
                clean(&pad.name)
            );
            return mapping;
        }
        // An arriving pad carries its client's mapping already; a walk on the host would stack.
        if arrives {
            return danstick_core::profile::Mapping::default();
        }
        if !mapping.buttons.is_empty() {
            info!(
                "{}: clone driven by scope {:?} ({}, {} controls)",
                clean(&pad.name),
                if scope.is_empty() { "default" } else { &scope },
                mapping.layout,
                mapping.buttons.len()
            );
        }
        mapping
    }

    /// The game the consumers' files are worked out for.
    fn game_in_play(&self) -> Option<runtime::Game> {
        if self.playing.console.is_empty() && self.playing.game.is_empty() {
            return None;
        }
        Some(runtime::Game {
            console: self.playing.console.clone(),
            key: self.playing.game.clone(),
            title: String::new(),
        })
    }

    /// Remember what `fd` found in play, to put back when it goes.
    fn lease_scope(&mut self, fd: i32) {
        if !self.scope_leases.iter().any(|(holder, _)| *holder == fd) {
            self.scope_leases.push((fd, self.playing.clone()));
        }
    }

    /// Handles a scope lease's client going away.
    fn release_scope(&mut self, fd: i32) {
        let Some(at) = self
            .scope_leases
            .iter()
            .position(|(holder, _)| *holder == fd)
        else {
            return;
        };
        let (_, before) = self.scope_leases.remove(at);
        match self.scope_leases.get_mut(at) {
            Some((_, found)) => *found = before,
            None => {
                info!("the launch that set the scope has gone; putting back what it found");
                self.set_scope(before.console, before.game);
            }
        }
    }

    /// Set what is being played, and drive every clone from that scope's walk.
    fn set_scope(&mut self, console: String, game: String) {
        let next = danstick_core::state::Playing { console, game };
        if next != self.playing {
            info!(
                "playing {:?} / {:?}: clones follow that scope",
                next.console, next.game
            );
            self.playing = next;
            let players: Vec<u32> = self.slots_assigned.iter().map(|slot| slot.player).collect();
            for player in players {
                self.remap_clone(player);
            }
            self.rewrite_consumers();
        }
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// Drive one player's clone by the capture in play, at the node it has.
    fn remap_clone(&mut self, player: u32) {
        let Some(pad) = self.pad_for_player(player) else {
            return;
        };
        let mapping = self.mapping_in_play(&pad);
        let faces = self.faces_for(&pad, &mapping);
        if let Some(vpad) = self.republisher.as_mut().and_then(|republisher| {
            republisher
                .pads
                .iter_mut()
                .find(|vpad| vpad.player == player)
        }) {
            vpad.remap(&mapping, &faces);
        }
        // A generic walk just stored is the pad's own now, for the menu and the watcher.
        if let Some(native) = self.native.as_mut() {
            native.translators.remove(&player);
        }
        if self
            .focus
            .as_ref()
            .is_some_and(|focus| focus.player == player)
        {
            let level = self
                .focus
                .as_ref()
                .map(|focus| focus.level.clone())
                .unwrap_or_default();
            if let Some(translator) = self.own_translator(player, &level) {
                if let Some(focus) = self.focus.as_mut() {
                    focus.translator = translator;
                }
            }
        }
    }

    /// Where the focused player's pad sits in the republisher, if it is published.
    fn focus_index(&self) -> Option<usize> {
        let focus = self.focus.as_ref()?;
        self.republisher.as_ref()?.pads.iter().position(|vpad| {
            vpad.player == focus.player && vpad.pad.path == focus.pad && !vpad.gone
        })
    }

    /// Whether a modal flow is reading the pad at `index`, which then hears it first.
    fn modal_open_on(&self, index: usize) -> bool {
        self.republisher
            .as_ref()
            .and_then(|republisher| republisher.pads.get(index))
            .is_some_and(|vpad| self.modal_reads(&vpad.pad.path))
    }

    /// A published pad's events onto the 360 layout by its own controls, never a game's walk.
    fn own_translator(&self, player: u32, level: &str) -> Option<danstick_core::xbox::Translator> {
        let vpad = self
            .republisher
            .as_ref()?
            .pads
            .iter()
            .find(|vpad| vpad.player == player && !vpad.gone)?;
        let (keys, _) = vpad.source.capabilities();
        // A game's level where one is asked for; the menu and the chords never read a walk.
        let own = profiles::load(&vpad.pad, None)
            .filter(|_| !level.is_empty())
            .and_then(|profile| profile.usable(level).cloned())
            .unwrap_or_else(|| self.ui_mapping(&vpad.pad, Some(&keys)));
        Some(danstick_core::xbox::Translator::new(
            &keys,
            &vpad.source.axis_spans(),
            &own.resolved(),
            &own.resolved_extra(),
            vpad.source.faces(),
        ))
    }

    fn focus_translator(
        &self,
        player: u32,
        level: &str,
    ) -> Option<danstick_core::xbox::Translator> {
        self.own_translator(player, level)
    }

    /// Hold `player`'s pad back from its clone, at rest, and hear it for `fd`.
    fn open_focus(&mut self, fd: i32, player: u32, level: String) {
        if self.session.is_some() {
            self.broadcast(&events::error("a session is open; cancel it first"));
            return;
        }
        let Some((translator, pad)) = self
            .focus_translator(player, &level)
            .zip(self.pad_for_player(player).map(|pad| pad.path))
        else {
            self.broadcast(&events::error(format!(
                "player {player} has no published controller to focus"
            )));
            return;
        };
        if self
            .focus
            .as_ref()
            .is_some_and(|focus| focus.player != player)
        {
            self.let_go_of_focus();
        }
        self.focus = Some(Focus {
            player,
            pad,
            level,
            fd,
            translator,
            controls: BTreeMap::new(),
            sticks: BTreeMap::new(),
        });
        info!("player {player}: focused; its clone is at rest and a menu hears it");
        self.sync_republish_pause();
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// Let the focused pad drive its clone again, from its next change on.
    fn close_focus(&mut self, only: Option<u32>) {
        let Some(focus) = self.focus.as_ref() else {
            if let Some(player) = only {
                self.broadcast(&events::error(format!("player {player} is not focused")));
            }
            return;
        };
        if only.is_some_and(|player| player != focus.player) {
            self.broadcast(&events::error(format!(
                "player {} is the one focused",
                focus.player
            )));
            return;
        }
        info!("player {}: focus closed; its clone is live", focus.player);
        self.let_go_of_focus();
        self.sync_republish_pause();
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// End the focus, telling the menu every control it still heard down is up.
    fn let_go_of_focus(&mut self) {
        let Some(focus) = self.focus.take() else {
            return;
        };
        for (name, down) in &focus.controls {
            if *down {
                self.broadcast(&events::focus_control(focus.player, name, false));
            }
        }
        for (side, (x, y)) in &focus.sticks {
            if *x != 0.0 || *y != 0.0 {
                self.broadcast(&events::focus_stick(focus.player, side, 0.0, 0.0));
            }
        }
    }

    /// A seat changing hands ends a focus on it: the menu hears the pad, not the seat.
    fn close_focus_on(&mut self, seats: &[u32]) {
        if self
            .focus
            .as_ref()
            .is_some_and(|focus| seats.contains(&focus.player))
        {
            info!("the focused seat changed hands; its player is live again");
            self.close_focus(None);
        }
        self.ports_off.retain(|seat, _| !seats.contains(seat));
    }

    /// Switches whether the game hears `player`, until `fd` goes if switched off.
    fn switch_port(&mut self, fd: i32, player: u32, open: bool) {
        if self.session.is_some() {
            self.broadcast(&events::error("a session is open; cancel it first"));
            return;
        }
        if player == 0 || player > self.slots {
            self.broadcast(&events::error(format!(
                "seat {player} is not one of the {} seats",
                self.slots
            )));
            return;
        }
        if open {
            if self.ports_off.remove(&player).is_some() {
                info!("player {player}: the game hears it again");
            }
        } else {
            if self.pad_for_player(player).is_none() {
                self.broadcast(&events::error(format!(
                    "no controller assigned to player {player}"
                )));
                return;
            }
            // The first to switch it off holds it: a second, briefer client does not take it.
            if !self.ports_off.contains_key(&player) {
                info!("player {player}: the game does not hear it until it is switched on");
            }
            self.ports_off.entry(player).or_insert(fd);
        }
        self.sync_republish_pause();
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// Switches `player`'s rumble; the seat keeps the switch until the daemon ends.
    fn switch_rumble(&mut self, player: u32, on: bool) {
        if player == 0 || player > self.slots {
            self.broadcast(&events::error(format!(
                "seat {player} is not one of the {} seats",
                self.slots
            )));
            return;
        }
        let changed = if on {
            self.rumble_off.remove(&player)
        } else {
            self.rumble_off.insert(player)
        };
        if changed {
            info!("player {player}: rumble {}", if on { "on" } else { "off" });
        }
        self.sync_republish_pause();
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// Holds every seat's clone at rest until `fd` lets go or goes; the first to hold keeps it.
    fn switch_hold(&mut self, fd: i32, open: bool) {
        if self.session.is_some() {
            self.broadcast(&events::error("a session is open; cancel it first"));
            return;
        }
        if open {
            if self.held_by.is_none() {
                info!("every seat is held back from the game until the hold is let go");
                self.held_by = Some(fd);
            }
        } else if self.held_by.take().is_some() {
            info!("the hold is let go; the game hears every seat again");
        }
        self.sync_republish_pause();
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// What the focused pad just did, said as controls to every client.
    fn on_focus_read(&mut self, index: usize) {
        let Some(republisher) = self.republisher.as_mut() else {
            return;
        };
        let Some(vpad) = republisher.pads.get_mut(index) else {
            return;
        };
        self.scratch.clear();
        match vpad.source.fetch_events(&mut self.scratch) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return,
            Err(error) => {
                warn!(
                    "player {}: source disappeared under focus ({error})",
                    vpad.player
                );
                vpad.gone = true;
                let player = vpad.player;
                let _ = self.reactor.unwatch(vpad.source.as_fd());
                self.close_focus(None);
                self.forget_natively(player);
                return;
            }
        }
        // Steam's copy of this pad repeats these too; seating must know whose they are.
        let (player, steam, clock) = (vpad.player, pad::is_steam_virtual(&vpad.pad), now());
        if let Some(press) = self.scratch.iter().find(|event| {
            danstick_core::assign::is_press(event.event_type().0, event.code(), event.value())
        }) {
            self.seating.note(
                Origin::Seated { player, steam },
                clock - clone::event_age(press),
            );
            self.seating.heard(&vpad.pad.path);
        }
        if self.native.is_some() {
            let events = std::mem::take(&mut self.scratch);
            self.hear_natively(index, player, &events);
            self.scratch = events;
        }
        let Some(focus) = self.focus.as_mut() else {
            return;
        };
        let mut said = Vec::new();
        let mut moved: BTreeSet<&'static str> = BTreeSet::new();
        for event in &self.scratch {
            let outs =
                focus
                    .translator
                    .translate(event.event_type().0, event.code(), event.value());
            for out in outs {
                for heard in danstick_core::xbox::heard(out) {
                    match heard {
                        danstick_core::xbox::Heard::Control { name, down } => {
                            if focus.controls.insert(name, down) != Some(down) {
                                said.push(events::focus_control(player, name, down));
                            }
                        }
                        danstick_core::xbox::Heard::Stick {
                            side,
                            vertical,
                            position,
                        } => {
                            // Said to two places, so a jitter under that is not said at all.
                            let position = (position * 100.0).round() / 100.0;
                            let stick = focus.sticks.entry(side).or_insert((0.0, 0.0));
                            let axis = if vertical { &mut stick.1 } else { &mut stick.0 };
                            if (*axis - position).abs() >= 0.005 {
                                *axis = position;
                                moved.insert(side);
                            }
                        }
                    }
                }
            }
        }
        for side in moved {
            let (x, y) = focus.sticks.get(side).copied().unwrap_or_default();
            said.push(events::focus_stick(player, side, x, y));
        }
        for event in said {
            self.broadcast(&event);
        }
    }

    /// Puts `player`'s pad in seat `to`, swapping with whoever sits there.
    fn move_seat(&mut self, player: u32, to: u32) {
        if self.session.is_some() {
            self.broadcast(&events::error("a session is open; cancel it first"));
            return;
        }
        if self.modal_open() {
            self.broadcast(&events::error(
                "a controller is being set up; finish that first",
            ));
            return;
        }
        if to == 0 || to > self.slots {
            self.broadcast(&events::error(format!(
                "seat {to} is not one of the {} seats",
                self.slots
            )));
            return;
        }
        let seated = self.slots_assigned.iter().any(|slot| slot.player == player)
            || self.keyboard_seat == Some(player);
        if !seated {
            self.broadcast(&events::error(format!(
                "no controller assigned to player {player}"
            )));
            return;
        }
        if player == to {
            let state = self.state_event();
            self.broadcast(&state);
            return;
        }
        let swap = |seat: u32| -> u32 {
            if seat == player {
                to
            } else if seat == to {
                player
            } else {
                seat
            }
        };
        for slot in &mut self.slots_assigned {
            slot.player = swap(slot.player);
        }
        for entry in &mut self.away {
            entry.player = swap(entry.player);
        }
        self.keyboard_seat = self.keyboard_seat.map(swap);
        for seat in self.attached.live.values_mut() {
            *seat = swap(*seat);
        }
        self.steam_twins = std::mem::take(&mut self.steam_twins)
            .into_iter()
            .map(|((seat, pad), steam)| ((swap(seat), pad), steam))
            .collect();
        if let Some(focus) = self.focus.as_mut() {
            focus.player = swap(focus.player);
        }
        self.ports_off = std::mem::take(&mut self.ports_off)
            .into_iter()
            .map(|(seat, held)| (swap(seat), held))
            .collect();
        if let Some(native) = self.native.as_mut() {
            native.down = std::mem::take(&mut native.down)
                .into_iter()
                .map(|((seat, name), down)| ((swap(seat), name), down))
                .collect();
            native.translators = std::mem::take(&mut native.translators)
                .into_iter()
                .map(|(seat, entry)| (swap(seat), entry))
                .collect();
        }
        info!("player {player} moved to seat {to}; whoever sat there is player {player}");
        self.stop_republisher();
        if let Err(error) = self.start_republisher() {
            warn!("could not republish after the move: {error}");
            self.broadcast(&events::error(format!(
                "could not republish after the move: {error}"
            )));
            self.rewrite_consumers();
        }
        self.state = if self.republisher.is_some() {
            STATE_READY
        } else {
            STATE_IDLE
        };
        self.save_assignments();
        self.refresh_seating(&mut Scan::default());
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// Where a pad's face buttons land when kept by label.
    fn faces_for(
        &self,
        pad: &Pad,
        mapping: &danstick_core::profile::Mapping,
    ) -> BTreeMap<danstick_core::Control, danstick_core::Control> {
        if self.slot_policy.layout != slots::Layout::Label {
            return BTreeMap::new();
        }
        let layout = if danstick_core::layout::exists(&mapping.layout) {
            mapping.layout.clone()
        } else {
            publish::icon_for(pad, &self.icon_overrides).to_owned()
        };
        danstick_core::layout::label_faces(&layout)
    }

    /// Changes how slots are published.
    fn set_slots(&mut self, change: &slots::Change) {
        if self.session.is_some() {
            self.broadcast(&events::error("a session is open; cancel it first"));
            return;
        }
        let next = match self.slot_policy.with(change) {
            Ok(next) => next,
            Err(why) => {
                self.broadcast(&events::error(why));
                return;
            }
        };
        let identity = self.mode.for_slots(next.mode);
        if identity != self.mode {
            self.set_identity(identity.as_str());
        }
        let before = self.slot_policy;
        self.slot_policy = next;
        info!(
            "slots: {} x{} ({} on leave, by {}) -> {} x{} ({} on leave, by {})",
            before.mode.as_str(),
            before.count,
            before.on_leave.as_str(),
            before.layout.as_str(),
            next.mode.as_str(),
            next.count,
            next.on_leave.as_str(),
            next.layout.as_str()
        );
        // Slots given up that nobody sits in go; a seated player keeps theirs.
        if next.standing() < before.standing() {
            let keep = next.standing();
            self.reserved.retain(|player, _| *player <= keep);
            self.reserved_nodes.retain(|player, _| *player <= keep);
        }
        self.fill_reserved(next.standing());
        // A seat's translation is fixed when its clone is driven; drive it again.
        if next.layout != before.layout && self.republisher.is_some() {
            if let Err(error) = self.start_republisher() {
                warn!(
                    "could not republish under the {} layout: {error}",
                    next.layout.as_str()
                );
            }
        } else {
            self.rewrite_consumers();
        }
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// Republishes one newly seated player; the caller writes what this leaves to write.
    fn join_republisher(&mut self, player: u32) -> Result<ToWrite, clone::CloneError> {
        // The first seat has nothing to add to.
        if self.republisher.is_none() {
            return self.bring_up_republisher().map(|()| ToWrite::Afresh);
        }
        let already = self
            .republisher
            .as_ref()
            .is_some_and(|republisher| republisher.pads.iter().any(|pad| pad.player == player));
        // Already republished: rewrite the files, never rebuild -- a second clone is wrong.
        if already {
            return Ok(ToWrite::Reusing);
        }
        let Some(slot) = self
            .slots_assigned
            .iter()
            .find(|slot| slot.player == player)
            .cloned()
        else {
            return Ok(ToWrite::Nothing);
        };
        let axes = profiles::load(&slot.pad, None)
            .map(|profile| profile.axes)
            .unwrap_or_default();
        let tuning = publish::tuning_for(&slot.pad);
        let mapping = self.mapping_in_play(&slot.pad);
        let faces = self.faces_for(&slot.pad, &mapping);
        let node = self.reserved_nodes.remove(&slot.player);
        let mut reserved = self.reserved.remove(&slot.player);
        let made = clone::create_on(
            &slot.pad,
            slot.player,
            self.mode,
            &axes,
            tuning,
            true,
            &mapping,
            &faces,
            &mut reserved,
        );
        // Whatever went wrong, a seat a launch is bound to keeps its device.
        if let (Some(device), Some(node)) = (reserved, node) {
            self.reserved.insert(slot.player, device);
            self.reserved_nodes.insert(slot.player, node);
        }
        let vpad = made?;
        let Some(republisher) = self.republisher.as_mut() else {
            return Ok(ToWrite::Nothing);
        };
        let index = republisher.add(vpad);
        let added = &republisher.pads[index];
        let (source, clone_fd) = (added.source.as_fd(), added.clone.asked_fd());
        let sensor = added.sensor.as_ref().map(|sensor| sensor.as_fd());
        if let Err(error) = self.reactor.watch(source, Watched::Source(index)) {
            warn!("player {player}: could not watch its source: {error}");
        }
        if let Err(error) = self.reactor.watch(clone_fd, Watched::Clone(index)) {
            warn!("player {player}: could not watch its clone: {error}");
        }
        if let Some(sensor) = sensor {
            if let Err(error) = self.reactor.watch(sensor, Watched::Motion(index)) {
                warn!("player {player}: could not watch its motion sensor: {error}");
            }
        }
        self.sync_republish_pause();
        info!(
            "player {player} joined; {} pad(s) republished, the rest untouched",
            self.slots_assigned.len()
        );
        Ok(ToWrite::Reusing)
    }

    /// Write what a join left to write.
    fn write_after_join(&mut self, write: ToWrite) {
        match write {
            ToWrite::Afresh => self.rewrite_consumers(),
            ToWrite::Reusing => self.rewrite_consumers_reusing(),
            ToWrite::Nothing => {}
        }
    }

    fn start_republisher(&mut self) -> Result<(), clone::CloneError> {
        self.bring_up_republisher()?;
        self.rewrite_consumers();
        info!("republishing {} pad(s)", self.slots_assigned.len());
        Ok(())
    }

    /// Everything `start_republisher` does but writing the consumers' files.
    fn bring_up_republisher(&mut self) -> Result<(), clone::CloneError> {
        self.stop_republisher();
        let mut vpads = Vec::with_capacity(self.slots_assigned.len());
        let mut first_failure = None;
        let slots = self.slots_assigned.clone();
        for slot in &slots {
            let axes = profiles::load(&slot.pad, None)
                .map(|profile| profile.axes)
                .unwrap_or_default();
            let tuning = publish::tuning_for(&slot.pad);
            let mapping = self.mapping_in_play(&slot.pad);
            let faces = self.faces_for(&slot.pad, &mapping);
            // A seat a launch is already bound to keeps its node through a rebuild.
            let node = self.reserved_nodes.remove(&slot.player);
            let mut reserved = self.reserved.remove(&slot.player);
            let made = clone::create_on(
                &slot.pad,
                slot.player,
                self.mode,
                &axes,
                tuning,
                true,
                &mapping,
                &faces,
                &mut reserved,
            );
            if let (Some(device), Some(node)) = (reserved, node) {
                self.reserved.insert(slot.player, device);
                self.reserved_nodes.insert(slot.player, node);
            }
            match made {
                Ok(vpad) => vpads.push(vpad),
                Err(error) => {
                    warn!(
                        "player {}: not republished ({error}); its seat is kept",
                        slot.player
                    );
                    first_failure.get_or_insert(error);
                }
            }
        }
        if vpads.is_empty() {
            if let Some(error) = first_failure {
                return Err(error);
            }
        }
        let republisher = Republisher::new(vpads);
        for (index, vpad) in republisher.pads.iter().enumerate() {
            if let Err(error) = self
                .reactor
                .watch(vpad.source.as_fd(), Watched::Source(index))
            {
                warn!(
                    "player {}: could not watch its source: {error}",
                    vpad.player
                );
            }
            if let Err(error) = self
                .reactor
                .watch(vpad.clone.asked_fd(), Watched::Clone(index))
            {
                warn!("player {}: could not watch its clone: {error}", vpad.player);
            }
            if let Some(sensor) = vpad.sensor.as_ref() {
                if let Err(error) = self.reactor.watch(sensor.as_fd(), Watched::Motion(index)) {
                    warn!(
                        "player {}: could not watch its motion sensor: {error}",
                        vpad.player
                    );
                }
            }
        }
        info!(
            "republisher watching {:?}",
            republisher
                .pads
                .iter()
                .map(|vpad| (vpad.player, vpad.source.path()))
                .collect::<Vec<_>>()
        );
        self.republisher = Some(republisher);
        if let (Some(republisher), true) = (self.republisher.as_mut(), self.native.is_some()) {
            republisher.tap(true);
        }
        self.sync_republish_pause();
        Ok(())
    }

    /// Writes every consumer's config for the seats as they are now.
    fn rewrite_consumers(&mut self) {
        self.publish_cache.clear();
        self.rewrite_consumers_reusing();
    }

    /// The same for a join, which changes nothing about anybody already seated.
    fn rewrite_consumers_reusing(&mut self) {
        let reserved: Vec<u32> = self.reserved_nodes.keys().copied().collect();
        let last = self.game_in_play();
        let written = publish::write_all(
            &self.slots_assigned,
            self.mode,
            &reserved,
            last.as_ref(),
            self.keyboard_seat,
            &mut self.publish_cache,
        );
        self.sdl_lines = written.sdl_lines;
        self.awaiting_sdl = written.awaiting_sdl;
        let lines = events::sdl_mapping(&self.sdl_lines);
        self.broadcast(&lines);
    }

    fn stop_republisher(&mut self) {
        let Some(mut republisher) = self.republisher.take() else {
            return;
        };
        for vpad in &republisher.pads {
            let _ = self.reactor.unwatch(vpad.source.as_fd());
            let _ = self.reactor.unwatch(vpad.clone.asked_fd());
            if let Some(sensor) = vpad.sensor.as_ref() {
                let _ = self.reactor.unwatch(sensor.as_fd());
            }
        }
        let standing = self.slot_policy.standing();
        if standing == 0 {
            republisher.close();
            return;
        }
        // A fixed slot's clone outlives its pad: back to waiting, quiet, at its node.
        let mut kept: BTreeMap<u32, clone::Reserved> = BTreeMap::new();
        for (player, mut device) in republisher.into_clones() {
            if player > standing {
                continue;
            }
            if let Err(error) = clone::quiet(&mut device.device) {
                warn!("slot {player}: could not quiet its clone: {error}");
            }
            kept.insert(player, device);
        }
        let nodes = clone::nodes_of(&mut kept);
        for (player, device) in kept {
            match nodes.get(&player) {
                Some(node) => {
                    self.reserved_nodes.insert(player, node.clone());
                    self.reserved.insert(player, device);
                }
                None => warn!("slot {player}: its clone has no node; it is made again"),
            }
        }
    }

    /// Which pads are held back from their clones: a modal flow's, the focus's, a seat switched off, every one under a hold.
    fn sync_republish_pause(&mut self) {
        let focused = self
            .focus
            .as_ref()
            .map(|focus| (focus.player, focus.pad.clone()));
        let held: Vec<bool> = self
            .republisher
            .as_ref()
            .map(|republisher| {
                republisher
                    .pads
                    .iter()
                    .map(|vpad| {
                        self.modal_reads(&vpad.pad.path)
                            || focused.as_ref().is_some_and(|(player, pad)| {
                                *player == vpad.player && *pad == vpad.pad.path
                            })
                            || self.ports_off.contains_key(&vpad.player)
                            || self.held_by.is_some()
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(republisher) = self.republisher.as_mut() {
            for (index, held) in held.into_iter().enumerate() {
                republisher.hold_back(index, held);
            }
            republisher.set_rumble_off(&self.rumble_off);
        }
    }

    fn reap_dead_pads(&mut self) {
        let Some(republisher) = &self.republisher else {
            return;
        };
        for index in republisher.dead() {
            if let Some(vpad) = republisher.pads.get(index) {
                let _ = self.reactor.unwatch(vpad.source.as_fd());
            }
        }
    }

    fn republish_if_stale(&mut self) {
        let clock = now();
        if clock - self.last_stale_check < STALE_CHECK_SECONDS {
            return;
        }
        self.last_stale_check = clock;
        let Some(republisher) = self.republisher.as_ref() else {
            return;
        };
        let stale: Vec<(usize, u32, Pad)> = republisher
            .pads
            .iter()
            .enumerate()
            .filter(|(_, vpad)| vpad.gone || !pad::still_there(&vpad.pad))
            .map(|(index, vpad)| (index, vpad.player, vpad.pad.clone()))
            .collect();
        if stale.is_empty() {
            return;
        }
        let pads = discover();
        let mut taken: Vec<PathBuf> = self
            .slots_assigned
            .iter()
            .filter(|slot| pad::still_there(&slot.pad))
            .map(|slot| slot.pad.path.clone())
            .collect();
        for (index, player, was) in stale {
            let Some(found) = pad::returned(&was, &pads, &taken).cloned() else {
                debug!("player {player}: {} is still away", clean(&was.name));
                continue;
            };
            if self.resume_seat(index, player, &found) {
                taken.push(found.path);
            }
        }
    }

    /// The pad of seat `player` is back as `found`: it takes its clone back where
    /// the game holds it. Nobody else's seat is touched.
    fn resume_seat(&mut self, index: usize, player: u32, found: &Pad) -> bool {
        let mut source = match clone::open_source(found, true) {
            Ok(source) => source,
            Err(error) => {
                debug!("player {player}: not resumed yet ({error})");
                return false;
            }
        };
        source.drain();
        let Some(republisher) = self.republisher.as_mut() else {
            return false;
        };
        if let Some(vpad) = republisher.pads.get(index) {
            let _ = self.reactor.unwatch(vpad.source.as_fd());
        }
        republisher.resume(index, found.clone(), source);
        if let Some(vpad) = republisher.pads.get(index) {
            if let Err(error) = self
                .reactor
                .watch(vpad.source.as_fd(), Watched::Source(index))
            {
                warn!("player {player}: could not watch its source: {error}");
            }
        }
        if let Some(slot) = self
            .slots_assigned
            .iter_mut()
            .find(|slot| slot.player == player)
        {
            slot.pad = found.clone();
        }
        info!(
            "player {player}: {} is back at {}; its clone is kept",
            clean(&found.name),
            found.event()
        );
        self.attached
            .live
            .insert(profiles::signature_of(found), player);
        self.save_assignments();
        self.rewrite_consumers_reusing();
        let event = self.controller_event(announce::ACTION_ADDED, player, found, "");
        self.broadcast(&event);
        // The roster names the seat's node; without this it keeps the dropped one.
        let state = self.state_event();
        self.broadcast(&state);
        true
    }

    /// The seat `pad` is coming back to: one of its signature whose pad is away,
    /// at its address first; else any seat of its signature (a second pad of one model).
    fn seat_returning_to(&self, pad: &Pad) -> Option<usize> {
        let signature = profiles::signature_of(pad);
        let same: Vec<usize> = self
            .slots_assigned
            .iter()
            .enumerate()
            .filter(|(_, slot)| profiles::signature_of(&slot.pad) == signature)
            .map(|(at, _)| at)
            .collect();
        let away = |at: &usize| !pad::still_there(&self.slots_assigned[*at].pad);
        same.iter()
            .copied()
            .filter(away)
            .find(|at| {
                let was = &self.slots_assigned[*at].pad;
                was.phys == pad.phys && was.uniq == pad.uniq
            })
            .or_else(|| same.iter().copied().find(away))
            .or_else(|| same.first().copied())
    }

    fn poll_controller_changes(&mut self, scan: &mut Scan) {
        let event_nodes = hotplug::event_nodes_since(&self.tick_nodes);
        self.tick_nodes = Arc::clone(&event_nodes);
        self.lap("attach_nodes");
        let live = self.triton_live_slots(&event_nodes);
        let nodes = if live.is_empty() {
            event_nodes
        } else {
            let mut nodes = (*event_nodes).clone();
            nodes.extend(live);
            Arc::new(nodes)
        };
        self.lap("triton");
        if Some(&nodes) == self.last_attach_nodes.as_ref() {
            return;
        }
        // A claim's own clone is a node; looking at every device for it found nothing but delay.
        let own = self.own_nodes();
        self.lap("own_nodes");
        let only_ours = self.last_attach_nodes.as_ref().is_some_and(|last| {
            last.symmetric_difference(&nodes)
                .all(|node| own.contains(node))
        });
        if only_ours {
            self.last_attach_nodes = Some(nodes);
            return;
        }
        let clock = now();
        if clock - self.last_attach_scan < hotplug::ATTACH_SCAN_SECONDS {
            return;
        }
        self.last_attach_scan = clock;
        self.last_attach_nodes = Some(nodes);

        if self.state == STATE_ASSIGNING {
            self.admit_late_pads(scan);
            return;
        }
        let seated: Vec<PathBuf> = self
            .slots_assigned
            .iter()
            .map(|slot| slot.pad.path.clone())
            .collect();
        let present: BTreeMap<String, Pad> = scan
            .present(&seated)
            .into_iter()
            .map(|pad| (profiles::signature_of(&pad), pad))
            .collect();
        self.lap("discover");
        let changes = self.attached.diff(&present.keys().cloned().collect());
        for signature in changes.departed {
            self.announce_departure(&signature);
            self.forward_ready_presses();
        }
        self.lap("departures");
        for signature in changes.arrived {
            if let Some(pad) = present.get(&signature) {
                self.announce_arrival(pad.clone());
                self.forward_ready_presses();
            }
        }
        self.lap("arrivals");
    }

    fn triton_live_slots(&mut self, event_nodes: &Arc<BTreeSet<String>>) -> BTreeSet<String> {
        if self.triton_checked_for.as_ref() != Some(event_nodes) {
            self.triton_checked_for = Some(Arc::clone(event_nodes));
            self.triton_present = !triton::slots(false).is_empty();
            if !self.triton_present {
                if let Some(probe) = &self.triton_probe {
                    probe.forget();
                }
                triton::set_known_live(None);
            }
        }
        if !self.triton_present {
            return BTreeSet::new();
        }
        if self.triton_probe.is_none() {
            match crate::probe::Probe::spawn(triton_live) {
                Ok(probe) => self.triton_probe = Some(probe),
                Err(error) => warn!("no thread for the Triton probe ({error}): asking here"),
            }
        }
        let Some(probe) = &self.triton_probe else {
            return triton_live();
        };
        let clock = now();
        if clock - self.last_triton_scan >= TRITON_SCAN_SECONDS {
            self.last_triton_scan = clock;
            probe.ask();
        }
        probe.live()
    }

    /// Holds the keyboard and mouse siblings of every pad that matters, recomputed only on change.
    fn hold_siblings(&mut self) {
        let nodes = self
            .last_attach_nodes
            .clone()
            .unwrap_or_else(|| Arc::new(hotplug::event_nodes()));
        // A twin goes with its seat, or with its device: a node number is reused.
        let moved = self.held_for.as_ref().map(|held| &held.0) != Some(&nodes);
        let slots = &self.slots_assigned;
        self.steam_twins.retain(|(player, pad), steam| {
            slots
                .iter()
                .any(|slot| slot.player == *player && slot.pad.path == *pad)
                && (!moved || still_the_same(steam))
        });
        let twins: Vec<PathBuf> = self
            .steam_twins
            .values()
            .map(|steam| steam.path.clone())
            .collect();
        let mut pads: Vec<&Pad> = self.slots_assigned.iter().map(|slot| &slot.pad).collect();
        if self.seating.is_open() {
            pads.extend(self.seating.pads().iter());
        }
        let mut paths: Vec<PathBuf> = pads.iter().map(|pad| pad.path.clone()).collect();
        paths.sort();
        paths.dedup();
        let listening = self.listening_for_space();
        let key = (nodes, paths, twins, listening);
        if self.held_for.as_ref() == Some(&key) {
            return;
        }
        let known = siblings::scan(&pads);
        self.tick_laps.lap("siblings_scan");
        let wanted: BTreeSet<PathBuf> = pads
            .iter()
            .flat_map(|pad| siblings::of(pad, &known))
            .chain(key.2.iter().cloned())
            .collect();
        self.held.sync(&wanted);
        self.lap("siblings_hold");
        // The desk's keyboards are read, not held, only while a hold could seat one.
        if listening {
            self.deskkeys.refresh(&wanted);
        } else {
            self.deskkeys.close_all();
        }
        self.held_for = Some(key);
    }

    /// SDL answered for a pad whose mapping was guessed while it was asked.
    fn upgrade_guessed_mappings(&mut self) {
        let answers = danstick_input::sdlprobe::answered();
        if answers == self.sdl_answers {
            return;
        }
        self.sdl_answers = answers;
        // Most answers are for pads only being watched, with nothing guessed to upgrade.
        if self.awaiting_sdl && self.republisher.is_some() {
            self.rewrite_consumers_reusing();
        }
    }

    /// Whether a held space bar could seat the keyboard right now.
    fn listening_for_space(&self) -> bool {
        if std::env::var(ENV_NO_KEYBOARD_HOLD).as_deref() == Ok("1") {
            return false;
        }
        self.seating.is_open()
            && self.keyboard_seat.is_none()
            && self.session.is_none()
            // No seat left to fill towards: nothing to read a keyboard for.
            && danstick_core::announce::next_player(&self.taken_seats())
                <= self.slots.max(self.seating.seats())
    }

    /// A held space bar seats the keyboard, reported as a hold like a pad's.
    fn tick_keyboard_hold(&mut self) {
        if !self.listening_for_space() || self.state == STATE_ASSIGNING {
            self.keyboard_hold.reset();
            return;
        }
        let mut hold = std::mem::take(&mut self.keyboard_hold);
        self.deskkeys.drain(|device, kind, code, value, age| {
            hold.feed(device, kind, code, value, now() - age)
        });
        // A keyboard dropped mid-hold (a pad's own, once the pad is known) never sends its release.
        hold.retain(|device| self.deskkeys.reads(device));
        let tick = hold.tick(now(), self.seating.hold_seconds());
        self.keyboard_hold = hold;

        if let Some(fraction) = tick.progress {
            let player = danstick_core::announce::next_player(&self.taken_seats());
            self.broadcast(&events::progress(
                fraction,
                danstick_core::keyboard::SEAT_NAME,
                "",
                Some(player),
            ));
        }
        if tick.released {
            self.broadcast(&events::progress(
                0.0,
                danstick_core::keyboard::SEAT_NAME,
                "",
                None,
            ));
        }
        if tick.claimed {
            let nodes: Vec<String> = tick
                .by
                .and_then(|device| self.deskkeys.path_of(device))
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .into_iter()
                .collect();
            info!(
                "seating: a held space bar on {} <- the keyboard",
                nodes.join(",")
            );
            // Before `seat_keyboard`, whose own work can outlast a tick.
            self.deskkeys.close_all();
            self.held_for = None;
            self.seat_keyboard(nodes);
        }
    }

    /// A pad switched on during a session joins it, grabbed and watched like the others.
    fn admit_late_pads(&mut self, scan: &mut Scan) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let late: Vec<Pad> = scan
            .pads()
            .iter()
            .filter(|pad| {
                session
                    .index_of(&pad.path)
                    .is_none_or(|index| session.is_gone(index))
            })
            .cloned()
            .collect();
        if late.is_empty() {
            return;
        }
        let mut admitted = 0;
        let mut retry = false;
        for pad in late {
            let name = clean(&pad.name);
            let path = pad.path.clone();
            match session.admit(pad) {
                Ok(index) => {
                    self.late_attempts.remove(&path);
                    let Some(source) = session.sources().get(index) else {
                        continue;
                    };
                    match self.reactor.watch(source.as_fd(), Watched::Session(index)) {
                        Ok(()) => {
                            info!("session: {name} joined late as pad {index}");
                            admitted += 1;
                        }
                        Err(error) => warn!("session: could not watch {name}: {error}"),
                    }
                }
                Err(error) => {
                    // udev grants access a beat after the node appears; retry on the next scan.
                    let tries = self.late_attempts.entry(path).or_insert(0);
                    *tries += 1;
                    if *tries < hotplug::ATTACH_ATTEMPTS {
                        debug!("session: {name} not admitted yet ({error}); retrying");
                        retry = true;
                    } else {
                        warn!("session: {name} could not be admitted ({error}); giving up");
                    }
                }
            }
        }
        if admitted > 0 {
            let count = session.present();
            self.broadcast(&events::pads(count));
        }
        if retry {
            self.last_attach_nodes = None;
        }
    }

    fn announce_departure(&mut self, signature: &str) {
        let Some(player) = self.attached.live.remove(signature) else {
            return;
        };
        let Some(gone) = self
            .slots_assigned
            .iter()
            .find(|slot| slot.player == player)
            .map(|slot| slot.pad.clone())
        else {
            return;
        };
        info!("player {player}: {} unplugged", clean(&gone.name));
        let event = self.controller_event(announce::ACTION_REMOVED, player, &gone, "");
        self.broadcast(&event);
    }

    fn announce_arrival(&mut self, pad: Pad) {
        let signature = profiles::signature_of(&pad);
        if let Some(at) = self.away.iter().position(|entry| {
            entry.name == pad.name
                && entry.vid == pad.vid
                && entry.pid == pad.pid
                && (entry.phys == pad.phys || entry.path == pad.path)
        }) {
            let entry = self.away.remove(at);
            info!("player {}: {} is back", entry.player, clean(&pad.name));
            self.slots_assigned.push(Slot {
                player: entry.player,
                pad: pad.clone(),
            });
            self.attached.live.insert(signature.clone(), entry.player);
            self.rebuild_for_attach(entry.player, &pad);
            return;
        }
        if let Some(at) = self.seat_returning_to(&pad) {
            let player = self.slots_assigned[at].player;
            if !pad::still_there(&self.slots_assigned[at].pad) {
                let index = self.republisher.as_ref().and_then(|republisher| {
                    republisher
                        .pads
                        .iter()
                        .position(|vpad| vpad.player == player)
                });
                if let Some(index) = index {
                    // Not resumed yet (udev's permissions lag): the stale check tries again.
                    self.resume_seat(index, player, &pad);
                    return;
                }
                self.slots_assigned[at].pad = pad.clone();
            }
            self.attached.live.insert(signature, player);
            self.rebuild_for_attach(player, &pad);
            return;
        }
        if !publish::has_mapping(&pad) {
            info!(
                "{} attached with no stored mapping; not binding it",
                clean(&pad.name)
            );
            let event = self.controller_event(
                announce::ACTION_UNCONFIGURED,
                0,
                &pad,
                announce::REASON_UNMAPPED,
            );
            self.broadcast(&event);
            return;
        }
        if std::env::var(ENV_NO_AUTOATTACH).as_deref() == Ok("1") {
            info!(
                "{} attached; not binding it ({ENV_NO_AUTOATTACH})",
                clean(&pad.name)
            );
            return;
        }
        let player = announce::next_player(&self.taken_seats());
        if player > danstick_core::slots::MAX_COUNT {
            warn!(
                "{} attached but every player slot is taken",
                clean(&pad.name)
            );
            return;
        }
        self.slots_assigned.push(Slot {
            player,
            pad: pad.clone(),
        });
        self.attached.live.insert(signature.clone(), player);
        info!("player {player}: {} attached mid-session", clean(&pad.name));
        if self.rebuild_for_attach(player, &pad) {
            self.attached.attempts.remove(&signature);
            return;
        }
        self.slots_assigned.retain(|slot| slot.player != player);
        self.attached.live.remove(&signature);
        if !self.attached.failed(&signature) {
            self.last_attach_nodes = None;
            return;
        }
        warn!(
            "{} could not be opened after {} attempts; giving up",
            clean(&pad.name),
            hotplug::ATTACH_ATTEMPTS
        );
        let event = self.controller_event(
            announce::ACTION_UNCONFIGURED,
            0,
            &pad,
            announce::REASON_UNREADABLE,
        );
        self.broadcast(&event);
    }

    fn rebuild_for_attach(&mut self, player: u32, pad: &Pad) -> bool {
        if let Err(error) = self.start_republisher() {
            warn!(
                "could not republish after {} attached: {error}",
                clean(&pad.name)
            );
            return false;
        }
        if self.republisher.is_some() {
            self.state = STATE_READY;
        }
        self.save_assignments();
        let event = self.controller_event(announce::ACTION_ADDED, player, pad, "");
        self.broadcast(&event);
        true
    }

    fn controller_event(&mut self, action: &str, player: u32, pad: &Pad, reason: &str) -> Value {
        let last = self.game_in_play();
        let console = last.as_ref().map(|g| g.console.clone()).unwrap_or_default();
        let game = last.as_ref().map(|g| g.key.clone()).unwrap_or_default();

        let mut live: BTreeMap<u32, (String, emit::Identity)> = BTreeMap::new();
        if let Some(republisher) = self.republisher.as_mut() {
            for vpad in &mut republisher.pads {
                let node = vpad.node().unwrap_or_default();
                let identity = emit::Identity {
                    bustype: vpad.identity.bustype,
                    vendor: vpad.identity.vendor,
                    product: vpad.identity.product,
                    version: vpad.identity.version,
                };
                live.insert(vpad.player, (node, identity));
            }
        }

        let attach = |player: u32, pad: &Pad| -> announce::Attached {
            let identity = live
                .get(&player)
                .map(|(_, identity)| *identity)
                .unwrap_or_else(|| publish::identity_of(pad, player, self.mode));
            let name = emit::virtual_name(player);
            let facts = publish::pad_facts(pad);
            announce::Attached {
                player,
                controller: announce::Controller {
                    name: pad.name.clone(),
                    vid: pad.vid,
                    pid: pad.pid,
                    path: pad.path.display().to_string(),
                    phys: pad.phys.clone(),
                    uniq: pad.uniq.clone(),
                    signature: profiles::signature_of(pad),
                    visible: pad.visible,
                },
                virtual_pad: Some(announce::Virtual {
                    node: live
                        .get(&player)
                        .map(|(node, _)| node.clone())
                        .unwrap_or_default(),
                    phys: clone::virtual_phys(player),
                    vid: identity.vendor,
                    pid: identity.product,
                    bustype: identity.bustype,
                    guid: emit::virtual_guid(player, identity),
                    identity_mode: self.mode.as_str().to_owned(),
                    name: name.clone(),
                }),
                sdl_mapping: publish::stored_sdl_line(
                    player, pad, identity, &facts, &console, &game,
                ),
            }
        };
        let subject = attach(player, pad);
        let roster: Vec<announce::Attached> = self
            .slots_assigned
            .iter()
            .filter(|slot| {
                self.attached
                    .live
                    .contains_key(&profiles::signature_of(&slot.pad))
            })
            .map(|slot| attach(slot.player, &slot.pad))
            .collect();
        announce::controller_event(
            action,
            &subject,
            &roster,
            &console,
            &game,
            &runtime::build_id_of_binary(),
            reason,
        )
    }

    /// Why a first-time controller must not open setup, or None.
    fn autosetup_blocked(&self) -> Option<&'static str> {
        if std::env::var(ENV_NO_AUTOSETUP).as_deref() == Ok("1") {
            return Some("disabled by DANSTICK_NO_AUTOSETUP");
        }
        if self.state == STATE_ASSIGNING {
            return Some("a session is already open");
        }
        if self.modal_open() {
            return Some("a controller is being set up");
        }
        let clock = now();
        if !self
            .clients
            .values()
            .any(|client| clock - client.connected_at >= AUTOSETUP_CLIENT_SECONDS)
        {
            return Some("no front-end is connected");
        }
        if !self.scope_leases.is_empty() {
            return Some("a game is running");
        }
        None
    }

    fn poll_new_controllers(&mut self, scan: &mut Scan) {
        let clock = now();
        if clock - self.last_pad_scan < PAD_SCAN_SECONDS {
            return;
        }
        self.last_pad_scan = clock;
        let nodes = hotplug::event_nodes();
        let stamp = stamp_of(&self.prompted_path);
        if self.last_scan_signature.as_ref() == Some(&(nodes.clone(), stamp)) {
            return;
        }
        if self.autosetup_blocked().is_some() {
            return;
        }
        self.last_scan_signature = Some((nodes, stamp));
        self.reload_prompted_if_changed();

        let mut fresh: BTreeMap<String, Pad> = BTreeMap::new();
        for pad in scan.pads() {
            let signature = profiles::signature_of(pad);
            if self.prompted.contains(&signature) || publish::has_mapping(pad) {
                continue;
            }
            fresh.insert(signature, pad.clone());
        }
        if fresh.is_empty() {
            return;
        }
        let mut names: Vec<String> = fresh.values().map(|pad| clean(&pad.name)).collect();
        names.sort();
        self.prompted.extend(fresh.into_keys());
        self.save_prompted();
        info!(
            "first time seeing {} -- opening controller setup",
            names.join(", ")
        );
        self.broadcast(&events::newpad(&names));
        self.begin(self.slots);
    }

    fn reload_prompted_if_changed(&mut self) {
        let stamp = stamp_of(&self.prompted_path);
        if stamp != self.prompted_stamp {
            self.prompted_stamp = stamp;
            self.prompted = runtime::read_prompted(&self.prompted_path);
        }
    }

    fn save_prompted(&mut self) {
        if let Err(error) = runtime::write_prompted(&self.prompted_path, &self.prompted) {
            warn!("could not record prompted controllers: {error}");
        }
        self.prompted_stamp = stamp_of(&self.prompted_path);
    }

    fn taken_seats(&self) -> Vec<u32> {
        self.slots_assigned
            .iter()
            .map(|slot| slot.player)
            .chain(self.away.iter().map(|entry| entry.player))
            .chain(self.keyboard_seat)
            .collect()
    }

    fn published_players(&self) -> Vec<u32> {
        self.republisher
            .as_ref()
            .map(|republisher| republisher.pads.iter().map(|vpad| vpad.player).collect())
            .unwrap_or_default()
    }

    fn players_payload(&self) -> Vec<PlayerState> {
        let source: Vec<(u32, Pad)> = match &self.session {
            Some(session) => session
                .claimed_pads()
                .into_iter()
                .map(|(player, pad)| (player, pad.clone()))
                .collect(),
            None => self
                .slots_assigned
                .iter()
                .map(|slot| (slot.player, slot.pad.clone()))
                .collect(),
        };
        let live = self.published_players();
        let mut players: Vec<PlayerState> = source
            .into_iter()
            .map(|(player, pad)| PlayerState {
                player,
                name: clean(&pad.name),
                node: pad.event().to_owned(),
                icon: publish::icon_for(&pad, &self.icon_overrides).to_owned(),
                configured: publish::has_mapping(&pad),
                mappings: publish::mapping_scopes(&pad),
                thin: publish::thin_scopes(&pad),
                own_controls: publish::in_play(&pad, &self.playing.console, &self.playing.game).own,
                published: live.contains(&player),
                keyboard: false,
                mouse: false,
                keyboards: Vec::new(),
            })
            .collect();
        if let Some(seat) = self.keyboard_seat.filter(|_| self.session.is_none()) {
            let mut state = danstick_core::keyboard::seat_state(seat);
            state.keyboards = self.keyboard_nodes.clone();
            players.push(state);
        }
        players.sort_by_key(|state| state.player);
        players
    }

    /// Seats the keyboard as the next player, naming the `nodes` that asked; none is grabbed.
    fn seat_keyboard(&mut self, nodes: Vec<String>) {
        if self.session.is_some() {
            self.broadcast(&events::error("a session is open; cancel it first"));
            return;
        }
        if let Some(seat) = self.keyboard_seat {
            self.broadcast(&events::error(format!(
                "the keyboard is already player {seat}"
            )));
            return;
        }
        let player = danstick_core::announce::next_player(&self.taken_seats());
        let seats = self.slots.max(self.seating.seats());
        if player > seats {
            self.broadcast(&events::error("every seat is taken"));
            return;
        }
        self.keyboard_seat = Some(player);
        self.keyboard_nodes = nodes;
        info!("seating: player {player} <- the keyboard");
        let state = danstick_core::keyboard::seat_state(player);
        let mut claim = events::claim(player, &state.name, "", &state.icon, true);
        claim["keyboards"] = serde_json::json!(self.keyboard_nodes);
        self.broadcast(&claim);
        // Consumers are rewritten for the seat change; the clones are untouched.
        self.rewrite_consumers();
        self.save_assignments();
        let state = self.state_event();
        self.broadcast(&state);
    }

    /// The `/dev/input` nodes danstick made itself: its clones and reserved seats.
    fn own_nodes(&mut self) -> BTreeSet<String> {
        self.virtual_paths()
            .into_values()
            .filter_map(|path| path.rsplit('/').next().map(str::to_owned))
            .collect()
    }

    fn virtual_paths(&mut self) -> BTreeMap<u32, String> {
        let mut paths: BTreeMap<u32, String> = self
            .reserved_nodes
            .iter()
            .map(|(player, node)| (*player, node.clone()))
            .collect();
        if let Some(republisher) = self.republisher.as_mut() {
            for vpad in &mut republisher.pads {
                if let Some(node) = vpad.node() {
                    paths.insert(vpad.player, node);
                }
            }
        }
        paths
    }

    fn state_event(&self) -> Value {
        events::state(
            self.state,
            self.slots,
            self.players_payload(),
            runtime::build_id_of_binary(),
            self.mode.as_str(),
            self.follow,
            self.seating.is_open(),
            self.seating.hold_seconds(),
            self.reserved_payload(),
            self.slot_policy,
            self.playing.clone(),
            self.focus.as_ref().map(|focus| focus.player),
            self.native.is_some(),
            self.ports_off.keys().copied().collect(),
            self.rumble_off.iter().copied().collect(),
            self.republisher
                .as_ref()
                .map(Republisher::flood_counters)
                .unwrap_or_default(),
            self.held_by.is_some(),
        )
    }

    /// The seats published for a launch to bind, newest state of each.
    fn reserved_payload(&self) -> Vec<danstick_core::state::ReservedSeat> {
        self.reserved_nodes
            .iter()
            .filter_map(|(player, node)| {
                let identity = publish::xbox_identity(self.mode, *player)?;
                Some(danstick_core::state::ReservedSeat {
                    player: *player,
                    node: node.clone(),
                    name: danstick_core::emit::virtual_name(*player),
                    guid: danstick_core::emit::virtual_guid(*player, identity),
                })
            })
            .collect()
    }

    fn save_assignments(&self) {
        let mut entries: Vec<assignments::Assignment> = self
            .slots_assigned
            .iter()
            .map(to_input_assignment)
            .collect();
        entries.extend(self.away.iter().cloned());
        entries.extend(self.keyboard_seat.map(assignments::keyboard_assignment));
        entries.sort_by_key(|entry| entry.player);
        if let Err(error) = assignments::save(&self.state_path, &entries) {
            warn!("could not save assignments: {error}");
        }
    }
}

/// The slots `DANSTICK_SLOTS` and its siblings ask for.
fn configured_slots() -> slots::Policy {
    let (policy, complaints) = slots::Policy::from_env(|name| std::env::var(name).ok());
    for complaint in complaints {
        warn!("{complaint}; left at its default");
    }
    policy
}

fn as_player(player: i64) -> u32 {
    u32::try_from(player).unwrap_or(0)
}

const FOLLOW_POLL_SECONDS: f64 = 0.25;

/// Whether `pid` is still around, even if it is not ours to signal.
fn process_exists(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return false;
    };
    !matches!(
        rustix::process::test_kill_process(pid),
        Err(rustix::io::Errno::SRCH)
    )
}

/// Whether `pad`'s node is still the device it was, and not another given its number.
fn still_the_same(pad: &Pad) -> bool {
    pad.path
        .file_name()
        .and_then(|node| std::fs::canonicalize(Path::new("/sys/class/input").join(node)).ok())
        .is_some_and(|now| now == pad.syspath)
}

fn raw_events(events: &[evdev::InputEvent]) -> Vec<Raw> {
    events
        .iter()
        .map(|event| Raw {
            kind: event.event_type().0,
            code: event.code(),
            value: event.value(),
        })
        .collect()
}

/// Puts a game a client says is being played at the front of the scope picker's recent list.
fn remember_game(console: &str, key: &str) {
    if console.is_empty() || key.is_empty() {
        return;
    }
    let title = runtime::read_recent_games()
        .into_iter()
        .find(|game| game.key == key)
        .map(|game| game.title)
        .unwrap_or_default();
    let game = runtime::Game {
        console: console.to_owned(),
        key: key.to_owned(),
        title,
    };
    if let Err(error) = runtime::write_last_game(&game) {
        warn!("could not remember {key:?} as played: {error}");
    }
}

fn stamp_of(path: &Path) -> i128 {
    std::fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_nanos() as i128)
        .unwrap_or(0)
}

fn daemon_alive(path: &Path) -> bool {
    UnixStream::connect(path).is_ok()
}

/// Every Triton slot that answers. Slow: a USB control transfer a slot.
fn triton_live() -> BTreeSet<String> {
    let live: BTreeSet<PathBuf> = triton::live_signature().into_iter().collect();
    let names = live.iter().map(|path| path.display().to_string()).collect();
    // Discovery reads this answer instead of probing on the loop thread.
    triton::set_known_live(Some(live));
    names
}
