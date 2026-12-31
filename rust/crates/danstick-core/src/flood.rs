//! What each stream does when it floods (danstick#64). The numbers only: nothing obeys them yet.

use serde::Serialize;

pub const POSITION_GAP_MS: u64 = 10;
pub const OUTPUT_GAP_MS: u64 = 20;

/// What a flood cost one seat.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Counters {
    pub positions_replaced: u64,
    pub positions_stale: u64,
    pub motion_summed: u64,
    pub output_replaced: u64,
    pub clone_dropped: u64,
}
