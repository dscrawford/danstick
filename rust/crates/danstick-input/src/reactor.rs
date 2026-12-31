//! One epoll set over every descriptor.

use std::cell::Cell;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::{Duration, Instant};

use rustix::event::epoll;
use rustix::time::{Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec};

/// What a readable descriptor belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watched {
    /// A physical pad, by index into the republisher's list.
    Source(usize),
    Clone(usize),
    Tick,
    /// The one-shot timer [`Reactor::arm_flush`] set: positions held back are due.
    Flush,
    Listener,
    Client(i32),
    Session(usize),
    Seating(usize),
    Motion(usize),
    Dsu,
    /// One pad opened on its own for a modal flow with no session.
    Solo,
}

// Low 4 bits: kind; tags 0..=8 are taken, so 16 is the ceiling before aliasing.
const TAG_BITS: u32 = 4;
const TAG_MASK: u64 = (1 << TAG_BITS) - 1;
const TAG_SOURCE: u64 = 0;
const TAG_CLONE: u64 = 1;
const TAG_LISTENER: u64 = 2;
const TAG_CLIENT: u64 = 3;
const TAG_SESSION: u64 = 4;
const TAG_SEATING: u64 = 5;
const TAG_MOTION: u64 = 6;
const TAG_DSU: u64 = 7;
const TAG_SOLO: u64 = 8;

impl Watched {
    fn token(self) -> u64 {
        match self {
            Watched::Source(index) => ((index as u64) << TAG_BITS) | TAG_SOURCE,
            Watched::Clone(index) => ((index as u64) << TAG_BITS) | TAG_CLONE,
            Watched::Tick => u64::MAX,
            Watched::Flush => u64::MAX - 1,
            Watched::Listener => TAG_LISTENER,
            Watched::Client(fd) => ((fd as u64) << TAG_BITS) | TAG_CLIENT,
            Watched::Session(index) => ((index as u64) << TAG_BITS) | TAG_SESSION,
            Watched::Seating(index) => ((index as u64) << TAG_BITS) | TAG_SEATING,
            Watched::Motion(index) => ((index as u64) << TAG_BITS) | TAG_MOTION,
            Watched::Dsu => TAG_DSU,
            Watched::Solo => TAG_SOLO,
        }
    }

    fn from_token(token: u64) -> Watched {
        if token == u64::MAX {
            return Watched::Tick;
        }
        if token == u64::MAX - 1 {
            return Watched::Flush;
        }
        let index = (token >> TAG_BITS) as usize;
        match token & TAG_MASK {
            TAG_CLONE => Watched::Clone(index),
            TAG_LISTENER => Watched::Listener,
            TAG_CLIENT => Watched::Client(index as i32),
            TAG_SESSION => Watched::Session(index),
            TAG_SEATING => Watched::Seating(index),
            TAG_MOTION => Watched::Motion(index),
            TAG_DSU => Watched::Dsu,
            TAG_SOLO => Watched::Solo,
            _ => Watched::Source(index),
        }
    }
}

const MAX_READY: usize = 32;

/// What one wakeup found, without allocating for it.
#[derive(Debug, Clone, Copy)]
pub struct Ready {
    items: [Watched; MAX_READY],
    count: usize,
}

impl Ready {
    pub fn iter(&self) -> impl Iterator<Item = Watched> + '_ {
        self.items[..self.count].iter().copied()
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

pub struct Reactor {
    epoll: OwnedFd,
    tick: OwnedFd,
    flush: OwnedFd,
    /// When the flush timer fires, so a wake that needs it no sooner makes no syscall.
    flush_at: Cell<Option<Instant>>,
    // Fixed buffer, not a Vec: a cleared Vec has length 0, and rustix reads length not capacity.
    raw: [MaybeUninit<epoll::Event>; MAX_READY],
}

impl std::fmt::Debug for Reactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reactor").finish_non_exhaustive()
    }
}

impl Reactor {
    /// An epoll set with a periodic tick already in it.
    pub fn new(tick_period: std::time::Duration) -> rustix::io::Result<Self> {
        let epoll = epoll::create(epoll::CreateFlags::CLOEXEC)?;
        let tick = rustix::time::timerfd_create(
            TimerfdClockId::Monotonic,
            TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK,
        )?;
        let period = Timespec {
            tv_sec: tick_period.as_secs() as i64,
            tv_nsec: i64::from(tick_period.subsec_nanos()),
        };
        rustix::time::timerfd_settime(
            &tick,
            TimerfdTimerFlags::empty(),
            &Itimerspec {
                it_interval: period,
                it_value: period,
            },
        )?;
        epoll::add(
            &epoll,
            &tick,
            epoll::EventData::new_u64(Watched::Tick.token()),
            epoll::EventFlags::IN,
        )?;
        let flush = rustix::time::timerfd_create(
            TimerfdClockId::Monotonic,
            TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK,
        )?;
        epoll::add(
            &epoll,
            &flush,
            epoll::EventData::new_u64(Watched::Flush.token()),
            epoll::EventFlags::IN,
        )?;
        Ok(Reactor {
            epoll,
            tick,
            flush,
            flush_at: Cell::new(None),
            raw: [MaybeUninit::uninit(); MAX_READY],
        })
    }

