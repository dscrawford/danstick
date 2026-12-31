//! What a sweep point is, and what running one hands back.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The wall clock in nanoseconds, the clock evdev stamps events with.
pub fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_nanos() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// In process: a pty for each pad's hidraw node and a pipe for each clone.
    Fake,
    /// The real republisher between uinput pads and uinput clones.
    Uinput,
}

/// Which streams run beside the presses, which are tapped in every one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Streams {
    Buttons,
    Sticks,
    Gyro,
    Rumble,
    All,
}

impl Streams {
    pub const EVERY: [Streams; 5] = [
        Streams::Buttons,
        Streams::Sticks,
        Streams::Gyro,
        Streams::Rumble,
        Streams::All,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Streams::Buttons => "buttons",
            Streams::Sticks => "sticks",
            Streams::Gyro => "gyro",
            Streams::Rumble => "rumble",
            Streams::All => "all",
        }
    }

    pub fn parse(name: &str) -> Option<Streams> {
        Streams::EVERY.into_iter().find(|s| s.name() == name)
    }

    pub fn sticks(self) -> bool {
        matches!(self, Streams::Sticks | Streams::All)
    }

    pub fn gyro(self) -> bool {
        matches!(self, Streams::Gyro | Streams::All)
    }

    pub fn rumble(self) -> bool {
        matches!(self, Streams::Rumble | Streams::All)
    }
}

/// How whoever reads the clones and the motion server behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consumer {
    Fast,
    Slow,
    Stalled,
}

impl Consumer {
    pub const EVERY: [Consumer; 3] = [Consumer::Fast, Consumer::Slow, Consumer::Stalled];

