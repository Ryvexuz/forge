use foundation::rng::Rng;
use foundation::undo::{Command, History, UndoError};

#[derive(Clone, PartialEq, Eq, Debug)]
struct Doc {
    slots: [i64; 8],
    text: Vec<u8>,
}

impl Doc {
    fn snapshot(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.text.len());
        for s in self.slots {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out.extend_from_slice(&(self.text.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.text);
        out
    }
}

struct AddSlot {
    idx: usize,
    delta: i64,
    mergeable: bool,
}

impl Command<Doc> for AddSlot {
    fn apply(&mut self, doc: &mut Doc) -> Result<(), String> {
        doc.slots[self.idx] += self.delta;
        Ok(())
    }

    fn undo(&mut self, doc: &mut Doc) -> Result<(), String> {
        doc.slots[self.idx] -= self.delta;
        Ok(())
    }

    fn try_merge(&mut self, next: &dyn Command<Doc>) -> bool {
        if !self.mergeable {
            return false;
        }
        if let Some(other) = next.as_any().downcast_ref::<AddSlot>() {
            if other.mergeable && other.idx == self.idx {
                self.delta += other.delta;
                return true;
            }
        }
        false
    }

    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}

struct PushByte {
    byte: u8,
}

impl Command<Doc> for PushByte {
    fn apply(&mut self, doc: &mut Doc) -> Result<(), String> {
        doc.text.push(self.byte);
        Ok(())
    }

