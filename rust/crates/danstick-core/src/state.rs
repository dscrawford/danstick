//! The `state` event: what the daemon tells a client about itself.

use serde::{Deserialize, Serialize};

/// Where the daemon is in the assignment flow.
pub const STATE_IDLE: &str = "idle";
pub const STATE_ASSIGNING: &str = "assigning";
pub const STATE_READY: &str = "ready";

/// One player, as a client needs to draw it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerState {
    pub player: u32,
    /// Printable characters only: this reaches a filename and a screen.
    pub name: String,
    /// `eventN`, not the whole path.
    pub node: String,
    pub icon: String,
    /// Mapped, not merely known.
    pub configured: bool,
    /// Scopes with captures for this controller.
    pub mappings: Vec<String>,
    /// Scopes holding a walk too thin to drive a menu, passed over until walked again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thin: Vec<String>,
    /// Whether the game hears this seat on the pad's own controls, no walk being stored for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own_controls: bool,
    /// Whether this seat has a clone on the air.
    #[serde(default)]
    pub published: bool,
    /// The keyboard's seat: no device behind it, bound in every emulator by name.
    #[serde(default)]
    pub keyboard: bool,
    /// The same seat's mouse: the desk's pointer, bound wherever a port has one.
    #[serde(default)]
    pub mouse: bool,
    /// The keyboard seat's `eventN` nodes whose held space bar took it; empty when asked for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keyboards: Vec<String>,
}

/// The whole event.
// `Eq` is gone with `hold`: a length is a float and floats are not Eq.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateEvent {
    pub event: String,
    pub state: String,
    pub slots: u32,
    pub players: Vec<PlayerState>,
    pub build: String,
    pub pid: u32,
    pub identity: String,
    /// The pid this daemon ends with, when started with `--follow`.
    #[serde(default)]
    pub following: Option<u32>,
    /// Whether an unseated pad holding a button would take a seat right now.
    #[serde(default)]
    pub seating: bool,
    /// How long that hold has to run, in seconds.
    #[serde(default)]
    pub hold: f64,
    /// Seats published before anybody took them, for a launch to bind.
    #[serde(default)]
    pub reserved: Vec<ReservedSeat>,
    /// When a seat's clone is made: `fixed` slots exist before anybody sits in them.
    #[serde(default = "on_demand")]
    pub slot_mode: String,
    /// How many slots a `fixed` daemon keeps published.
    #[serde(default)]
    pub slot_count: u32,
    /// What a fixed slot does when its player leaves: `stay` or `destroy`.
    #[serde(default)]
    pub on_leave: String,
    /// How a pad's buttons land on a 360 clone: `position` or `label`.
    #[serde(default)]
    pub layout: String,
    /// What is being played: the scope each clone is built from.
    #[serde(default)]
    pub scope: Playing,
    /// The player whose pad a menu holds and hears, when one does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<u32>,
    /// Whether a client is watching every seated pad's own controls.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native: bool,
    /// Seats the game does not hear, switched off by `port`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports_off: Vec<u32>,
    /// Seats whose pad plays no rumble, switched off by `rumble`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rumble_off: Vec<u32>,
    /// What floods have cost each seat, by player; a seat that lost nothing is left out.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub flood: std::collections::BTreeMap<u32, crate::flood::Counters>,
    /// Whether every seat is held back from the game by `hold`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
}

/// The console and game in play, as `scope` set them; empty is the default scope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playing {
    #[serde(default)]
    pub console: String,
    #[serde(default)]
    pub game: String,
}

fn on_demand() -> String {
    crate::slots::Mode::OnDemand.as_str().to_owned()
}

/// One seat a launch can bind before anybody sits down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReservedSeat {
    pub player: u32,
    /// The clone's `/dev/input/eventN`.
    pub node: String,
    /// What SDL will call it, and the GUID it will match.
    pub name: String,
    pub guid: String,
}

impl StateEvent {
    pub fn new(
        state: &str,
        slots: u32,
        players: Vec<PlayerState>,
        build: String,
        pid: u32,
        identity: &str,
    ) -> StateEvent {
        StateEvent {
            event: "state".to_owned(),
            state: state.to_owned(),
            slots,
            players,
            build,
            pid,
            identity: identity.to_owned(),
            following: None,
            seating: false,
            hold: crate::assign::HOLD_SECONDS,
            reserved: Vec::new(),
            slot_mode: on_demand(),
            slot_count: crate::slots::DEFAULT_COUNT,
            on_leave: crate::slots::OnLeave::Stay.as_str().to_owned(),
            layout: crate::slots::Layout::Position.as_str().to_owned(),
            scope: Playing::default(),
            focus: None,
            native: false,
            ports_off: Vec::new(),
            rumble_off: Vec::new(),
            flood: std::collections::BTreeMap::new(),
            held: false,
        }
    }

    /// Report `policy` as the slots in force.
    pub fn with_slots(mut self, policy: crate::slots::Policy) -> StateEvent {
        self.slot_mode = policy.mode.as_str().to_owned();
        self.slot_count = policy.count;
        self.on_leave = policy.on_leave.as_str().to_owned();
        self.layout = policy.layout.as_str().to_owned();
        self
    }
}