    pub fn name(self) -> &'static str {
        match self {
            Consumer::Fast => "fast",
            Consumer::Slow => "slow",
            Consumer::Stalled => "stalled",
        }
    }

    pub fn parse(name: &str) -> Option<Consumer> {
        Consumer::EVERY.into_iter().find(|c| c.name() == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub pads: usize,
    pub rate_hz: u32,
    pub streams: Streams,
    pub consumer: Consumer,
}

/// Everything about a run that is not a sweep axis.
#[derive(Debug, Clone)]
pub struct Config {
    pub mode: Mode,
    pub tier: &'static str,
    pub duration: Duration,
    pub warmup: Duration,
    /// Button transitions a second on each pad, at most one per report.
    pub press_hz: u32,
    pub gyro_hz: u32,
    pub rumble_hz: u32,
    /// How long a slow consumer sleeps between reads.
    pub slow: Duration,
    pub stall: Duration,
    /// Whether clones wear the 360 layout, as a fixed-slot daemon's do.
    pub xbox: bool,
    /// Reports a fake hidraw node holds unread before it drops new ones.
    pub ring: usize,
}

/// One button transition written to a pad.
#[derive(Debug, Clone, Copy)]
pub struct Sent {
    pub code: u16,
    pub value: i32,
    pub at_ns: u64,
}

/// One key event read from a clone.
#[derive(Debug, Clone, Copy)]
pub struct Seen {
    pub code: u16,
    pub value: i32,
    /// When the clone took it: the kernel's stamp, or the fake sink's.
    pub stamp_ns: u64,
    pub read_ns: u64,
}

/// Counters read at the start and at the end of the measured window.
#[derive(Debug, Clone, Copy, Default)]
pub struct Snapshot {
    pub wall_ns: u64,
    pub process_cpu_ns: u64,
    pub daemon_cpu_ns: u64,
    /// read- and write-family syscalls made by the threads under test.
    pub daemon_rw: u64,
    pub allocs: u64,
    pub alloc_bytes: u64,
    pub reports: u64,
    pub events: u64,
    pub frames: u64,
    pub waits: u64,
    /// Microseconds the kernel has held this process's cgroups back for being over a CPU quota.
    pub throttled_us: u64,
}

/// What the motion client heard, for one DSU slot.
#[derive(Debug, Clone, Copy, Default)]
pub struct Motion {
    pub source_samples: u64,
    pub source_degrees: f64,
    pub packets: u64,
    pub first_counter: u32,
    pub last_counter: u32,
    pub client_degrees: f64,
    pub backwards: u64,
    pub last_stamp_us: u64,
}

/// What the fake Puck was told to do with its motors.
#[derive(Debug, Clone, Copy, Default)]
pub struct Rumbled {
    pub commands: u64,
    pub command_span_ns: u64,
    pub writes: u64,
    pub first_ns: Option<u64>,
    pub last_ns: u64,
    pub min_gap_ns: Option<u64>,
    pub last_command: u16,
    pub last_written: u16,
}

/// What one pad's run left behind.
#[derive(Debug, Clone, Default)]
pub struct PadRun {
    pub sent: Vec<Sent>,
    pub seen: Vec<Seen>,
    /// Presses the fake node dropped whole, as a full hidraw ring would.
    pub ring_lost: u64,
    pub ring_dropped_reports: u64,
    pub clone_dropped: u64,
    pub position_updates: u64,
    /// Frames the clone's reader saw in the window, and those of them that moved an axis.
    pub clone_frames: u64,
    pub position_frames: u64,
    /// What the seat's own counters say floods cost it, over the whole run.
    pub flood: danstick_core::flood::Counters,
    pub last_position: Option<i32>,
    pub expected_position: Option<i32>,
    pub unexpected_events: u64,
    pub motion: Option<Motion>,
    pub rumble: Option<Rumbled>,
}

#[derive(Debug, Clone, Default)]
pub struct Run {
    pub pads: Vec<PadRun>,
    pub before: Snapshot,
    pub after: Snapshot,
    pub notes: Vec<String>,
}

/// CPU time and read/write syscalls of this process's threads whose name starts with a prefix.
pub fn threads(prefixes: &[&str]) -> (u64, u64) {
    let mut cpu = 0;
    let mut rw = 0;
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return (0, 0);
    };
    for task in tasks.flatten() {
        let path = task.path();
        let Ok(name) = std::fs::read_to_string(path.join("comm")) else {
            continue;
        };
        if !prefixes.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        if let Ok(stat) = std::fs::read_to_string(path.join("schedstat")) {
            cpu += stat
                .split_whitespace()
                .next()
                .and_then(|ns| ns.parse::<u64>().ok())
                .unwrap_or(0);
        }
        if let Ok(io) = std::fs::read_to_string(path.join("io")) {
            for line in io.lines() {
                if let Some(count) = line
                    .strip_prefix("syscr: ")
                    .or_else(|| line.strip_prefix("syscw: "))
                {
                    rw += count.trim().parse::<u64>().unwrap_or(0);
                }
            }
        }
    }
    (cpu, rw)
}

/// Microseconds this process's cgroup and those above it have been throttled, 0 where unknown.
pub fn throttled_us() -> u64 {
    let own = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let own = own
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .unwrap_or("/");
    let mut group = std::path::Path::new("/sys/fs/cgroup").join(own.trim_start_matches('/'));
    let mut total = 0;
    while group.starts_with("/sys/fs/cgroup") {
        let stat = std::fs::read_to_string(group.join("cpu.stat")).unwrap_or_default();
        total += stat
            .lines()
            .find_map(|line| line.strip_prefix("throttled_usec "))
            .and_then(|count| count.trim().parse::<u64>().ok())
            .unwrap_or(0);
        if !group.pop() {
            break;
        }
    }
    total
}

pub fn process_cpu_ns() -> u64 {
    let spent = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
    spent.tv_sec as u64 * 1_000_000_000 + spent.tv_nsec as u64
}

/// A small deterministic generator, so two runs of a point send the same bytes.
#[derive(Debug, Clone, Copy)]
pub struct Rng(pub u64);

impl Rng {
    pub fn draw(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A value in `-span..=span`.
    pub fn around(&mut self, span: i32) -> i32 {
        (self.draw() % (2 * span as u64 + 1)) as i32 - span
    }
}

/// Sleep until `deadline_ns` on the wall clock, if it is still ahead.
pub fn sleep_until(deadline_ns: u64) {
    let now = now_ns();
    if deadline_ns > now {
        std::thread::sleep(Duration::from_nanos(deadline_ns - now));
    }
}
