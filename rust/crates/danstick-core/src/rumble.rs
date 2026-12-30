//! Force feedback: what a clone advertises for the pad behind it.

pub const FF_RUMBLE: u16 = 0x50;
pub const FF_GAIN: u16 = 0x60;
pub const FF_AUTOCENTER: u16 = 0x61;

/// xpad's effect count for a 360 pad: ff-memless's `FF_MEMLESS_EFFECTS`.
pub const XBOX_MAX_EFFECTS: u32 = 16;

/// A device's force feedback: the effect kinds it takes, and how many at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feedback {
    pub codes: Vec<u16>,
    pub max_effects: u32,
}

impl Feedback {
    /// What a source reports, or `None` when it cannot hold a single effect.
    pub fn of(codes: Vec<u16>, max_effects: u32) -> Option<Feedback> {
        (!codes.is_empty() && max_effects > 0).then_some(Feedback { codes, max_effects })
    }

    /// A wired 360 pad's: rumble, as xpad declares it.
    pub fn xbox() -> Feedback {
        Feedback {
            codes: vec![FF_RUMBLE],
            max_effects: XBOX_MAX_EFFECTS,
        }
    }

    pub fn rumbles(&self) -> bool {
        self.codes.contains(&FF_RUMBLE)
    }
}

/// The clone's force feedback for a source that has `source`: all of it when the
/// clone mirrors the source, only its rumble when the clone wears the 360 layout.
pub fn for_clone(source: Option<&Feedback>, xbox_layout: bool) -> Option<Feedback> {
    let source = source?;
    if !xbox_layout {
        return Some(source.clone());
    }
    source.rumbles().then(|| Feedback {
        codes: vec![FF_RUMBLE],
        max_effects: source.max_effects,
    })
}

/// A seat published before its pad is known is a 360 pad, rumble included.
pub fn for_reserved() -> Feedback {
    Feedback::xbox()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mirror_clone_takes_the_sources_feedback_whole() {
        let source = Feedback::of(vec![FF_RUMBLE, FF_GAIN], 4);
        assert_eq!(for_clone(source.as_ref(), false), source);
    }

    #[test]
    fn a_360_clone_takes_only_rumble_and_keeps_the_sources_count() {
        let source = Feedback::of(vec![FF_RUMBLE, FF_GAIN, 0x51], 2);
        assert_eq!(
            for_clone(source.as_ref(), true),
            Some(Feedback {
                codes: vec![FF_RUMBLE],
                max_effects: 2
            })
        );
    }

    #[test]
    fn a_source_with_no_feedback_gives_a_clone_none() {
        assert_eq!(for_clone(None, false), None);
        assert_eq!(for_clone(None, true), None);
        assert_eq!(Feedback::of(Vec::new(), 16), None, "no kinds");
        assert_eq!(
            Feedback::of(vec![FF_RUMBLE], 0),
            None,
            "no room for an effect"
        );
        let periodic = Feedback::of(vec![0x51], 4);
        assert_eq!(
            for_clone(periodic.as_ref(), true),
            None,
            "a 360 pad only rumbles"
        );
    }

    #[test]
    fn a_reserved_seat_rumbles_as_xpad_does() {
        assert_eq!(for_reserved().codes, vec![FF_RUMBLE]);
        assert_eq!(for_reserved().max_effects, 16);
    }
}