    pub fn watch(&self, fd: BorrowedFd<'_>, what: Watched) -> rustix::io::Result<()> {
        epoll::add(
            &self.epoll,
            fd,
            epoll::EventData::new_u64(what.token()),
            epoll::EventFlags::IN,
        )
    }

    /// Stop servicing a descriptor (dead nodes report readable forever).
    pub fn unwatch(&self, fd: BorrowedFd<'_>) -> rustix::io::Result<()> {
        epoll::delete(&self.epoll, fd)
    }

    /// Block until something is readable (tick is a descriptor; no timeout needed).
    pub fn wait(&mut self) -> rustix::io::Result<Ready> {
        self.wait_at_most(None)
    }

    /// What is readable right now, without waiting; what is left unhandled is reported again.
    pub fn ready_now(&mut self) -> rustix::io::Result<Ready> {
        self.wait_at_most(Some(&Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        }))
    }

    fn wait_at_most(&mut self, timeout: Option<&Timespec>) -> rustix::io::Result<Ready> {
        let mut ready = Ready {
            items: [Watched::Tick; MAX_READY],
            count: 0,
        };
        let (fired, _) = epoll::wait(&self.epoll, &mut self.raw[..], timeout)?;
        for (slot, event) in ready.items.iter_mut().zip(fired.iter()) {
            *slot = Watched::from_token(event.data.u64());
        }
        ready.count = fired.len().min(MAX_READY);
        Ok(ready)
    }

    /// Consume tick; >1 means loop fell behind.
    pub fn take_tick(&self) -> u64 {
        let mut buffer = [0u8; 8];
        match rustix::io::read(&self.tick, &mut buffer) {
            Ok(8) => u64::from_ne_bytes(buffer),
            _ => 0,
        }
    }
}

impl Reactor {
    /// Report [`Watched::Flush`] once, `after` from now; `None` calls it off.
    pub fn arm_flush(&self, after: Option<std::time::Duration>) {
        self.flush_at.set(after.map(|after| Instant::now() + after));
        let zero = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // An all-zero value disarms a timerfd, so "now" is one nanosecond away.
        let value = after.map_or(zero, |after| Timespec {
            tv_sec: after.as_secs() as i64,
            tv_nsec: i64::from(after.subsec_nanos()).max(i64::from(after.as_secs() == 0)),
        });
        let _ = rustix::time::timerfd_settime(
            &self.flush,
            TimerfdTimerFlags::empty(),
            &Itimerspec {
                it_interval: zero,
                it_value: value,
            },
        );
    }

    /// [`Reactor::arm_flush`], but only ever sooner: one pad's wait never puts off another's.
    pub fn arm_flush_by(&self, after: Option<Duration>) {
        let Some(after) = after else {
            return;
        };
        let by = Instant::now() + after;
        if self.flush_at.get().is_some_and(|at| at <= by) {
            return;
        }
        self.arm_flush(Some(after));
    }

    /// Consume the flush timer's report, so it is not made again.
    pub fn take_flush(&self) {
        self.flush_at.set(None);
        let mut buffer = [0u8; 8];
        let _ = rustix::io::read(&self.flush, &mut buffer);
    }
}

impl AsFd for Reactor {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.epoll.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_token_round_trips_for_every_kind() {
        for index in [0usize, 1, 2, 7, 1024, usize::from(u16::MAX)] {
            assert_eq!(
                Watched::from_token(Watched::Source(index).token()),
                Watched::Source(index)
            );
            assert_eq!(
                Watched::from_token(Watched::Clone(index).token()),
                Watched::Clone(index)
            );
        }
        assert_eq!(Watched::from_token(Watched::Tick.token()), Watched::Tick);
        assert_eq!(
            Watched::from_token(Watched::Listener.token()),
            Watched::Listener
        );
        for fd in [0i32, 3, 4, 1023, i32::MAX] {
            assert_eq!(
                Watched::from_token(Watched::Client(fd).token()),
                Watched::Client(fd)
            );
        }
        for index in [0usize, 5, 4096] {
            assert_eq!(
                Watched::from_token(Watched::Session(index).token()),
                Watched::Session(index)
            );
            assert_eq!(
                Watched::from_token(Watched::Seating(index).token()),
                Watched::Seating(index)
            );
        }
    }