    fn undo(&mut self, doc: &mut Doc) -> Result<(), String> {
        doc.text.pop().ok_or_else(|| "empty text".to_string())?;
        Ok(())
    }

    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}

struct FailingCmd;
impl Command<Doc> for FailingCmd {
    fn apply(&mut self, _doc: &mut Doc) -> Result<(), String> {
        Err("intentional failure".into())
    }
    fn undo(&mut self, _doc: &mut Doc) -> Result<(), String> {
        Ok(())
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}

#[test]
fn ten_thousand_random_edits_full_undo_and_redo() {
    let mut rng = Rng::from_seed(0x0000_6001_0000);
    let mut doc = Doc {
        slots: [1, -2, 3, -4, 5, -6, 7, -8],
        text: b"start".to_vec(),
    };
    let start_bytes = doc.snapshot();
    let mut hist = History::new(20_000).unwrap();
    let mut boundary_snapshots: Vec<Vec<u8>> = vec![start_bytes.clone()];

    let mut edits = 0usize;
    while edits < 10_000 {
        let kind = rng.gen_range_usize(10);
        if kind == 0 && edits + 3 <= 10_000 {
            hist.begin_group("batch").unwrap();
            for _ in 0..3 {
                let idx = rng.gen_range_usize(8);
                let delta = (rng.next_u64() % 11) as i64 - 5;
                hist.execute(&mut doc, Box::new(AddSlot { idx, delta, mergeable: false }))
                    .unwrap();
                edits += 1;
            }
            hist.commit_group().unwrap();
            boundary_snapshots.push(doc.snapshot());
        } else {
            let idx = rng.gen_range_usize(8);
            let delta = (rng.next_u64() % 21) as i64 - 10;
            let mergeable = kind <= 3;
            let before_len = hist.undo_len();
            if rng.gen_range_usize(4) == 0 {
                let b = b'a' + (rng.gen_range_usize(26) as u8);
                hist.execute(&mut doc, Box::new(PushByte { byte: b })).unwrap();
            } else {
                hist.execute(&mut doc, Box::new(AddSlot { idx, delta, mergeable }))
                    .unwrap();
            }
            edits += 1;
            if hist.undo_len() == before_len {
                // Merged into previous entry: update the latest boundary snapshot.
                *boundary_snapshots.last_mut().unwrap() = doc.snapshot();
            } else {
                boundary_snapshots.push(doc.snapshot());
            }
        }
    }

    let end_bytes = doc.snapshot();
    let total_entries = hist.undo_len();
    assert_eq!(boundary_snapshots.len(), total_entries + 1);

    for step in (0..total_entries).rev() {
        hist.undo(&mut doc).unwrap();
        assert_eq!(doc.snapshot(), boundary_snapshots[step]);
    }
    assert_eq!(doc.snapshot(), start_bytes);
    assert_eq!(hist.undo(&mut doc), Err(UndoError::NothingToUndo));

    for snap in boundary_snapshots.iter().skip(1).take(total_entries) {
        hist.redo(&mut doc).unwrap();
        assert_eq!(&doc.snapshot(), snap);
    }
    assert_eq!(doc.snapshot(), end_bytes);
    assert_eq!(hist.redo(&mut doc), Err(UndoError::NothingToRedo));
}

#[test]
fn mixed_undo_redo_walk_matches_model() {
    for seed in 1_u64..=5 {
        let mut rng = Rng::from_seed(seed * 97);
        let mut doc = Doc {
            slots: [0; 8],
            text: Vec::new(),
        };
        let cap = 64;
        let mut hist = History::new(cap).unwrap();
        let mut model_undo: Vec<Doc> = vec![doc.clone()];
        let mut model_redo: Vec<Doc> = Vec::new();

        for _ in 0..4_000 {
            let op = rng.gen_range_usize(10);
            if op < 5 {
                let idx = rng.gen_range_usize(8);
                let delta = (rng.next_u64() % 7) as i64 - 3;
                hist.execute(&mut doc, Box::new(AddSlot { idx, delta, mergeable: false }))
                    .unwrap();
                model_redo.clear();
                model_undo.push(doc.clone());
                if model_undo.len() > cap + 1 {
                    model_undo.remove(0);
                }
            } else if op < 8 {
                if model_undo.len() > 1 {
                    hist.undo(&mut doc).unwrap();
                    let cur = model_undo.pop().unwrap();
                    model_redo.push(cur);
                    assert_eq!(&doc, model_undo.last().unwrap());
                } else {
                    assert_eq!(hist.undo(&mut doc), Err(UndoError::NothingToUndo));
                }
            } else if let Some(next_doc) = model_redo.pop() {
                hist.redo(&mut doc).unwrap();
                model_undo.push(next_doc);
                assert_eq!(&doc, model_undo.last().unwrap());
            } else {
                assert_eq!(hist.redo(&mut doc), Err(UndoError::NothingToRedo));
            }
        }
    }
}

#[test]
fn group_abort_merge_barrier_and_cap_checks() {
    assert!(matches!(History::<Doc>::new(0), Err(UndoError::InvalidCapacity)));

    let mut doc = Doc {
        slots: [0; 8],
        text: Vec::new(),
    };
    let mut hist = History::new(3).unwrap();

    // Merge barrier after undo.
    hist.execute(&mut doc, Box::new(AddSlot { idx: 0, delta: 2, mergeable: true }))
        .unwrap();
    hist.execute(&mut doc, Box::new(AddSlot { idx: 0, delta: 3, mergeable: true }))
        .unwrap();
    assert_eq!(hist.undo_len(), 1);
    assert_eq!(doc.slots[0], 5);

    hist.undo(&mut doc).unwrap();
    assert_eq!(doc.slots[0], 0);
    hist.redo(&mut doc).unwrap();
    assert_eq!(doc.slots[0], 5);
    // After redo, merge barrier prevents merging with next edit.
    hist.execute(&mut doc, Box::new(AddSlot { idx: 0, delta: 1, mergeable: true }))
        .unwrap();
    assert_eq!(hist.undo_len(), 2);

    // Group abort rolls back all edits in the group.
    hist.begin_group("tx").unwrap();
    hist.execute(&mut doc, Box::new(AddSlot { idx: 1, delta: 99, mergeable: false }))
        .unwrap();
    assert!(matches!(
        hist.execute(&mut doc, Box::new(FailingCmd)),
        Err(UndoError::CommandFailed(_))
    ));
    hist.abort_group(&mut doc).unwrap();
    assert_eq!(doc.slots[1], 0);
}

#[test]
fn undo_try_helpers_dropped_count_clear_and_non_static_doc() {
    let mut doc = Doc {
        slots: [0; 8],
        text: Vec::new(),
    };
    let mut hist = History::new(2).unwrap();
    assert!(!hist.can_undo());
    assert!(!hist.can_redo());
    assert_eq!(hist.try_undo(&mut doc), Ok(false));
    assert_eq!(hist.try_redo(&mut doc), Ok(false));

    for delta in [1, 2, 3] {
        hist.execute(&mut doc, Box::new(AddSlot { idx: 0, delta, mergeable: false }))
            .unwrap();
    }
    assert_eq!(hist.undo_len(), 2);
    assert_eq!(hist.dropped(), 1);
    assert!(hist.can_undo());
    assert_eq!(hist.try_undo(&mut doc), Ok(true));
    assert!(hist.can_redo());
    assert_eq!(hist.try_redo(&mut doc), Ok(true));
    hist.break_merge();
    hist.clear();
    assert!(!hist.can_undo());
    assert!(!hist.can_redo());

    // Verify History works over a non-'static borrowed document type.
    struct BorrowedDoc<'a>(&'a mut i64);
    struct IncBorrowed;
    impl<'a> Command<BorrowedDoc<'a>> for IncBorrowed {
        fn apply(&mut self, doc: &mut BorrowedDoc<'a>) -> Result<(), String> {
            *doc.0 += 1;
            Ok(())
        }
        fn undo(&mut self, doc: &mut BorrowedDoc<'a>) -> Result<(), String> {
            *doc.0 -= 1;
            Ok(())
        }
        fn as_any(&self) -> &dyn core::any::Any {
            self
        }
    }
    let mut val = 10_i64;
    let mut bdoc = BorrowedDoc(&mut val);
    let mut bhist = History::new(4).unwrap();
    bhist.execute(&mut bdoc, Box::new(IncBorrowed)).unwrap();
    assert_eq!(*bdoc.0, 11);
    assert_eq!(bhist.try_undo(&mut bdoc), Ok(true));
    assert_eq!(*bdoc.0, 10);
}
