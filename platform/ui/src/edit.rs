//! How controls report changes, and how that becomes undo steps.
//!
//! A drag on a number field changes the value on every frame, but undoing it
//! must take one step. So a control says when a change **begins**, while it is
//! **live**, and when it is **committed** or **cancelled**:
//!
//! ```text
//! press and move   began + live
//! move             live
//! release          committed
//! ```
//!
//! A click on a check box is all three in one frame. [`UndoRecorder`] turns
//! this into steps.

use std::ops::{BitOr, BitOrAssign};

/// What happened to a value in this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[must_use = "an ignored edit cannot be undone"]
pub struct Edit {
    /// A change started. The value may already differ in the same frame.
    pub began: bool,
    /// The value changed. Show it, but do not record it yet.
    pub live: bool,
    /// The change is finished. This is the moment to record an undo step.
    pub committed: bool,
    /// The change was given up and the first value is back.
    pub cancelled: bool,
}

impl Edit {
    pub const NONE: Self = Self {
        began: false,
        live: false,
        committed: false,
        cancelled: false,
    };

    /// A change that is over as soon as it is made, such as a click.
    pub const INSTANT: Self = Self {
        began: true,
        live: true,
        committed: true,
        cancelled: false,
    };

    pub fn instant_if(changed: bool) -> Self {
        if changed { Self::INSTANT } else { Self::NONE }
    }

    /// Whether anything at all happened.
    pub fn any(self) -> bool {
        self != Self::NONE
    }

    /// Whether the value may differ from the last frame.
    pub fn value_changed(self) -> bool {
        self.live || self.cancelled
    }
}

impl BitOr for Edit {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self {
            began: self.began || other.began,
            live: self.live || other.live,
            committed: self.committed || other.committed,
            cancelled: self.cancelled || other.cancelled,
        }
    }
}

impl BitOrAssign for Edit {
    fn bitor_assign(&mut self, other: Self) {
        *self = *self | other;
    }
}

/// One undoable change.
#[derive(Clone, Debug, PartialEq)]
pub struct Step<T> {
    pub before: T,
    pub after: T,
}

/// Remembers the value from the moment a change began and gives back one step
/// when it is committed.
#[derive(Clone, Debug)]
pub struct UndoRecorder<T> {
    start: Option<T>,
}

impl<T> Default for UndoRecorder<T> {
    fn default() -> Self {
        Self { start: None }
    }
}

impl<T: Clone + PartialEq> UndoRecorder<T> {
    /// Call on every frame with the value before and after the control ran.
    ///
    /// Returns a step when a change was committed and the value really differs
    /// from where it began.
    pub fn record(&mut self, edit: Edit, before: &T, after: &T) -> Option<Step<T>> {
        if edit.began && self.start.is_none() {
            self.start = Some(before.clone());
        }
        if edit.committed {
            let before = self.start.take()?;
            return (before != *after).then(|| Step {
                before,
                after: after.clone(),
            });
        }
        if edit.cancelled {
            self.start = None;
        }
        None
    }

    /// Whether a change is under way.
    pub fn is_editing(&self) -> bool {
        self.start.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEGIN: Edit = Edit {
        began: true,
        live: true,
        ..Edit::NONE
    };
    const LIVE: Edit = Edit {
        live: true,
        ..Edit::NONE
    };
    const COMMIT: Edit = Edit {
        committed: true,
        ..Edit::NONE
    };
    const CANCEL: Edit = Edit {
        cancelled: true,
        ..Edit::NONE
    };

    #[test]
    fn a_long_drag_is_one_step() {
        let mut recorder = UndoRecorder::default();
        assert_eq!(recorder.record(BEGIN, &1, &2), None);
        for value in 2..50 {
            assert_eq!(recorder.record(LIVE, &value, &(value + 1)), None);
        }
        assert_eq!(
            recorder.record(COMMIT, &50, &50),
            Some(Step {
                before: 1,
                after: 50
            })
        );
        assert!(!recorder.is_editing());
    }

    #[test]
    fn a_change_that_returns_to_its_start_is_no_step() {
        let mut recorder = UndoRecorder::default();
        let _ = recorder.record(BEGIN, &1, &2);
        let _ = recorder.record(LIVE, &2, &1);
        assert_eq!(recorder.record(COMMIT, &1, &1), None);
    }

    #[test]
    fn a_cancelled_change_is_no_step() {
        let mut recorder = UndoRecorder::default();
        let _ = recorder.record(BEGIN, &1, &2);
        assert_eq!(recorder.record(CANCEL, &2, &1), None);
        assert_eq!(recorder.record(COMMIT, &1, &1), None);
        assert_eq!(
            recorder.record(Edit::INSTANT, &1, &5),
            Some(Step {
                before: 1,
                after: 5
            })
        );
    }
}