    #[test]
    fn a_session_pad_and_a_republished_source_are_different_tokens() {
        assert_ne!(Watched::Session(0).token(), Watched::Source(0).token());
        assert_ne!(Watched::Seating(0).token(), Watched::Session(0).token());
        assert_ne!(Watched::Client(0).token(), Watched::Listener.token());
    }

    #[test]
    fn a_source_and_its_clone_are_different_tokens() {
        assert_ne!(Watched::Source(3).token(), Watched::Clone(3).token());
    }

    #[test]
    fn the_tick_fires_on_its_own_without_anything_else_registered() {
        let mut reactor = Reactor::new(Duration::from_millis(5)).expect("a reactor");
        let ready = reactor.wait().expect("the tick must wake the loop");
        assert_eq!(ready.iter().collect::<Vec<_>>(), [Watched::Tick]);
        assert!(reactor.take_tick() >= 1);
    }

    #[test]
    fn the_flush_timer_fires_once_when_armed_and_not_at_all_when_called_off() {
        let mut reactor = Reactor::new(Duration::from_secs(3600)).expect("a reactor");
        assert_eq!(Watched::from_token(Watched::Flush.token()), Watched::Flush);
        reactor.arm_flush(Some(Duration::from_millis(3)));
        let started = std::time::Instant::now();
        let ready: Vec<Watched> = reactor.wait().expect("a wait").iter().collect();
        assert_eq!(ready, [Watched::Flush]);
        assert!(started.elapsed() >= Duration::from_millis(3));
        reactor.take_flush();
        assert!(reactor.ready_now().expect("a look").is_empty(), "one shot");
        reactor.arm_flush(Some(Duration::ZERO));
        std::thread::sleep(Duration::from_millis(1));
        assert_eq!(reactor.ready_now().expect("a look").iter().count(), 1);
        reactor.take_flush();
        reactor.arm_flush(Some(Duration::from_millis(2)));
        reactor.arm_flush(None);
        std::thread::sleep(Duration::from_millis(5));
        assert!(
            reactor.ready_now().expect("a look").is_empty(),
            "called off"
        );
    }

    #[test]
    fn a_flush_asked_for_by_one_pad_is_never_put_off_by_another() {
        let mut reactor = Reactor::new(Duration::from_secs(3600)).expect("a reactor");
        reactor.arm_flush_by(Some(Duration::from_millis(3)));
        reactor.arm_flush_by(Some(Duration::from_secs(60)));
        reactor.arm_flush_by(None);
        let started = std::time::Instant::now();
        let ready: Vec<Watched> = reactor.wait().expect("a wait").iter().collect();
        assert_eq!(ready, [Watched::Flush]);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the later ask won"
        );
        reactor.take_flush();

        reactor.arm_flush_by(Some(Duration::from_secs(60)));
        reactor.arm_flush_by(Some(Duration::from_millis(3)));
        let started = std::time::Instant::now();
        let ready: Vec<Watched> = reactor.wait().expect("a wait").iter().collect();
        assert_eq!(ready, [Watched::Flush]);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the sooner ask lost"
        );
        reactor.take_flush();

        // A full pass says exactly when, later or not at all.
        reactor.arm_flush_by(Some(Duration::from_millis(2)));
        reactor.arm_flush(None);
        std::thread::sleep(Duration::from_millis(5));
        assert!(reactor.ready_now().expect("a look").is_empty());
        reactor.arm_flush_by(Some(Duration::from_millis(1)));
        std::thread::sleep(Duration::from_millis(3));
        assert_eq!(reactor.ready_now().expect("a look").iter().count(), 1);
    }

    #[test]
    fn a_look_without_waiting_leaves_what_it_found_for_the_next_wait() {
        let mut reactor = Reactor::new(Duration::from_millis(2)).expect("a reactor");
        assert!(reactor.ready_now().expect("a look").is_empty());
        std::thread::sleep(Duration::from_millis(5));
        let seen: Vec<Watched> = reactor.ready_now().expect("a look").iter().collect();
        assert_eq!(seen, [Watched::Tick]);
        let again: Vec<Watched> = reactor.wait().expect("a wait").iter().collect();
        assert_eq!(
            again,
            [Watched::Tick],
            "an unhandled descriptor must be reported again"
        );
    }

    #[test]
    fn a_late_loop_is_told_how_many_periods_it_missed() {
        let reactor = Reactor::new(Duration::from_millis(2)).expect("a reactor");
        std::thread::sleep(Duration::from_millis(25));
        let expiries = reactor.take_tick();
        assert!(
            expiries > 1,
            "expected several missed periods, got {expiries}"
        );
    }

    #[test]
    fn reading_a_tick_that_has_not_fired_reports_nothing_rather_than_blocking() {
        let reactor = Reactor::new(Duration::from_secs(3600)).expect("a reactor");
        assert_eq!(reactor.take_tick(), 0);
    }
}
