//! Bounded, target-independent command history backed by `foundation::undo::History`.
//! The default cap is MAX_HISTORY; a zero cap becomes one. Successful runs
//! discard redo and evict oldest entries. Failed runs record nothing; failed
//! undo/redo leave the command on its stack. Commands must leave their target
//! unchanged on failure.

use core::any::Any;
use std::collections::VecDeque;

pub use foundation::undo::UndoError;

pub const MAX_HISTORY: usize = 10_000;

pub trait Command<T, E> {
    fn apply(&mut self, target: &mut T) -> Result<(), E>;
    fn undo(&mut self, target: &mut T) -> Result<(), E>;
}

#[derive(Default)]
struct Ledger {
    fail: bool,
}

struct SlotCommand;

impl foundation::undo::Command<Ledger> for SlotCommand {
    fn apply(&mut self, ledger: &mut Ledger) -> Result<(), String> {
        if ledger.fail {
            ledger.fail = false;
            return Err("command failed".into());
        }
        Ok(())
    }

    fn undo(&mut self, ledger: &mut Ledger) -> Result<(), String> {
        if ledger.fail {
            ledger.fail = false;
            return Err("command failed".into());
        }
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub struct History<'c, T, E> {
    inner: foundation::undo::History<Ledger>,
    slots: Vec<Option<Box<dyn Command<T, E> + 'c>>>,
    free_slots: Vec<usize>,
    done_ids: VecDeque<usize>,
    undone_ids: Vec<usize>,
}

impl<T, E> Default for History<'_, T, E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'c, T, E> History<'c, T, E> {
    pub fn new() -> Self {
        Self::with_cap(MAX_HISTORY)
    }

    pub fn with_cap(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            inner: foundation::undo::History::new(cap).expect("cap >= 1"),
            slots: Vec::new(),
            free_slots: Vec::new(),
            done_ids: VecDeque::new(),
            undone_ids: Vec::new(),
        }
    }

    fn alloc_slot(&mut self, command: Box<dyn Command<T, E> + 'c>) -> usize {
        if let Some(idx) = self.free_slots.pop() {
            self.slots[idx] = Some(command);
            idx
        } else {
            let idx = self.slots.len();
            self.slots.push(Some(command));
            idx
        }
    }

    fn release_slot(&mut self, idx: usize) {
        self.slots[idx] = None;
        self.free_slots.push(idx);
    }

    pub fn run(
        &mut self,
        target: &mut T,
        mut command: Box<dyn Command<T, E> + 'c>,
    ) -> Result<(), E> {
        command.apply(target)?;
        self.record_applied(command);
        Ok(())
    }

    /// Transfer an already applied command from a successful transaction.
    pub(crate) fn record_applied(&mut self, command: Box<dyn Command<T, E> + 'c>) {
        while let Some(slot) = self.undone_ids.pop() {
            self.release_slot(slot);
        }
        if self.done_ids.len() == self.inner.capacity()
            && let Some(evicted) = self.done_ids.pop_front() {
                self.release_slot(evicted);
            }
        let slot = self.alloc_slot(command);
        self.done_ids.push_back(slot);
        let mut ledger = Ledger::default();
        self.inner
            .execute(&mut ledger, Box::new(SlotCommand))
            .expect("ledger execution succeeds");
    }

    pub(crate) fn into_applied(mut self) -> Vec<Box<dyn Command<T, E> + 'c>> {
        self.done_ids.into_iter()
            .map(|slot| self.slots[slot].take().expect("live undo slot"))
            .collect()
    }

    pub fn undo(&mut self, target: &mut T) -> Result<bool, E> {
        let Some(&slot) = self.done_ids.back() else {
            return Ok(false);
        };
        let result = self.slots[slot]
            .as_mut()
            .expect("live undo slot")
            .undo(target);
        if let Err(err) = result {
            let mut ledger = Ledger { fail: true };
            let _ = self.inner.try_undo(&mut ledger);
            return Err(err);
        }
        let mut ledger = Ledger::default();
        let undone = self
            .inner
            .try_undo(&mut ledger)
            .expect("ledger undo succeeds");
        if undone
            && let Some(slot) = self.done_ids.pop_back() {
                self.undone_ids.push(slot);
            }
        Ok(undone)
    }

    pub fn redo(&mut self, target: &mut T) -> Result<bool, E> {
        let Some(&slot) = self.undone_ids.last() else {
            return Ok(false);
        };
        let result = self.slots[slot]
            .as_mut()
            .expect("live redo slot")
            .apply(target);
        if let Err(err) = result {
            let mut ledger = Ledger { fail: true };
            let _ = self.inner.try_redo(&mut ledger);
            return Err(err);
        }
        let mut ledger = Ledger::default();
        let redone = self
            .inner
            .try_redo(&mut ledger)
            .expect("ledger redo succeeds");
        if redone
            && let Some(slot) = self.undone_ids.pop() {
                self.done_ids.push_back(slot);
            }
        Ok(redone)
    }

    pub fn undo_len(&self) -> usize {
        self.inner.undo_len()
    }

    pub fn redo_len(&self) -> usize {
        self.inner.redo_len()
    }

    pub fn can_undo(&self) -> bool {
        self.inner.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.inner.can_redo()
    }

    pub fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    pub fn dropped(&self) -> u64 {
        self.inner.dropped()
    }

    pub fn clear(&mut self) {
        while let Some(slot) = self.done_ids.pop_back() {
            self.release_slot(slot);
        }
        while let Some(slot) = self.undone_ids.pop() {
            self.release_slot(slot);
        }
        self.inner.clear();
    }
}
