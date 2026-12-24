//! Bounded per-document undo/redo histories for CAD, EDA, Sim, and Audio patterns (`W16-E`).
//!
//! CAD presets and open parts have independent histories, as do PCB documents and
//! the scratch grid. Undo follows the last successfully edited target within the studio.
//! - **CAD** (`StudioId::Cad`) integrates the CAD kernel's own parametric `CommandHistory` via
//!   [`crate::cad_workspace::CadWorkspace`] / [`crate::cad_authoring`] while enforcing a bounded
//!   undo depth and exact save-point / dirty tracking across monotonically increasing kernel
//!   revisions.
//! - **EDA** (`StudioId::Eda`), **Sim** (`StudioId::SimAnalysis`), and **Audio patterns**
//!   (`StudioId::Audio`) use [`foundation::undo::History`] wrapped in [`TrackedHistory`] for
//!   bounded history capacity, save-point tracking, and undo groups.
//!
//! Routing helpers ([`DesktopStudioApp::dispatch_document_undo`],
//! [`DesktopStudioApp::dispatch_document_redo`]) dispatch strictly to the active studio's
//! document and claim all four studios so Ctrl+Z / Ctrl+Y never falls through to terrain.

use std::any::Any;
use std::fmt;

use foundation::sha256::Sha256Hasher;
use foundation::undo::{Command, History, UndoError};
use parametric_cad::codec::encode_document;
use parametric_cad::history::{Command as CadKernelCommand, CommandHistory};
use parametric_cad::settings::ParametricConfig;

use crate::cad_workspace::{ActiveCadPart, OcctBrepPreset};
use crate::daw_workspace::{
    DEFAULT_DAW_UNDO_CAPACITY, DEFAULT_DAW_UNDO_MEMORY_BUDGET_BYTES, DawUndoMemoryStats,
    DawWorkspace,
};
use crate::eda_authoring::{self, BoardEdit};
use crate::eda_board_doc::EdaBoardDocument;
use crate::studio_shell::{
    AudioMasterFx, AudioPatternState, CadStudioState, EdaStudioState, SimStudioState, StudioId,
};
use crate::{DesktopStudioApp, capability_pipeline, eda_project};

/// Default maximum undo steps retained per document history.
///
/// Matches `parametric-cad`'s default `max_history_entries` (`128`) and prevents
/// unbounded memory growth during long authoring sessions.
pub const DEFAULT_DOCUMENT_UNDO_CAPACITY: usize = 128;

const MIN_SIM_LOAD_KN: f32 = 0.1;
const MAX_SIM_LOAD_KN: f32 = 500.0;
const MIN_SIM_STIFFNESS_GPA: f32 = 1.0;
const MAX_SIM_STIFFNESS_GPA: f32 = 1000.0;
const MIN_SIM_LENGTH_M: f32 = 0.05;
const MAX_SIM_LENGTH_M: f32 = 20.0;
const SIM_PRESET_COUNT: usize = 3;

const AUDIO_TRACK_COUNT: usize = 4;
const AUDIO_STEP_COUNT: usize = 16;
const MIN_AUDIO_BPM: f32 = 20.0;
const MAX_AUDIO_BPM: f32 = 300.0;
const MAX_AUDIO_GAIN: f32 = 1.5;

const CAD_SOLID_COUNT: usize = 3;
const MIN_CAD_DIM_M: f32 = 0.02;
const MAX_CAD_DIM_M: f32 = 10.0;

/// Studio document domains managed by `document_undo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DocumentKind {
    Cad,
    Eda,
    Sim,
    AudioPattern,
    Daw,
}

impl DocumentKind {
    /// The four always-present per-studio document histories (CAD, EDA, Sim, Audio pattern).
    pub const ALL: [Self; 4] = [Self::Cad, Self::Eda, Self::Sim, Self::AudioPattern];
    /// All studio document domains managed by `document_undo`, including the Audio DAW v2 workspace.
    pub const ALL_WITH_DAW: [Self; 5] = [
        Self::Cad,
        Self::Eda,
        Self::Sim,
        Self::AudioPattern,
        Self::Daw,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Cad => "CAD",
            Self::Eda => "EDA",
            Self::Sim => "Sim",
            Self::AudioPattern => "Audio pattern",
            Self::Daw => "DAW",
        }
    }

    pub const fn studio_id(self) -> StudioId {
        match self {
            Self::Cad => StudioId::Cad,
            Self::Eda => StudioId::Eda,
            Self::Sim => StudioId::SimAnalysis,
            Self::AudioPattern | Self::Daw => StudioId::Audio,
        }
    }

    pub const fn from_studio(studio: StudioId) -> Option<Self> {
        match studio {
            StudioId::Cad => Some(Self::Cad),
            StudioId::Eda => Some(Self::Eda),
            StudioId::SimAnalysis => Some(Self::Sim),
            StudioId::Audio => Some(Self::AudioPattern),
            StudioId::Dcc
            | StudioId::ImageTexture
            | StudioId::Media
            | StudioId::DevSelfHost
            | StudioId::Geo => None,
        }
    }
}

/// Outcome of routing an undo/redo shortcut for the currently active studio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoDispatchOutcome {
    /// An undo or redo step was applied to the active studio's document.
    Applied { document: DocumentKind },
    /// The active studio is owned by `document_undo`, so terrain MUST NOT be
    /// touched, and there was no undo/redo step to apply.
    NothingToApply { document: DocumentKind },
    /// The active studio is outside the four `document_undo` domains (for
    /// example DCC/Terrain, Image, Media, Dev, or Geo).
    NotOwned,
}

impl UndoDispatchOutcome {
    /// Returns `true` when `document_undo` claimed the active studio so the
    /// caller must not fall through to terrain undo.
    pub const fn is_handled(self) -> bool {
        !matches!(self, Self::NotOwned)
    }

    /// Returns `true` when an undo or redo step mutated the active document.
    pub const fn did_change(self) -> bool {
        matches!(self, Self::Applied { .. })
    }

    /// Returns the owned [`DocumentKind`] when `self.is_handled()` is `true`.
    pub const fn document(self) -> Option<DocumentKind> {
        match self {
            Self::Applied { document } | Self::NothingToApply { document } => Some(document),
            Self::NotOwned => None,
        }
    }
}

/// Snapshot of a document's undo/redo queue and save-point dirty state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentUndoStatus {
    pub document: DocumentKind,
    pub can_undo: bool,
    pub can_redo: bool,
    pub undo_len: usize,
    pub redo_len: usize,
    pub capacity: usize,
    pub dropped: u64,
    pub dirty: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SavePoint {
    /// No reachable save point (unknown, branched away, evicted, or mid-group save diverged).
    None,
    /// Saved outside any non-empty open group at `logical_pos == pos`.
    AtPos(u64),
    /// Saved while an undo group was open with `group_edits > 0` commands applied on top of
    /// `base_pos`.
    InOpenGroup { base_pos: u64, group_edits: usize },
}

/// Bounded [`foundation::undo::History`] with exact save-point and dirty tracking.
///
/// The logical position in the linear history is `history.dropped() + history.undo_len() as u64`.
/// - Marking saved breaks command merging and records the current save point (including mid-group
///   saves while an undo group is open).
/// - Executing an edit inside an open undo group marks the document dirty immediately (before
///   commit); aborting the group restores cleanliness if the save point was before the group.
/// - Undoing or redoing moves `logical_pos` away from or back to the save point.
/// - Executing a new edit while undone past the save point (`before_pos < saved_pos`) truncates
///   the redo branch containing the save point, invalidating it so the document stays dirty even
///   if later edits reach the same numeric depth.
/// - Evicting entries past `saved_pos` (`saved_pos < history.dropped()`) also invalidates
///   the save point so dirty state never falsely clears when the saved state is unreachable.
/// - Changing capacity while an undo group is open is refused with [`UndoError::GroupActive`] so
///   open group steps are never discarded silently.
pub struct TrackedHistory<D> {
    history: History<D>,
    save_point: SavePoint,
    open_group_edits: Option<usize>,
}

impl<D> fmt::Debug for TrackedHistory<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrackedHistory")
            .field("capacity", &self.history.capacity())
            .field("undo_len", &self.history.undo_len())
            .field("redo_len", &self.history.redo_len())
            .field("dropped", &self.history.dropped())
            .field("group_active", &self.is_group_active())
            .field("open_group_edits", &self.open_group_edits)
            .field("save_point", &self.save_point)
            .field("dirty", &self.is_dirty())
            .finish()
    }
}

impl<D> Default for TrackedHistory<D> {
    fn default() -> Self {
        Self::default_bounded()
    }
}

impl<D> TrackedHistory<D> {
    pub fn new(capacity: usize) -> Result<Self, UndoError> {
        let history = History::new(capacity)?;
        Ok(Self {
            history,
            save_point: SavePoint::AtPos(0),
            open_group_edits: None,
        })
    }

    pub fn default_bounded() -> Self {
        Self::new(DEFAULT_DOCUMENT_UNDO_CAPACITY)
            .expect("DEFAULT_DOCUMENT_UNDO_CAPACITY must be >= 1")
    }

    pub fn history(&self) -> &History<D> {
        &self.history
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.history.capacity()
    }

    #[inline]
    pub fn undo_len(&self) -> usize {
        self.history.undo_len()
    }

    #[inline]
    pub fn redo_len(&self) -> usize {
        self.history.redo_len()
    }

    #[inline]
    pub fn dropped(&self) -> u64 {
        self.history.dropped()
    }

    #[inline]
    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    #[inline]
    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    #[inline]
    pub fn is_group_active(&self) -> bool {
        self.open_group_edits.is_some()
    }

    #[inline]
    pub fn open_group_len(&self) -> usize {
        self.open_group_edits.unwrap_or(0)
    }

    #[inline]
    pub fn logical_pos(&self) -> u64 {
        self.history.dropped() + self.history.undo_len() as u64
    }

    #[inline]
    pub fn saved_pos(&self) -> Option<u64> {
        match self.save_point {
            SavePoint::AtPos(pos) => Some(pos),
            SavePoint::None | SavePoint::InOpenGroup { .. } => None,
        }
    }

    #[inline]
    pub fn is_dirty(&self) -> bool {
        match (self.save_point, self.open_group_edits) {
            (SavePoint::AtPos(saved), None | Some(0)) => saved != self.logical_pos(),
            (SavePoint::AtPos(_), Some(_)) => true,
            (
                SavePoint::InOpenGroup {
                    base_pos,
                    group_edits,
                },
                Some(open_edits),
            ) => base_pos != self.logical_pos() || group_edits != open_edits,
            (SavePoint::InOpenGroup { .. }, None) | (SavePoint::None, _) => true,
        }
    }

    pub fn mark_saved(&mut self) {
        self.history.break_merge();
        self.save_point = match self.open_group_edits {
            Some(group_edits) if group_edits > 0 => SavePoint::InOpenGroup {
                base_pos: self.logical_pos(),
                group_edits,
            },
            None | Some(_) => SavePoint::AtPos(self.logical_pos()),
        };
    }

    pub fn mark_dirty(&mut self) {
        self.save_point = SavePoint::None;
    }

    pub fn break_merge(&mut self) {
        self.history.break_merge();
    }

    pub fn clear(&mut self, clean: bool) {
        let capacity = self.history.capacity();
        self.history = History::new(capacity).expect("existing history capacity must be >= 1");
        self.open_group_edits = None;
        self.save_point = if clean {
            SavePoint::AtPos(0)
        } else {
            SavePoint::None
        };
    }

    /// Replaces the bounded history with a new capacity, clearing existing entries
    /// while preserving whether the current document state is clean or dirty.
    ///
    /// Refuses with [`UndoError::GroupActive`] while an undo group is open so open
    /// group steps are never discarded silently.
    pub fn set_capacity(&mut self, capacity: usize) -> Result<(), UndoError> {
        if capacity == 0 {
            return Err(UndoError::InvalidCapacity);
        }
        if self.is_group_active() {
            return Err(UndoError::GroupActive);
        }
        let was_dirty = self.is_dirty();
        self.history = History::new(capacity)?;
        self.save_point = if was_dirty {
            SavePoint::None
        } else {
            SavePoint::AtPos(0)
        };
        Ok(())
    }

    pub fn execute(&mut self, doc: &mut D, cmd: Box<dyn Command<D>>) -> Result<(), UndoError> {
        self.push_command(doc, cmd)?;
        if let Some(count) = self.open_group_edits.as_mut() {
            *count += 1;
        }
        Ok(())
    }

    fn push_command(&mut self, doc: &mut D, cmd: Box<dyn Command<D>>) -> Result<(), UndoError> {
        let before_pos = self.logical_pos();
        self.history.execute(doc, cmd)?;
        if matches!(self.save_point, SavePoint::AtPos(saved) if before_pos < saved) {
            // The redo branch containing the save point was discarded.
            self.save_point = SavePoint::None;
        }
        self.prune_evicted_save_point();
        Ok(())
    }

    pub fn try_undo(&mut self, doc: &mut D) -> Result<bool, UndoError> {
        self.history.try_undo(doc)
    }

    pub fn try_redo(&mut self, doc: &mut D) -> Result<bool, UndoError> {
        let changed = self.history.try_redo(doc)?;
        self.prune_evicted_save_point();
        Ok(changed)
    }

    pub fn begin_group(&mut self, label: impl Into<String>) -> Result<(), UndoError> {
        self.history.begin_group(label)?;
        self.open_group_edits = Some(0);
        Ok(())
    }

    pub fn abort_group(&mut self, doc: &mut D) -> Result<(), UndoError> {
        if self.open_group_edits.is_none() {
            return Err(UndoError::NoActiveGroup);
        }
        self.open_group_edits = None;
        let result = self.history.abort_group(doc);
        if result.is_err() || matches!(self.save_point, SavePoint::InOpenGroup { .. }) {
            self.save_point = SavePoint::None;
        }
        result
    }

    fn prune_evicted_save_point(&mut self) {
        if matches!(self.save_point, SavePoint::AtPos(saved) if saved < self.history.dropped()) {
            self.save_point = SavePoint::None;
        }
    }
}

impl<D: 'static> TrackedHistory<D> {
    pub fn commit_group(&mut self) -> Result<(), UndoError> {
        let Some(committed_edits) = self.open_group_edits else {
            return Err(UndoError::NoActiveGroup);
        };
        self.history.commit_group()?;
        self.open_group_edits = None;
        if let SavePoint::InOpenGroup {
            base_pos,
            group_edits,
        } = self.save_point
        {
            if committed_edits > 0
                && group_edits == committed_edits
                && base_pos + 1 == self.logical_pos()
            {
                self.save_point = SavePoint::AtPos(self.logical_pos());
            } else {
                self.save_point = SavePoint::None;
            }
        }
        self.prune_evicted_save_point();
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// EDA Document + Reversible Commands
// ---------------------------------------------------------------------------

/// Owned EDA document target combining the 16x10 interactive copper grid and
/// the optional `.bspcb2` board document (`W16-F`).
#[derive(Debug, Clone, Default)]
pub struct EdaDocumentState {
    pub interactive: EdaStudioState,
    pub board_doc: Option<EdaBoardDocument>,
}

/// One undoable edit against the EDA Studio document.
#[derive(Debug, Clone, PartialEq)]
pub enum EdaEdit {
    /// Creates a new validated `.bspcb2` board document.
    NewBoard {
        name: String,
        width_mm: f64,
        height_mm: f64,
    },
    /// Applies one atomic [`BoardEdit`] to the active `.bspcb2` board document.
    Board(BoardEdit),
    /// Applies a batch of [`BoardEdit`]s as a single atomic, undoable step.
    BoardBatch(Vec<BoardEdit>),
    /// Replaces or closes the active `.bspcb2` board document.
    ReplaceBoard(Option<Box<EdaBoardDocument>>),
    /// Switches the active copper layer on the 16x10 EDA grid.
    ToggleLayer,
    /// Toggles one editable trace cell on the active 16x10 EDA grid layer.
    ToggleTrace { gx: usize, gy: usize },
    /// Clears all top and bottom copper traces on the 16x10 EDA grid.
    ClearTraces,
}

impl EdaEdit {
    pub fn replace_board(board: Option<EdaBoardDocument>) -> Self {
        Self::ReplaceBoard(board.map(Box::new))
    }

    fn label(&self) -> &'static str {
        match self {
            Self::NewBoard { .. } => "new board",
            Self::Board(_) => "board edit",
            Self::BoardBatch(_) => "board batch edit",
            Self::ReplaceBoard(Some(_)) => "load board",
            Self::ReplaceBoard(None) => "close board",
            Self::ToggleLayer => "toggle layer",
            Self::ToggleTrace { .. } => "toggle trace",
            Self::ClearTraces => "clear traces",
        }
    }
}

/// Reversible [`foundation::undo::Command`] for [`EdaDocumentState`].
#[derive(Debug, Clone)]
pub struct EdaEditCommand {
    edit: EdaEdit,
    before: Option<EdaDocumentState>,
    after: Option<EdaDocumentState>,
}

impl EdaEditCommand {
    pub fn new(edit: EdaEdit) -> Self {
        Self {
            edit,
            before: None,
            after: None,
        }
    }

    pub fn edit(&self) -> &EdaEdit {
        &self.edit
    }
}

impl Command<EdaDocumentState> for EdaEditCommand {
    fn apply(&mut self, doc: &mut EdaDocumentState) -> Result<(), String> {
        if let Some(after) = &self.after {
            if self.before.is_none() {
                self.before = Some(doc.clone());
            }
            *doc = after.clone();
            return Ok(());
        }
        let next = stage_eda_edit(doc, &self.edit)?;
        self.before = Some(doc.clone());
        self.after = Some(next.clone());
        *doc = next;
        Ok(())
    }

    fn undo(&mut self, doc: &mut EdaDocumentState) -> Result<(), String> {
        let Some(before) = &self.before else {
            return Err("EDA undo command was never applied".into());
        };
        *doc = before.clone();
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn stage_eda_edit(doc: &EdaDocumentState, edit: &EdaEdit) -> Result<EdaDocumentState, String> {
    let mut next = doc.clone();
    match edit {
        EdaEdit::NewBoard {
            name,
            width_mm,
            height_mm,
        } => {
            let board = eda_authoring::new_board(name.clone(), *width_mm, *height_mm)?;
            next.board_doc = Some(board);
        }
        EdaEdit::Board(board_edit) => {
            let board = next
                .board_doc
                .as_mut()
                .ok_or("No active .bspcb2 board document")?;
            let _ = eda_authoring::apply_edit(board, board_edit.clone())?;
        }
        EdaEdit::BoardBatch(edits) => {
            let board = next
                .board_doc
                .as_mut()
                .ok_or("No active .bspcb2 board document")?;
            let _ = eda_authoring::apply_edits(board, edits)?;
        }
        EdaEdit::ReplaceBoard(replacement) => {
            if let Some(board) = replacement {
                let encoded = board.encode_bspcb2()?;
                let _ = EdaBoardDocument::decode_bspcb2(&encoded)?;
            }
            next.board_doc = replacement.as_deref().cloned();
        }
        EdaEdit::ToggleLayer => {
            eda_project::validate(&next.interactive)?;
            next.interactive.toggle_layer();
        }
        EdaEdit::ToggleTrace { gx, gy } => {
            eda_project::validate(&next.interactive)?;
            if !next.interactive.toggle_trace(*gx, *gy) {
                return Err(format!(
                    "Expected an editable board cell at ({gx}, {gy}) (not a pad or out of bounds)"
                ));
            }
            let _ = capability_pipeline::execute_real_eda_drc(&mut next.interactive)?;
            next.interactive.last_gerber_bytes = 0;
        }
        EdaEdit::ClearTraces => {
            eda_project::validate(&next.interactive)?;
            if next.interactive.top_copper.iter().any(|&c| c)
                || next.interactive.bottom_copper.iter().any(|&c| c)
            {
                next.interactive.clear_traces();
                let _ = capability_pipeline::execute_real_eda_drc(&mut next.interactive)?;
                next.interactive.last_gerber_bytes = 0;
            }
        }
    }
    Ok(next)
}

fn eda_state_eq(a: &EdaStudioState, b: &EdaStudioState) -> bool {
    a.width == b.width
        && a.height == b.height
        && a.active_layer == b.active_layer
        && a.top_copper == b.top_copper
        && a.bottom_copper == b.bottom_copper
        && a.drc_violations == b.drc_violations
        && a.drc_summary == b.drc_summary
        && a.drc_engine == b.drc_engine
        && a.last_gerber_bytes == b.last_gerber_bytes
        && a.pads.len() == b.pads.len()
        && a.pads
            .iter()
            .zip(&b.pads)
            .all(|(p, q)| p.x == q.x && p.y == q.y && p.net == q.net && p.label == q.label)
}

fn eda_doc_eq(a: &EdaDocumentState, b: &EdaDocumentState) -> bool {
    eda_state_eq(&a.interactive, &b.interactive) && a.board_doc == b.board_doc
}

fn grid_digest(interactive: &EdaStudioState) -> [u8; 32] {
    let mut h = Sha256Hasher::new();
    h.update(&(interactive.width as u64).to_le_bytes());
    h.update(&(interactive.height as u64).to_le_bytes());
    h.update(&[interactive.active_layer]);
    h.update(&(interactive.pads.len() as u64).to_le_bytes());
    for pad in &interactive.pads {
        h.update(&(pad.x as u64).to_le_bytes());
        h.update(&(pad.y as u64).to_le_bytes());
        h.update(&[pad.net]);
        h.update(&(pad.label.len() as u64).to_le_bytes());
        h.update(pad.label.as_bytes());
    }
    h.update(&(interactive.top_copper.len() as u64).to_le_bytes());
    for &cell in &interactive.top_copper {
        h.update(&[u8::from(cell)]);
    }
    h.update(&(interactive.bottom_copper.len() as u64).to_le_bytes());
    for &cell in &interactive.bottom_copper {
        h.update(&[u8::from(cell)]);
    }
    h.finalize()
}

fn board_digest(board_doc: Option<&EdaBoardDocument>) -> [u8; 32] {
    let mut h = Sha256Hasher::new();
    match board_doc {
        Some(board) => {
            h.update(&[1]);
            match board.encode_bspcb2() {
                Ok(encoded) => {
                    h.update(&[1]);
                    h.update(&(encoded.len() as u64).to_le_bytes());
                    h.update(encoded.as_bytes());
                }
                Err(_) => {
                    h.update(&[0]);
                    let fallback = format!("{board:?}");
                    h.update(&(fallback.len() as u64).to_le_bytes());
                    h.update(fallback.as_bytes());
                }
            }
        }
        None => h.update(&[0]),
    }
    h.finalize()
}

// ---------------------------------------------------------------------------
// Sim Document + Reversible Commands
// ---------------------------------------------------------------------------

/// One undoable edit against the Sim Analysis document ([`SimStudioState`]).
#[derive(Debug, Clone, PartialEq)]
pub enum SimEdit {
    CyclePreset,
    SetPreset(usize),
    ToggleSupportedStrip,
    SetSupportedStrip(bool),
    AdjustLoad(f32),
    SetLoad(f32),
    AdjustStiffness(f32),
    SetStiffness(f32),
    SetLength(f32),
}

impl SimEdit {
    fn label(&self) -> &'static str {
        match self {
            Self::CyclePreset | Self::SetPreset(_) => "beam preset",
            Self::ToggleSupportedStrip | Self::SetSupportedStrip(_) => "load footprint",
            Self::AdjustLoad(_) | Self::SetLoad(_) => "load",
            Self::AdjustStiffness(_) | Self::SetStiffness(_) => "stiffness",
            Self::SetLength(_) => "length",
        }
    }
}

/// Reversible [`foundation::undo::Command`] for [`SimStudioState`].
#[derive(Debug, Clone)]
pub struct SimEditCommand {
    edit: SimEdit,
    before: Option<SimStudioState>,
    after: Option<SimStudioState>,
}

impl SimEditCommand {
    pub fn new(edit: SimEdit) -> Self {
        Self {
            edit,
            before: None,
            after: None,
        }
    }

    fn from_staged(edit: SimEdit, before: SimStudioState, after: SimStudioState) -> Self {
        Self {
            edit,
            before: Some(before),
            after: Some(after),
        }
    }

    pub fn edit(&self) -> &SimEdit {
        &self.edit
    }
}

impl Command<SimStudioState> for SimEditCommand {
    fn apply(&mut self, doc: &mut SimStudioState) -> Result<(), String> {
        if let Some(after) = &self.after {
            if self.before.is_none() {
                self.before = Some(doc.clone());
            }
            *doc = after.clone();
            return Ok(());
        }
        let next = stage_sim_edit(doc, &self.edit)?;
        self.before = Some(doc.clone());
        self.after = Some(next.clone());
        *doc = next;
        Ok(())
    }

    fn undo(&mut self, doc: &mut SimStudioState) -> Result<(), String> {
        let Some(before) = &self.before else {
            return Err("Sim undo command was never applied".into());
        };
        *doc = before.clone();
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(crate) fn stage_sim_edit(
    sim: &SimStudioState,
    edit: &SimEdit,
) -> Result<SimStudioState, String> {
    let mut next = sim.clone();
    match *edit {
        SimEdit::CyclePreset => {
            next.cycle_preset();
        }
        SimEdit::SetPreset(idx) => {
            if idx >= SIM_PRESET_COUNT {
                return Err(format!(
                    "sim preset_idx {idx} out of range (expected 0..{SIM_PRESET_COUNT})"
                ));
            }
            next.preset_idx = idx;
            next.solve_fem();
        }
        SimEdit::ToggleSupportedStrip => {
            next.supported_strip = !next.supported_strip;
            next.solve_fem();
        }
        SimEdit::SetSupportedStrip(enabled) => {
            next.supported_strip = enabled;
            next.solve_fem();
        }
        SimEdit::AdjustLoad(delta_kn) => {
            if !delta_kn.is_finite() {
                return Err(format!("sim load delta must be finite, got {delta_kn}"));
            }
            next.adjust_load(delta_kn);
        }
        SimEdit::SetLoad(load_kn) => {
            if !load_kn.is_finite() || !(MIN_SIM_LOAD_KN..=MAX_SIM_LOAD_KN).contains(&load_kn) {
                return Err(format!(
                    "sim load_kn {load_kn} out of range ({MIN_SIM_LOAD_KN}..={MAX_SIM_LOAD_KN})"
                ));
            }
            next.load_kn = load_kn;
            next.solve_fem();
        }
        SimEdit::AdjustStiffness(delta_gpa) => {
            if !delta_gpa.is_finite() {
                return Err(format!(
                    "sim stiffness delta must be finite, got {delta_gpa}"
                ));
            }
            next.adjust_stiffness(delta_gpa);
        }
        SimEdit::SetStiffness(stiffness_gpa) => {
            if !stiffness_gpa.is_finite()
                || !(MIN_SIM_STIFFNESS_GPA..=MAX_SIM_STIFFNESS_GPA).contains(&stiffness_gpa)
            {
                return Err(format!(
                    "sim stiffness_gpa {stiffness_gpa} out of range ({MIN_SIM_STIFFNESS_GPA}..={MAX_SIM_STIFFNESS_GPA})"
                ));
            }
            next.stiffness_gpa = stiffness_gpa;
            next.solve_fem();
        }
        SimEdit::SetLength(length_m) => {
            if !length_m.is_finite() || !(MIN_SIM_LENGTH_M..=MAX_SIM_LENGTH_M).contains(&length_m) {
                return Err(format!(
                    "sim length_m {length_m} out of range ({MIN_SIM_LENGTH_M}..={MAX_SIM_LENGTH_M})"
                ));
            }
            next.length_m = length_m;
            next.solve_fem();
        }
    }
    Ok(next)
}

pub(crate) fn sim_authored_eq(a: &SimStudioState, b: &SimStudioState) -> bool {
    a.preset_idx == b.preset_idx
        && a.supported_strip == b.supported_strip
        && a.load_kn.to_bits() == b.load_kn.to_bits()
        && a.stiffness_gpa.to_bits() == b.stiffness_gpa.to_bits()
        && a.length_m.to_bits() == b.length_m.to_bits()
}

fn sim_authored_digest(sim: &SimStudioState) -> [u8; 32] {
    let mut h = Sha256Hasher::new();
    h.update(&(sim.preset_idx as u64).to_le_bytes());
    h.update(&[u8::from(sim.supported_strip)]);
    h.update(&sim.load_kn.to_bits().to_le_bytes());
    h.update(&sim.stiffness_gpa.to_bits().to_le_bytes());
    h.update(&sim.length_m.to_bits().to_le_bytes());
    h.finalize()
}

// ---------------------------------------------------------------------------
// Audio Pattern Document + Reversible Commands
// ---------------------------------------------------------------------------

/// Authored subset of [`AudioPatternState`] captured by pattern undo commands.
///
/// Transient playback state (`playing`, `playhead_step`, meters, last WAV stats)
/// is intentionally left undisturbed across undo and redo.
#[derive(Debug, Clone)]
struct AudioPatternSnapshot {
    bpm: f32,
    steps: [[bool; AUDIO_STEP_COUNT]; AUDIO_TRACK_COUNT],
    track_muted: [bool; AUDIO_TRACK_COUNT],
    track_gain: [f32; AUDIO_TRACK_COUNT],
    selected_track: usize,
    stereo_export: bool,
    master_fx: AudioMasterFx,
}

impl AudioPatternSnapshot {
    fn from_state(state: &AudioPatternState) -> Self {
        Self {
            bpm: state.bpm,
            steps: state.steps,
            track_muted: state.track_muted,
            track_gain: state.track_gain,
            selected_track: state.selected_track,
            stereo_export: state.stereo_export,
            master_fx: state.master_fx,
        }
    }

    fn apply_to(&self, state: &mut AudioPatternState) {
        state.bpm = self.bpm;
        state.steps = self.steps;
        state.track_muted = self.track_muted;
        state.track_gain = self.track_gain;
        state.selected_track = self.selected_track;
        state.stereo_export = self.stereo_export;
        state.master_fx = self.master_fx;
    }

    fn eq_exact(&self, other: &Self) -> bool {
        self.bpm.to_bits() == other.bpm.to_bits()
            && self.steps == other.steps
            && self.track_muted == other.track_muted
            && self
                .track_gain
                .iter()
                .zip(other.track_gain)
                .all(|(a, b)| a.to_bits() == b.to_bits())
            && self.selected_track == other.selected_track
            && self.stereo_export == other.stereo_export
            && self.master_fx == other.master_fx
    }
}

/// One undoable edit against the Audio Studio step-pattern document ([`AudioPatternState`]).
#[derive(Debug, Clone, PartialEq)]
pub enum AudioPatternEdit {
    ToggleStep {
        track: usize,
        step: usize,
    },
    SetStep {
        track: usize,
        step: usize,
        active: bool,
    },
    ToggleTrackMute {
        track: usize,
    },
    SetTrackMute {
        track: usize,
        muted: bool,
    },
    AdjustTrackGain {
        track: usize,
        delta: f32,
    },
    SetTrackGain {
        track: usize,
        gain: f32,
    },
    SelectTrack {
        track: usize,
    },
    SelectNextTrack,
    AdjustBpm(f32),
    SetBpm(f32),
    CycleMasterFx,
    SetMasterFx(AudioMasterFx),
    ToggleStereoExport,
    SetStereoExport(bool),
}

impl AudioPatternEdit {
    fn label(&self) -> &'static str {
        match self {
            Self::ToggleStep { .. } | Self::SetStep { .. } => "pattern step",
            Self::ToggleTrackMute { .. } | Self::SetTrackMute { .. } => "track mute",
            Self::AdjustTrackGain { .. } | Self::SetTrackGain { .. } => "track gain",
            Self::SelectTrack { .. } | Self::SelectNextTrack => "selected track",
            Self::AdjustBpm(_) | Self::SetBpm(_) => "tempo",
            Self::CycleMasterFx | Self::SetMasterFx(_) => "master fx",
            Self::ToggleStereoExport | Self::SetStereoExport(_) => "stereo mode",
        }
    }
}

/// Reversible [`foundation::undo::Command`] for [`AudioPatternState`].
#[derive(Debug, Clone)]
pub struct AudioPatternEditCommand {
    edit: AudioPatternEdit,
    before: Option<AudioPatternSnapshot>,
    after: Option<AudioPatternSnapshot>,
}

impl AudioPatternEditCommand {
    pub fn new(edit: AudioPatternEdit) -> Self {
        Self {
            edit,
            before: None,
            after: None,
        }
    }

    fn from_staged(
        edit: AudioPatternEdit,
        before: AudioPatternSnapshot,
        after: AudioPatternSnapshot,
    ) -> Self {
        Self {
            edit,
            before: Some(before),
            after: Some(after),
        }
    }

    pub fn edit(&self) -> &AudioPatternEdit {
        &self.edit
    }
}

impl Command<AudioPatternState> for AudioPatternEditCommand {
    fn apply(&mut self, doc: &mut AudioPatternState) -> Result<(), String> {
        if let Some(after) = &self.after {
            if self.before.is_none() {
                self.before = Some(AudioPatternSnapshot::from_state(doc));
            }
            after.apply_to(doc);
            return Ok(());
        }
        let before = AudioPatternSnapshot::from_state(doc);
        let after = stage_audio_pattern_edit(&before, &self.edit)?;
        self.before = Some(before);
        self.after = Some(after.clone());
        after.apply_to(doc);
        Ok(())
    }

    fn undo(&mut self, doc: &mut AudioPatternState) -> Result<(), String> {
        let Some(before) = &self.before else {
            return Err("Audio pattern undo command was never applied".into());
        };
        before.apply_to(doc);
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn validate_audio_track(track: usize) -> Result<(), String> {
    if track >= AUDIO_TRACK_COUNT {
        return Err(format!(
            "audio track index {track} out of range (expected 0..{AUDIO_TRACK_COUNT})"
        ));
    }
    Ok(())
}

fn validate_audio_step(step: usize) -> Result<(), String> {
    if step >= AUDIO_STEP_COUNT {
        return Err(format!(
            "audio step index {step} out of range (expected 0..{AUDIO_STEP_COUNT})"
        ));
    }
    Ok(())
}

fn stage_audio_pattern_edit(
    snap: &AudioPatternSnapshot,
    edit: &AudioPatternEdit,
) -> Result<AudioPatternSnapshot, String> {
    let mut next = snap.clone();
    match *edit {
        AudioPatternEdit::ToggleStep { track, step } => {
            validate_audio_track(track)?;
            validate_audio_step(step)?;
            next.steps[track][step] = !next.steps[track][step];
        }
        AudioPatternEdit::SetStep {
            track,
            step,
            active,
        } => {
            validate_audio_track(track)?;
            validate_audio_step(step)?;
            next.steps[track][step] = active;
        }
        AudioPatternEdit::ToggleTrackMute { track } => {
            validate_audio_track(track)?;
            next.track_muted[track] = !next.track_muted[track];
        }
        AudioPatternEdit::SetTrackMute { track, muted } => {
            validate_audio_track(track)?;
            next.track_muted[track] = muted;
        }
        AudioPatternEdit::AdjustTrackGain { track, delta } => {
            validate_audio_track(track)?;
            if !delta.is_finite() {
                return Err(format!(
                    "audio track gain delta must be finite, got {delta}"
                ));
            }
            next.track_gain[track] = (next.track_gain[track] + delta).clamp(0.0, MAX_AUDIO_GAIN);
        }
        AudioPatternEdit::SetTrackGain { track, gain } => {
            validate_audio_track(track)?;
            if !gain.is_finite() || !(0.0..=MAX_AUDIO_GAIN).contains(&gain) {
                return Err(format!(
                    "audio track gain {gain} out of range (0.0..={MAX_AUDIO_GAIN})"
                ));
            }
            next.track_gain[track] = gain;
        }
        AudioPatternEdit::SelectTrack { track } => {
            validate_audio_track(track)?;
            next.selected_track = track;
        }
        AudioPatternEdit::SelectNextTrack => {
            next.selected_track = (next.selected_track + 1) % AUDIO_TRACK_COUNT;
        }
        AudioPatternEdit::AdjustBpm(delta) => {
            if !delta.is_finite() {
                return Err(format!("audio bpm delta must be finite, got {delta}"));
            }
            next.bpm = (next.bpm + delta).clamp(40.0, 240.0);
        }
        AudioPatternEdit::SetBpm(bpm) => {
            if !bpm.is_finite() || !(MIN_AUDIO_BPM..=MAX_AUDIO_BPM).contains(&bpm) {
                return Err(format!(
                    "audio bpm {bpm} out of range ({MIN_AUDIO_BPM}..={MAX_AUDIO_BPM})"
                ));
            }
            next.bpm = bpm;
        }
        AudioPatternEdit::CycleMasterFx => {
            next.master_fx = next.master_fx.next();
        }
        AudioPatternEdit::SetMasterFx(fx) => {
            next.master_fx = fx;
        }
        AudioPatternEdit::ToggleStereoExport => {
            next.stereo_export = !next.stereo_export;
        }
        AudioPatternEdit::SetStereoExport(stereo) => {
            next.stereo_export = stereo;
        }
    }
    Ok(next)
}

fn audio_pattern_authored_digest(audio: &AudioPatternState) -> [u8; 32] {
    let mut h = Sha256Hasher::new();
    h.update(&audio.bpm.to_bits().to_le_bytes());
    for track in &audio.steps {
        for &step in track {
            h.update(&[u8::from(step)]);
        }
    }
    for &muted in &audio.track_muted {
        h.update(&[u8::from(muted)]);
    }
    for &gain in &audio.track_gain {
        h.update(&gain.to_bits().to_le_bytes());
    }
    h.update(&(audio.selected_track as u64).to_le_bytes());
    h.update(&[u8::from(audio.stereo_export)]);
    let fx_tag = match audio.master_fx {
        AudioMasterFx::Clean => 0u8,
        AudioMasterFx::WarmDrive => 1u8,
        AudioMasterFx::LowPass => 2u8,
    };
    h.update(&[fx_tag]);
    h.finalize()
}

// ---------------------------------------------------------------------------
// CAD Kernel Undo/Redo + Bounded Cap + Save-Point Tracker
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct CadPartIdentity {
    part_id: String,
    preset: Option<OcctBrepPreset>,
}

#[derive(Debug, Clone)]
struct CadSavePoint {
    part: Option<CadPartIdentity>,
    doc_content_digest: [u8; 32],
    saved_cursor: usize,
    reachable: bool,
}

#[derive(Debug, Clone)]
struct CadUndoTracker {
    capacity: usize,
    tracked_part: Option<CadPartIdentity>,
    last_seen_revision: u64,
    last_seen_digest: [u8; 32],
    last_kernel_cursor: usize,
    last_kernel_len: usize,
    undo_floor: usize,
    dropped: u64,
    save_point: CadSavePoint,
}

impl Default for CadUndoTracker {
    fn default() -> Self {
        Self::new(DEFAULT_DOCUMENT_UNDO_CAPACITY)
            .expect("DEFAULT_DOCUMENT_UNDO_CAPACITY must be >= 1")
    }
}

impl CadUndoTracker {
    fn new(capacity: usize) -> Result<Self, UndoError> {
        if capacity == 0 {
            return Err(UndoError::InvalidCapacity);
        }
        let empty_digest = cad_doc_content_digest(None);
        Ok(Self {
            capacity,
            tracked_part: None,
            last_seen_revision: 0,
            last_seen_digest: empty_digest,
            last_kernel_cursor: 0,
            last_kernel_len: 0,
            undo_floor: 0,
            dropped: 0,
            save_point: CadSavePoint {
                part: None,
                doc_content_digest: empty_digest,
                saved_cursor: 0,
                reachable: true,
            },
        })
    }

    fn set_capacity(
        &mut self,
        part: Option<&ActiveCadPart>,
        capacity: usize,
    ) -> Result<(), String> {
        if capacity == 0 {
            return Err(UndoError::InvalidCapacity.to_string());
        }
        self.sync(part);
        self.capacity = capacity;
        if let Some(p) = part {
            let cursor = p.history().cursor();
            let floor = self.effective_floor(p);
            if cursor.saturating_sub(floor) > self.capacity {
                let new_floor = cursor.saturating_sub(self.capacity);
                let newly_dropped = new_floor.saturating_sub(floor) as u64;
                self.undo_floor = self.undo_floor.max(new_floor);
                self.dropped = self.dropped.saturating_add(newly_dropped);
                if self.save_point.reachable && self.save_point.saved_cursor < self.undo_floor {
                    self.save_point.reachable = false;
                }
            }
        }
        Ok(())
    }

    fn clear_history(&mut self, part: Option<&ActiveCadPart>, clean: bool) {
        self.sync(part);
        if let Some(p) = part {
            let cursor = p.history().cursor();
            self.undo_floor = cursor;
            self.dropped = 0;
        } else {
            self.undo_floor = 0;
            self.dropped = 0;
        }
        if clean {
            self.mark_saved(part);
        } else {
            self.save_point.reachable = false;
        }
    }

    fn mark_saved(&mut self, part: Option<&ActiveCadPart>) {
        self.sync(part);
        self.save_point = CadSavePoint {
            part: part.map(cad_identity),
            doc_content_digest: cad_doc_content_digest(part),
            saved_cursor: part.map_or(0, |p| p.history().cursor()),
            reachable: true,
        };
    }

    fn sync(&mut self, part: Option<&ActiveCadPart>) {
        let Some(p) = part else {
            self.tracked_part = None;
            self.last_seen_revision = 0;
            self.last_seen_digest = cad_doc_content_digest(None);
            self.last_kernel_cursor = 0;
            self.last_kernel_len = 0;
            self.undo_floor = 0;
            self.dropped = 0;
            return;
        };

        let id = cad_identity(p);
        let revision = p.revision();
        let digest = cad_doc_content_digest(Some(p));
        let history = p.history();
        let cursor = history.cursor();
        let len = history.entries().len();

        let same_session = self.is_same_session(&id, revision, digest);

        if !same_session {
            self.tracked_part = Some(id);
            self.last_seen_revision = revision;
            self.last_seen_digest = digest;
            self.last_kernel_cursor = cursor;
            self.last_kernel_len = len;
            self.undo_floor = 0;
            self.dropped = 0;
            self.enforce_capacity(p);
            return;
        }

        // Detect kernel-level history eviction (when entries was full and push_committed
        // removed index 0, shifting all history indices left by 1 while keeping cursor constant).
        if revision > self.last_seen_revision
            && len == self.last_kernel_len
            && cursor == self.last_kernel_cursor
            && len > 0
            && cursor == len
        {
            let prev_effective = cad_construction_steps(history).max(self.undo_floor);
            self.undo_floor = self.undo_floor.saturating_sub(1);
            if prev_effective == 0 {
                self.dropped = self.dropped.saturating_add(1);
            }
            if self.save_point.reachable && self.save_point.part.as_ref() == Some(&id) {
                if self.save_point.saved_cursor == 0 {
                    self.save_point.reachable = false;
                } else {
                    self.save_point.saved_cursor -= 1;
                }
            }
        }

        self.last_seen_revision = revision;
        self.last_seen_digest = digest;
        self.last_kernel_cursor = cursor;
        self.last_kernel_len = len;
        self.enforce_capacity(p);
    }

    fn is_same_session(&self, id: &CadPartIdentity, revision: u64, digest: [u8; 32]) -> bool {
        self.tracked_part.as_ref() == Some(id)
            && (revision > self.last_seen_revision
                || (revision == self.last_seen_revision && digest == self.last_seen_digest))
    }

    fn note_edit_branched(&mut self, before_cursor: usize, part: Option<&ActiveCadPart>) {
        let Some(p) = part else {
            return;
        };
        let id = cad_identity(p);
        if self.save_point.reachable
            && self.save_point.part.as_ref() == Some(&id)
            && before_cursor < self.save_point.saved_cursor
        {
            self.save_point.reachable = false;
        }
        self.sync(part);
    }

    fn enforce_capacity(&mut self, part: &ActiveCadPart) {
        let cursor = part.history().cursor();
        let floor = self.effective_floor(part);
        let depth = cursor.saturating_sub(floor);
        if depth > self.capacity {
            let new_floor = cursor.saturating_sub(self.capacity);
            let newly_dropped = new_floor.saturating_sub(floor) as u64;
            self.undo_floor = self.undo_floor.max(new_floor);
            self.dropped = self.dropped.saturating_add(newly_dropped);
        }
        let final_floor = self.effective_floor(part);
        let id = cad_identity(part);
        if self.save_point.reachable
            && self.save_point.part.as_ref() == Some(&id)
            && self.save_point.saved_cursor < final_floor
        {
            self.save_point.reachable = false;
        }
    }

    fn effective_floor(&self, part: &ActiveCadPart) -> usize {
        cad_construction_steps(part.history()).max(self.undo_floor)
    }

    fn effective_capacity(&self, part: Option<&ActiveCadPart>) -> usize {
        match part {
            Some(ActiveCadPart::Live(ws)) => self
                .capacity
                .min(ws.occt_session().config().max_history_entries),
            _ => self.capacity,
        }
    }

    fn can_undo(&self, part: Option<&ActiveCadPart>) -> bool {
        let Some(p) = part else {
            return false;
        };
        let cursor = p.history().cursor();
        let floor = self.effective_floor_readonly(p);
        match p {
            ActiveCadPart::Live(ws) => ws.can_undo() && cursor > floor,
            ActiveCadPart::Deferred(_) => cursor > floor,
        }
    }

    fn can_redo(&self, part: Option<&ActiveCadPart>) -> bool {
        let Some(p) = part else {
            return false;
        };
        match p {
            ActiveCadPart::Live(ws) => ws.can_redo(),
            ActiveCadPart::Deferred(def) => def.history().can_redo(),
        }
    }

    fn undo_len(&self, part: Option<&ActiveCadPart>) -> usize {
        let Some(p) = part else {
            return 0;
        };
        let cursor = p.history().cursor();
        let floor = self.effective_floor_readonly(p);
        cursor
            .saturating_sub(floor)
            .min(self.effective_capacity(part))
    }

    fn redo_len(&self, part: Option<&ActiveCadPart>) -> usize {
        let Some(p) = part else {
            return 0;
        };
        let history = p.history();
        history.entries().len().saturating_sub(history.cursor())
    }

    fn is_dirty(&self, part: Option<&ActiveCadPart>) -> bool {
        if !self.save_point.reachable {
            return true;
        }
        let current_id = part.map(cad_identity);
        if self.save_point.part != current_id {
            return true;
        }
        if let Some(p) = part {
            let cursor = p.history().cursor();
            let floor = self.effective_floor_readonly(p);
            if self.save_point.saved_cursor < floor {
                return true;
            }
            if cursor != self.save_point.saved_cursor {
                return true;
            }
        }
        cad_doc_content_digest(part) != self.save_point.doc_content_digest
    }

    /// Computes effective floor without mutating `self`, accounting for any edits
    /// applied directly via `edit_cad_part_dimension` before `sync` ran.
    fn dropped_readonly(&self, part: Option<&ActiveCadPart>) -> u64 {
        let Some(p) = part else {
            return self.dropped;
        };
        let id = cad_identity(p);
        let same_session = self.is_same_session(&id, p.revision(), cad_doc_content_digest(Some(p)));
        let (base_floor, base_dropped) = if same_session {
            (
                cad_construction_steps(p.history()).max(self.undo_floor),
                self.dropped,
            )
        } else {
            (cad_construction_steps(p.history()), 0)
        };
        let extra = p
            .history()
            .cursor()
            .saturating_sub(base_floor)
            .saturating_sub(self.capacity) as u64;
        base_dropped.saturating_add(extra)
    }

    fn effective_floor_readonly(&self, part: &ActiveCadPart) -> usize {
        let id = cad_identity(part);
        let same_session =
            self.is_same_session(&id, part.revision(), cad_doc_content_digest(Some(part)));
        let base_floor = if same_session {
            cad_construction_steps(part.history()).max(self.undo_floor)
        } else {
            cad_construction_steps(part.history())
        };
        let cursor = part.history().cursor();
        base_floor.max(cursor.saturating_sub(self.capacity))
    }
}

fn cad_identity(part: &ActiveCadPart) -> CadPartIdentity {
    CadPartIdentity {
        part_id: part.part_id().to_owned(),
        preset: part.preset(),
    }
}

fn cad_construction_steps(history: &CommandHistory) -> usize {
    history
        .entries()
        .iter()
        .take_while(|cmd| matches!(cmd, CadKernelCommand::AddFeature(_)))
        .count()
}

/// Deterministic SHA-256 fingerprint of a CAD part's authored document content,
/// excluding the monotonically increasing `PartDocument::revision` and history
/// cursor so undoing back to a save point matches it cleanly.
fn cad_doc_content_digest(part: Option<&ActiveCadPart>) -> [u8; 32] {
    let mut h = Sha256Hasher::new();
    let Some(p) = part else {
        h.update(&[0]);
        return h.finalize();
    };
    h.update(&[1]);
    let part_id = p.part_id().as_bytes();
    h.update(&(part_id.len() as u64).to_le_bytes());
    h.update(part_id);
    match p.preset() {
        Some(preset) => {
            h.update(&[1]);
            let name = preset.name().as_bytes();
            h.update(&(name.len() as u64).to_le_bytes());
            h.update(name);
        }
        None => h.update(&[0]),
    }
    h.update(&p.tess_lin_deflection_mm().to_bits().to_le_bytes());
    h.update(&p.tess_ang_deflection_rad().to_bits().to_le_bytes());

    let mut canonical_doc = p.document().clone();
    canonical_doc.revision = 0;
    let encoded = ParametricConfig::default_config()
        .and_then(|cfg| encode_document(&canonical_doc, &CommandHistory::new(), &cfg));
    match encoded {
        Ok(pcad) => {
            h.update(&[1]);
            h.update(&(pcad.len() as u64).to_le_bytes());
            h.update(pcad.as_bytes());
        }
        Err(_) => {
            h.update(&[0]);
            let fallback = format!("{canonical_doc:?}");
            h.update(&(fallback.len() as u64).to_le_bytes());
            h.update(fallback.as_bytes());
        }
    }
    h.finalize()
}

// ---------------------------------------------------------------------------
// CAD Studio preset panel and commands
// ---------------------------------------------------------------------------

/// One undoable edit against the preset panel, independent of the open part.
#[derive(Debug, Clone, PartialEq)]
pub enum CadPanelEdit {
    CycleSolid,
    SetSolidKind(usize),
    AdjustFillet(f32),
    SetFillet(f32),
    AdjustScale(f32),
    SetDims([f32; 3]),
}

impl CadPanelEdit {
    fn label(&self) -> &'static str {
        match self {
            Self::CycleSolid | Self::SetSolidKind(_) => "solid preset",
            Self::AdjustFillet(_) | Self::SetFillet(_) => "fillet radius",
            Self::AdjustScale(_) | Self::SetDims(_) => "dimensions",
        }
    }
}

/// Reversible [`foundation::undo::Command`] for [`CadStudioState`].
#[derive(Debug, Clone)]
pub struct CadPanelEditCommand {
    edit: CadPanelEdit,
    before: Option<CadStudioState>,
    after: Option<CadStudioState>,
}

impl CadPanelEditCommand {
    pub fn new(edit: CadPanelEdit) -> Self {
        Self {
            edit,
            before: None,
            after: None,
        }
    }

    pub fn edit(&self) -> &CadPanelEdit {
        &self.edit
    }
}

impl Command<CadStudioState> for CadPanelEditCommand {
    fn apply(&mut self, doc: &mut CadStudioState) -> Result<(), String> {
        if let Some(after) = &self.after {
            if self.before.is_none() {
                self.before = Some(doc.clone());
            }
            *doc = after.clone();
            return Ok(());
        }
        let next = stage_cad_panel_edit(doc, &self.edit)?;
        self.before = Some(doc.clone());
        self.after = Some(next.clone());
        *doc = next;
        Ok(())
    }

    fn undo(&mut self, doc: &mut CadStudioState) -> Result<(), String> {
        let Some(before) = &self.before else {
            return Err("CAD panel undo command was never applied".into());
        };
        *doc = before.clone();
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn stage_cad_panel_edit(
    cad: &CadStudioState,
    edit: &CadPanelEdit,
) -> Result<CadStudioState, String> {
    let mut next = cad.clone();
    match *edit {
        CadPanelEdit::CycleSolid => {
            next.cycle_solid();
        }
        CadPanelEdit::SetSolidKind(idx) => {
            if idx >= CAD_SOLID_COUNT {
                return Err(format!(
                    "CAD solid_kind_idx {idx} out of range (expected 0..{CAD_SOLID_COUNT})"
                ));
            }
            next.solid_kind_idx = idx;
        }
        CadPanelEdit::AdjustFillet(delta) => {
            if !delta.is_finite() {
                return Err(format!("CAD fillet delta must be finite, got {delta}"));
            }
            next.adjust_fillet(delta);
        }
        CadPanelEdit::SetFillet(radius_m) => {
            let min_dim = next.dims_m[0].min(next.dims_m[1]).min(next.dims_m[2]);
            let max_fillet = (min_dim * 0.45).max(0.0);
            if !radius_m.is_finite() || !(0.0..=max_fillet).contains(&radius_m) {
                return Err(format!(
                    "CAD fillet_r_m {radius_m} out of range (0.0..={max_fillet:.4})"
                ));
            }
            next.fillet_r_m = radius_m;
        }
        CadPanelEdit::AdjustScale(delta) => {
            if !delta.is_finite() {
                return Err(format!("CAD scale delta must be finite, got {delta}"));
            }
            next.adjust_scale(delta);
        }
        CadPanelEdit::SetDims(dims_m) => {
            for (axis, d) in dims_m.iter().copied().enumerate() {
                if !d.is_finite() || !(MIN_CAD_DIM_M..=MAX_CAD_DIM_M).contains(&d) {
                    return Err(format!(
                        "CAD dims_m[{axis}] {d} out of range ({MIN_CAD_DIM_M}..={MAX_CAD_DIM_M})"
                    ));
                }
            }
            next.dims_m = dims_m;
            let min_dim = next.dims_m[0].min(next.dims_m[1]).min(next.dims_m[2]);
            let max_fillet = (min_dim * 0.45).max(0.0);
            next.fillet_r_m = next.fillet_r_m.clamp(0.0, max_fillet);
        }
    }
    Ok(next)
}

fn cad_panel_eq(a: &CadStudioState, b: &CadStudioState) -> bool {
    a.solid_kind_idx == b.solid_kind_idx
        && a.dims_m
            .iter()
            .zip(b.dims_m)
            .all(|(x, y)| x.to_bits() == y.to_bits())
        && a.fillet_r_m.to_bits() == b.fillet_r_m.to_bits()
}

fn cad_panel_authored_digest(cad: &CadStudioState) -> [u8; 32] {
    let mut h = Sha256Hasher::new();
    h.update(&(cad.solid_kind_idx as u64).to_le_bytes());
    for d in cad.dims_m {
        h.update(&d.to_bits().to_le_bytes());
    }
    h.update(&cad.fillet_r_m.to_bits().to_le_bytes());
    h.finalize()
}

// ---------------------------------------------------------------------------
// Per-App Undo State on DesktopStudioApp
// ---------------------------------------------------------------------------

/// Pairs a [`TrackedHistory`] with the SHA-256 digest of the last authored document
/// state observed by `document_undo`.
///
/// Direct edits outside `document_undo` invalidate the history and save point
/// when the authored digest changes. A file or host replacement also clears
/// history explicitly because two different documents can have identical bytes.
#[derive(Debug)]
struct SyncedHistory<D> {
    tracked: TrackedHistory<D>,
    last_known_digest: [u8; 32],
    group_start: Option<Box<D>>,
}

impl<D> SyncedHistory<D> {
    fn new(initial_digest: [u8; 32]) -> Self {
        Self {
            tracked: TrackedHistory::default_bounded(),
            last_known_digest: initial_digest,
            group_start: None,
        }
    }

    #[inline]
    fn is_stale(&self, current_digest: [u8; 32]) -> bool {
        self.last_known_digest != current_digest
    }

    /// Drops stale history and clears the save point if the live document diverged
    /// from the last authored state known to this history.
    fn sync(&mut self, current_digest: [u8; 32]) -> bool {
        if self.last_known_digest != current_digest {
            self.tracked.clear(false);
            self.group_start = None;
            self.last_known_digest = current_digest;
            true
        } else {
            false
        }
    }

    #[inline]
    fn note_state(&mut self, current_digest: [u8; 32]) {
        self.last_known_digest = current_digest;
    }

    #[inline]
    fn can_undo(&self, current_digest: [u8; 32]) -> bool {
        !self.is_stale(current_digest) && self.tracked.can_undo()
    }

    #[inline]
    fn can_redo(&self, current_digest: [u8; 32]) -> bool {
        !self.is_stale(current_digest) && self.tracked.can_redo()
    }

    #[inline]
    fn is_dirty(&self, current_digest: [u8; 32]) -> bool {
        self.is_stale(current_digest) || self.tracked.is_dirty()
    }

    fn status(&self, document: DocumentKind, current_digest: [u8; 32]) -> DocumentUndoStatus {
        if self.is_stale(current_digest) {
            DocumentUndoStatus {
                document,
                can_undo: false,
                can_redo: false,
                undo_len: 0,
                redo_len: 0,
                capacity: self.tracked.capacity(),
                dropped: 0,
                dirty: true,
            }
        } else {
            status_from_tracked(document, &self.tracked)
        }
    }

    fn mark_saved(&mut self, current_digest: [u8; 32]) {
        self.sync(current_digest);
        self.tracked.mark_saved();
    }

    fn clear(&mut self, current_digest: [u8; 32], clean: bool) {
        self.tracked.clear(clean);
        self.group_start = None;
        self.last_known_digest = current_digest;
    }
}

// A fully validated replacement needs only the state on the other side
// of the edit. Undo and redo never rerun a router or validate stale inputs.
struct Replace<D>(D);

impl<D: 'static> Command<D> for Replace<D> {
    fn apply(&mut self, doc: &mut D) -> Result<(), String> {
        std::mem::swap(doc, &mut self.0);
        Ok(())
    }

    fn undo(&mut self, doc: &mut D) -> Result<(), String> {
        self.apply(doc)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl<D: 'static> SyncedHistory<D> {
    // History::execute discards redo immediately. Keep edits visible during
    // a group, counting them for mid-group saves, and defer the branch until
    // commit. Aborting then restores both the document and its old redo tail.
    fn replace(&mut self, current: &mut D, next: D) -> Result<(), String> {
        if let Some(count) = &mut self.tracked.open_group_edits {
            let old = std::mem::replace(current, next);
            if *count == 0 {
                self.group_start = Some(Box::new(old));
            }
            *count += 1;
            return Ok(());
        }
        self.tracked
            .execute(current, Box::new(Replace(next)))
            .map_err(|e| e.to_string())
    }

    fn step_replacement(&mut self, doc: &mut D, redo: bool) -> Result<(), String> {
        let changed = if redo {
            self.tracked.try_redo(doc)
        } else {
            self.tracked.try_undo(doc)
        }
        .map_err(|e| e.to_string())?;
        debug_assert!(changed, "a reachable replacement must be present");
        Ok(())
    }

    fn commit_replacements(&mut self, current: &mut D) -> Result<(), String> {
        if let Some(before) = self.group_start.take() {
            let proposed = std::mem::replace(current, *before);
            // The group already counted all edits for mid-group save points.
            self.tracked
                .push_command(current, Box::new(Replace(proposed)))
                .map_err(|e| e.to_string())?;
        }
        self.tracked.commit_group().map_err(|e| e.to_string())
    }

    fn abort_replacements(&mut self, current: &mut D) -> Result<(), String> {
        self.tracked
            .abort_group(current)
            .map_err(|e| e.to_string())?;
        if let Some(before) = self.group_start.take() {
            *current = *before;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum EdaTarget {
    Board,
    #[default]
    Grid,
}

impl EdaEdit {
    fn target(&self) -> EdaTarget {
        match self {
            Self::NewBoard { .. }
            | Self::Board(_)
            | Self::BoardBatch(_)
            | Self::ReplaceBoard(_) => EdaTarget::Board,
            Self::ToggleTrace { .. } | Self::ToggleLayer | Self::ClearTraces => EdaTarget::Grid,
        }
    }
}

// Only an explicit group containing edits to both surfaces gets a link.
// The two positions are logical history positions *after* the group. If
// one side branches or expires, its partner cannot be replayed alone.
#[derive(Debug)]
struct JoinedEdit {
    board: Option<u64>,
    grid: Option<u64>,
}

impl JoinedEdit {
    fn positions(&self, target: EdaTarget) -> (Option<u64>, Option<u64>) {
        match target {
            EdaTarget::Board => (self.board, self.grid),
            EdaTarget::Grid => (self.grid, self.board),
        }
    }
}

#[derive(Debug)]
struct EdaHistories {
    board: SyncedHistory<Option<EdaBoardDocument>>,
    grid: SyncedHistory<EdaStudioState>,
    selected: EdaTarget,
    pending: Option<EdaTarget>,
    joined: Vec<JoinedEdit>,
}

impl Default for EdaHistories {
    fn default() -> Self {
        Self {
            board: SyncedHistory::new(board_digest(None)),
            grid: SyncedHistory::new(grid_digest(&EdaStudioState::default())),
            selected: EdaTarget::Grid,
            pending: None,
            joined: Vec::new(),
        }
    }
}

impl EdaHistories {
    fn group_active(&self) -> bool {
        self.board.tracked.is_group_active() || self.grid.tracked.is_group_active()
    }

    fn focus(&self) -> EdaTarget {
        self.pending.unwrap_or(self.selected)
    }

    // Retain markers only for steps which are still in the bounded stack.
    fn discard_links(&mut self, target: EdaTarget, floor: u64, cursor: u64) {
        self.joined.retain_mut(|step| {
            let side = match target {
                EdaTarget::Board => &mut step.board,
                EdaTarget::Grid => &mut step.grid,
            };
            if side.is_some_and(|p| p <= floor || p >= cursor) {
                *side = None;
            }
            step.board.is_some() || step.grid.is_some()
        });
    }

    fn note_edit(&mut self, target: EdaTarget) {
        if self.group_active() {
            self.pending = Some(target);
            return;
        }
        self.selected = target;
        let (floor, cursor) = match target {
            EdaTarget::Board => (
                self.board.tracked.dropped(),
                self.board.tracked.logical_pos(),
            ),
            EdaTarget::Grid => (self.grid.tracked.dropped(), self.grid.tracked.logical_pos()),
        };
        self.discard_links(target, floor, cursor);
    }

    // Count only reachable steps. A mixed transaction must be on top of
    // both stacks at once before the editor can move it in either direction.
    fn available(
        &self,
        target: EdaTarget,
        redo: bool,
        own: DocumentUndoStatus,
        other: DocumentUndoStatus,
    ) -> usize {
        let distance = |status: DocumentUndoStatus, position: u64| {
            let cursor = status.dropped + status.undo_len as u64;
            if redo {
                position.checked_sub(cursor + 1)
            } else {
                cursor.checked_sub(position)
            }
        };
        let count = |s: DocumentUndoStatus| if redo { s.redo_len } else { s.undo_len };
        let mut paired = 0;
        let mut joined = self.joined.iter();
        while let Some(step) = if redo {
            joined.next()
        } else {
            joined.next_back()
        } {
            let (here, there) = step.positions(target);
            let Some(n) = here.and_then(|p| distance(own, p)) else {
                continue;
            };
            if n >= count(own) as u64 {
                break;
            }
            if paired >= count(other)
                || there.and_then(|p| distance(other, p)) != Some(paired as u64)
            {
                return n as usize;
            }
            paired += 1;
        }
        count(own)
    }

    fn status(&self, board: [u8; 32], grid: [u8; 32]) -> DocumentUndoStatus {
        let pcb = self.board.status(DocumentKind::Eda, board);
        let scratch = self.grid.status(DocumentKind::Eda, grid);
        let target = self.target(board, grid);
        let (mut own, other) = match target {
            EdaTarget::Board => (pcb, scratch),
            EdaTarget::Grid => (scratch, pcb),
        };
        own.dirty |= other.dirty;
        own.redo_len = self.available(target, true, own, other);
        own.undo_len = self.available(target, false, own, other);
        own.can_redo &= own.redo_len > 0 && !self.group_active();
        own.can_undo &= own.undo_len > 0 && !self.group_active();
        own
    }

    fn target(&self, board: [u8; 32], grid: [u8; 32]) -> EdaTarget {
        // A direct script or host API can replace either document outside
        // the history wrapper. Never undo an older document over that edit.
        if self.board.is_stale(board) {
            EdaTarget::Board
        } else if self.grid.is_stale(grid) {
            EdaTarget::Grid
        } else {
            self.focus()
        }
    }
}

/// Per-app bounded undo/redo state stored on [`DesktopStudioApp`].
#[derive(Debug)]
pub(crate) struct State {
    cad: CadUndoTracker,
    cad_panel: SyncedHistory<CadStudioState>,
    // A panel edit remains selected across a Studio switch until the
    // concurrently open part changes or is replaced.
    panel_for_part: Option<(u64, [u8; 32])>,
    eda: EdaHistories,
    sim: SyncedHistory<SimStudioState>,
    audio_pattern: SyncedHistory<AudioPatternState>,
    daw_capacity: usize,
    daw_memory_budget_bytes: usize,
}

impl State {
    pub(crate) fn daw_capacity(&self) -> usize {
        self.daw_capacity
    }

    pub(crate) fn daw_memory_budget_bytes(&self) -> usize {
        self.daw_memory_budget_bytes
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            cad: CadUndoTracker::default(),
            panel_for_part: None,
            cad_panel: SyncedHistory::new(cad_panel_authored_digest(&CadStudioState::default())),
            eda: EdaHistories::default(),
            sim: SyncedHistory::new(sim_authored_digest(&SimStudioState::default())),
            audio_pattern: SyncedHistory::new(audio_pattern_authored_digest(
                &AudioPatternState::default(),
            )),
            daw_capacity: DEFAULT_DAW_UNDO_CAPACITY,
            daw_memory_budget_bytes: DEFAULT_DAW_UNDO_MEMORY_BUDGET_BYTES,
        }
    }
}

// ---------------------------------------------------------------------------
// DesktopStudioApp Routing, Dispatch, Edit, and Save-Point APIs
// ---------------------------------------------------------------------------

impl DesktopStudioApp {
    /// Returns the [`DocumentKind`] owned by the currently active studio, if any.
    ///
    /// Returns `Some` even while a sub-editor (such as Study, Notebook, Motor, Sim Suite,
    /// or Mix) is covering the studio so callers know not to fall through to terrain undo.
    /// When the Audio Studio DAW v2 workspace is active, returns `Some(DocumentKind::Daw)`.
    pub fn studio_owns_document_undo(&self) -> Option<DocumentKind> {
        if self.active_studio == StudioId::Audio && self.showing_daw_workspace() {
            return Some(DocumentKind::Daw);
        }
        DocumentKind::from_studio(self.active_studio)
    }

    /// Returns the [`DocumentKind`] whose document is currently active and directly
    /// editable in the active studio, or `None` when another studio, playtest, or a
    /// non-document sub-editor overlay (Study, Notebook, Motor, Sim Suite, Mix) is active.
    pub fn active_undo_document(&self) -> Option<DocumentKind> {
        if self.playtest.is_some() {
            return None;
        }
        match self.active_studio {
            StudioId::Cad if !self.showing_study() => Some(DocumentKind::Cad),
            StudioId::Eda => Some(DocumentKind::Eda),
            StudioId::SimAnalysis
                if !self.showing_notebook()
                    && !self.workspace.interactive.motor.visible()
                    && !self.showing_sim_suite() =>
            {
                Some(DocumentKind::Sim)
            }
            StudioId::Audio if self.showing_daw_workspace() => Some(DocumentKind::Daw),
            StudioId::Audio if !self.showing_mix() => Some(DocumentKind::AudioPattern),
            _ => None,
        }
    }

    /// Routes Ctrl+Z strictly to the active studio's open document.
    ///
    /// - Changes ONLY the active studio's document and never modifies terrain.
    /// - Returns [`UndoDispatchOutcome::NotOwned`] only for studios outside
    ///   CAD, EDA, Sim, and Audio.
    /// - Returns [`UndoDispatchOutcome::NothingToApply`] when the active studio is
    ///   one of the owned studios and there is nothing to undo (or a sub-editor
    ///   is covering it), signaling callers NOT to fall through to terrain undo.
    pub fn dispatch_document_undo(&mut self) -> Result<UndoDispatchOutcome, String> {
        let Some(owned) = self.studio_owns_document_undo() else {
            return Ok(UndoDispatchOutcome::NotOwned);
        };
        let Some(active) = self.active_undo_document() else {
            return Ok(UndoDispatchOutcome::NothingToApply { document: owned });
        };
        debug_assert_eq!(owned, active);
        if self.undo_document(active)? {
            Ok(UndoDispatchOutcome::Applied { document: active })
        } else {
            Ok(UndoDispatchOutcome::NothingToApply { document: active })
        }
    }

    /// Routes Ctrl+Y / Ctrl+Shift+Z strictly to the active studio's open document.
    ///
    /// Mirrors [`Self::dispatch_document_undo`] and never modifies terrain.
    pub fn dispatch_document_redo(&mut self) -> Result<UndoDispatchOutcome, String> {
        let Some(owned) = self.studio_owns_document_undo() else {
            return Ok(UndoDispatchOutcome::NotOwned);
        };
        let Some(active) = self.active_undo_document() else {
            return Ok(UndoDispatchOutcome::NothingToApply { document: owned });
        };
        debug_assert_eq!(owned, active);
        if self.redo_document(active)? {
            Ok(UndoDispatchOutcome::Applied { document: active })
        } else {
            Ok(UndoDispatchOutcome::NothingToApply { document: active })
        }
    }

    /// Undoes one step in `kind`'s document history. Returns `Ok(true)` if a step
    /// was undone, or `Ok(false)` when there is nothing to undo.
    pub fn undo_document(&mut self, kind: DocumentKind) -> Result<bool, String> {
        match kind {
            DocumentKind::Cad => self.undo_cad_document(),
            DocumentKind::Eda => self.step_eda_history(false),
            DocumentKind::Sim => self.undo_sim_document(),
            DocumentKind::AudioPattern => self.undo_audio_pattern_document(),
            DocumentKind::Daw => self.undo_daw_document(),
        }
    }

    /// Redoes one step in `kind`'s document history. Returns `Ok(true)` if a step
    /// was redone, or `Ok(false)` when there is nothing to redo.
    pub fn redo_document(&mut self, kind: DocumentKind) -> Result<bool, String> {
        match kind {
            DocumentKind::Cad => self.redo_cad_document(),
            DocumentKind::Eda => self.step_eda_history(true),
            DocumentKind::Sim => self.redo_sim_document(),
            DocumentKind::AudioPattern => self.redo_audio_pattern_document(),
            DocumentKind::Daw => self.redo_daw_document(),
        }
    }

    fn panel_owner(&self) -> Option<(u64, [u8; 32])> {
        let part = self.cad_part.as_ref()?;
        Some((part.revision(), cad_doc_content_digest(Some(part))))
    }

    fn selected_cad_part(&self) -> Option<&ActiveCadPart> {
        let part = self.cad_part.as_ref()?;
        if self.document_undo.cad_panel.tracked.is_group_active()
            || (self.document_undo.panel_for_part.is_some()
                && self.document_undo.panel_for_part == self.panel_owner())
        {
            return None;
        }
        Some(part)
    }

    pub(crate) fn note_cad_part_change(&mut self, branched_at: Option<usize>) {
        self.document_undo.panel_for_part = None;
        let part = self.cad_part.as_ref();
        match branched_at {
            Some(cursor) => self.document_undo.cad.note_edit_branched(cursor, part),
            None => self.document_undo.cad.sync(part),
        }
        self.cached_occt_cad_vis_mesh = None;
    }

    fn cad_panel_digest(&self) -> [u8; 32] {
        cad_panel_authored_digest(&self.workspace.interactive.cad)
    }

    fn eda_status(&self) -> DocumentUndoStatus {
        self.document_undo.eda.status(
            board_digest(self.eda_board_doc.as_ref()),
            grid_digest(&self.workspace.interactive.eda),
        )
    }

    fn sim_digest(&self) -> [u8; 32] {
        sim_authored_digest(&self.workspace.interactive.sim)
    }

    fn audio_pattern_digest(&self) -> [u8; 32] {
        audio_pattern_authored_digest(&self.workspace.interactive.audio)
    }

    fn sync_cad_panel_history(&mut self) {
        let digest = self.cad_panel_digest();
        self.document_undo.cad_panel.sync(digest);
    }

    fn sync_eda_history(&mut self) {
        let pcb = board_digest(self.eda_board_doc.as_ref());
        let scratch = grid_digest(&self.workspace.interactive.eda);
        let history = &mut self.document_undo.eda;
        let target = history.target(pcb, scratch);
        let board_changed = history.board.sync(pcb);
        let grid_changed = history.grid.sync(scratch);
        if board_changed {
            history.discard_links(EdaTarget::Board, 0, 0);
        }
        if grid_changed {
            history.discard_links(EdaTarget::Grid, 0, 0);
        }
        if board_changed || grid_changed {
            // An external replacement interrupted an explicit transaction.
            // Keep that replacement, but roll back the group's untouched
            // partner so no half-transaction or orphan group can survive.
            self.cancel_eda_draft();
            self.document_undo.eda.selected = target;
        }
    }

    fn cancel_eda_draft(&mut self) {
        let history = &mut self.document_undo.eda;
        if history.board.tracked.is_group_active() {
            history
                .board
                .abort_replacements(&mut self.eda_board_doc)
                .expect("uncommitted board snapshots");
            history
                .board
                .note_state(board_digest(self.eda_board_doc.as_ref()));
        }
        if history.grid.tracked.is_group_active() {
            history
                .grid
                .abort_replacements(&mut self.workspace.interactive.eda)
                .expect("uncommitted grid snapshots");
            history
                .grid
                .note_state(grid_digest(&self.workspace.interactive.eda));
        }
        history.pending = None;
    }

    fn sync_sim_history(&mut self) {
        let digest = self.sim_digest();
        self.document_undo.sim.sync(digest);
    }

    fn sync_audio_pattern_history(&mut self) {
        let digest = self.audio_pattern_digest();
        self.document_undo.audio_pattern.sync(digest);
    }

    pub fn can_undo_document(&self, kind: DocumentKind) -> bool {
        match kind {
            DocumentKind::Cad => {
                if self.selected_cad_part().is_some() {
                    self.document_undo.cad.can_undo(self.cad_part.as_ref())
                } else {
                    self.document_undo
                        .cad_panel
                        .can_undo(self.cad_panel_digest())
                }
            }
            DocumentKind::Eda => self.eda_status().can_undo,
            DocumentKind::Sim => self.document_undo.sim.can_undo(self.sim_digest()),
            DocumentKind::AudioPattern => self
                .document_undo
                .audio_pattern
                .can_undo(self.audio_pattern_digest()),
            DocumentKind::Daw => self.daw_ws.as_deref().is_some_and(DawWorkspace::can_undo),
        }
    }

    pub fn can_redo_document(&self, kind: DocumentKind) -> bool {
        match kind {
            DocumentKind::Cad => {
                if self.selected_cad_part().is_some() {
                    self.document_undo.cad.can_redo(self.cad_part.as_ref())
                } else {
                    self.document_undo
                        .cad_panel
                        .can_redo(self.cad_panel_digest())
                }
            }
            DocumentKind::Eda => self.eda_status().can_redo,
            DocumentKind::Sim => self.document_undo.sim.can_redo(self.sim_digest()),
            DocumentKind::AudioPattern => self
                .document_undo
                .audio_pattern
                .can_redo(self.audio_pattern_digest()),
            DocumentKind::Daw => self.daw_ws.as_deref().is_some_and(DawWorkspace::can_redo),
        }
    }

    pub fn can_undo_active_document(&self) -> bool {
        self.active_undo_document()
            .is_some_and(|kind| self.can_undo_document(kind))
    }

    pub fn can_redo_active_document(&self) -> bool {
        self.active_undo_document()
            .is_some_and(|kind| self.can_redo_document(kind))
    }

    pub fn document_is_dirty(&self, kind: DocumentKind) -> bool {
        match kind {
            DocumentKind::Cad => {
                self.document_undo.cad.is_dirty(self.cad_part.as_ref())
                    || self
                        .document_undo
                        .cad_panel
                        .is_dirty(self.cad_panel_digest())
            }
            DocumentKind::Eda => self.eda_status().dirty,
            DocumentKind::Sim => self.document_undo.sim.is_dirty(self.sim_digest()),
            DocumentKind::AudioPattern => self
                .document_undo
                .audio_pattern
                .is_dirty(self.audio_pattern_digest()),
            DocumentKind::Daw => self.daw_ws.as_deref().is_some_and(DawWorkspace::dirty),
        }
    }

    pub fn any_document_is_dirty(&self) -> bool {
        DocumentKind::ALL_WITH_DAW
            .into_iter()
            .any(|kind| self.document_is_dirty(kind))
    }

    pub fn document_undo_status(&self, kind: DocumentKind) -> DocumentUndoStatus {
        match kind {
            DocumentKind::Cad => {
                let dirty = self.document_is_dirty(DocumentKind::Cad);
                if let Some(part) = self.selected_cad_part() {
                    DocumentUndoStatus {
                        document: DocumentKind::Cad,
                        can_undo: self.document_undo.cad.can_undo(Some(part)),
                        can_redo: self.document_undo.cad.can_redo(Some(part)),
                        undo_len: self.document_undo.cad.undo_len(Some(part)),
                        redo_len: self.document_undo.cad.redo_len(Some(part)),
                        capacity: self.document_undo.cad.effective_capacity(Some(part)),
                        dropped: self.document_undo.cad.dropped_readonly(Some(part)),
                        dirty,
                    }
                } else {
                    let mut status = self
                        .document_undo
                        .cad_panel
                        .status(DocumentKind::Cad, self.cad_panel_digest());
                    status.dirty = dirty;
                    status
                }
            }
            DocumentKind::Eda => self.eda_status(),
            DocumentKind::Sim => self
                .document_undo
                .sim
                .status(DocumentKind::Sim, self.sim_digest()),
            DocumentKind::AudioPattern => self
                .document_undo
                .audio_pattern
                .status(DocumentKind::AudioPattern, self.audio_pattern_digest()),
            DocumentKind::Daw => match self.daw_ws.as_deref() {
                Some(ws) => DocumentUndoStatus {
                    document: DocumentKind::Daw,
                    can_undo: ws.can_undo(),
                    can_redo: ws.can_redo(),
                    undo_len: ws.undo_len(),
                    redo_len: ws.redo_len(),
                    capacity: ws.undo_capacity(),
                    dropped: ws.undo_dropped(),
                    dirty: ws.dirty(),
                },
                None => DocumentUndoStatus {
                    document: DocumentKind::Daw,
                    can_undo: false,
                    can_redo: false,
                    undo_len: 0,
                    redo_len: 0,
                    capacity: self.document_undo.daw_capacity,
                    dropped: 0,
                    dirty: false,
                },
            },
        }
    }

    pub fn active_document_undo_status(&self) -> Option<DocumentUndoStatus> {
        self.active_undo_document()
            .map(|kind| self.document_undo_status(kind))
    }

    /// Marks `kind`'s current document state as the clean save point while keeping
    /// valid undo/redo history intact.
    ///
    /// If the live document diverged externally since the last tracked operation,
    /// stale history is dropped before recording the save point so undo cannot
    /// restore an older document over the saved state. After loading a replacement
    /// document, call [`Self::clear_document_history`] with `clean = true` instead.
    pub fn mark_document_saved(&mut self, kind: DocumentKind) {
        match kind {
            DocumentKind::Cad => {
                self.document_undo.cad.mark_saved(self.cad_part.as_ref());
                let digest = self.cad_panel_digest();
                self.document_undo.cad_panel.mark_saved(digest);
            }
            DocumentKind::Eda => {
                self.sync_eda_history();
                self.document_undo.eda.board.tracked.mark_saved();
                self.document_undo.eda.grid.tracked.mark_saved();
            }
            DocumentKind::Sim => {
                let digest = self.sim_digest();
                self.document_undo.sim.mark_saved(digest);
            }
            DocumentKind::AudioPattern => {
                let digest = self.audio_pattern_digest();
                self.document_undo.audio_pattern.mark_saved(digest);
            }
            DocumentKind::Daw => {
                if let Some(ws) = self.daw_ws.as_deref_mut() {
                    ws.mark_saved();
                }
            }
        }
    }

    /// Marks all studio document histories clean at their current states after a full
    /// project **save** (preserving valid undo/redo history while dropping any stale
    /// history whose live document diverged externally).
    ///
    /// Do not use this as a project-load reset: after loading a project or replacing
    /// documents, call [`Self::clear_all_document_histories`] with `clean = true`
    /// (or [`Self::clear_document_history`] for one document) so the previous
    /// document's undo/redo entries are cleared rather than retained.
    pub fn mark_all_documents_saved(&mut self) {
        for kind in DocumentKind::ALL_WITH_DAW {
            self.mark_document_saved(kind);
        }
    }

    /// Clears `kind`'s undo/redo history, synchronizes tracking to the current live
    /// document state, and sets its dirty state (`clean = true` marks the current
    /// state as saved, e.g. after loading a document; `clean = false` leaves it dirty).
    pub fn clear_document_history(&mut self, kind: DocumentKind, clean: bool) {
        match kind {
            DocumentKind::Cad => {
                self.document_undo
                    .cad
                    .clear_history(self.cad_part.as_ref(), clean);
                let digest = self.cad_panel_digest();
                self.document_undo.cad_panel.clear(digest, clean);
                self.document_undo.panel_for_part = None;
            }
            DocumentKind::Eda => {
                let history = &mut self.document_undo.eda;
                history
                    .board
                    .clear(board_digest(self.eda_board_doc.as_ref()), clean);
                history
                    .grid
                    .clear(grid_digest(&self.workspace.interactive.eda), clean);
                history.selected = if self.eda_board_doc.is_some() {
                    EdaTarget::Board
                } else {
                    EdaTarget::Grid
                };
                history.pending = None;
                history.joined.clear();
            }
            DocumentKind::Sim => {
                let digest = self.sim_digest();
                self.document_undo.sim.clear(digest, clean);
            }
            DocumentKind::AudioPattern => {
                let digest = self.audio_pattern_digest();
                self.document_undo.audio_pattern.clear(digest, clean);
            }
            DocumentKind::Daw => {
                let capacity = self.document_undo.daw_capacity;
                let budget = self.document_undo.daw_memory_budget_bytes;
                if let Some(ws) = self.daw_ws.as_deref_mut() {
                    ws.clear_undo_history(clean);
                    let _ = ws.set_undo_capacity(capacity);
                    let _ = ws.set_undo_memory_budget_bytes(budget);
                }
            }
        }
    }

    /// Clears all studio document histories and synchronizes them to their current live
    /// states (for example with `clean = true` immediately after loading a project).
    pub fn clear_all_document_histories(&mut self, clean: bool) {
        for kind in DocumentKind::ALL_WITH_DAW {
            self.clear_document_history(kind, clean);
        }
    }

    /// Sets the bounded undo history capacity for `kind` (must be `>= 1`).
    ///
    /// Fails closed without modifying capacity if an undo group is currently open on `kind`.
    pub fn set_document_undo_capacity(
        &mut self,
        kind: DocumentKind,
        capacity: usize,
    ) -> Result<(), String> {
        if capacity == 0 {
            return Err(UndoError::InvalidCapacity.to_string());
        }
        match kind {
            DocumentKind::Cad => {
                self.sync_cad_panel_history();
                if self.document_undo.cad_panel.tracked.is_group_active() {
                    return Err(UndoError::GroupActive.to_string());
                }
                self.document_undo
                    .cad
                    .set_capacity(self.cad_part.as_ref(), capacity)?;
                self.document_undo
                    .cad_panel
                    .tracked
                    .set_capacity(capacity)
                    .map_err(|e| e.to_string())
            }
            DocumentKind::Eda => {
                self.sync_eda_history();
                let history = &mut self.document_undo.eda;
                if history.group_active() {
                    return Err(UndoError::GroupActive.to_string());
                }
                history
                    .board
                    .tracked
                    .set_capacity(capacity)
                    .map_err(|e| e.to_string())?;
                history
                    .grid
                    .tracked
                    .set_capacity(capacity)
                    .map_err(|e| e.to_string())?;
                history.joined.clear();
                Ok(())
            }
            DocumentKind::Sim => {
                self.sync_sim_history();
                self.document_undo
                    .sim
                    .tracked
                    .set_capacity(capacity)
                    .map_err(|e| e.to_string())
            }
            DocumentKind::AudioPattern => {
                self.sync_audio_pattern_history();
                self.document_undo
                    .audio_pattern
                    .tracked
                    .set_capacity(capacity)
                    .map_err(|e| e.to_string())
            }
            DocumentKind::Daw => {
                if let Some(ws) = self.daw_ws.as_deref_mut() {
                    ws.set_undo_capacity(capacity)?;
                }
                self.document_undo.daw_capacity = capacity;
                Ok(())
            }
        }
    }

    /// Sets the bounded undo history capacity for all studio document domains (must be `>= 1`).
    ///
    /// Fails atomically without modifying any document's capacity if any domain has
    /// an active undo group.
    pub fn set_all_document_undo_capacities(&mut self, capacity: usize) -> Result<(), String> {
        if capacity == 0 {
            return Err(UndoError::InvalidCapacity.to_string());
        }
        self.sync_cad_panel_history();
        self.sync_eda_history();
        self.sync_sim_history();
        self.sync_audio_pattern_history();
        if self.document_undo.cad_panel.tracked.is_group_active()
            || self.document_undo.eda.group_active()
            || self.document_undo.sim.tracked.is_group_active()
            || self.document_undo.audio_pattern.tracked.is_group_active()
            || self
                .daw_ws
                .as_deref()
                .is_some_and(DawWorkspace::is_undo_group_active)
        {
            return Err(UndoError::GroupActive.to_string());
        }
        for kind in DocumentKind::ALL_WITH_DAW {
            self.set_document_undo_capacity(kind, capacity)?;
        }
        Ok(())
    }

    /// Configures the hard memory budget in bytes for DAW undo/redo history (must be `>= 1`).
    /// Applies immediately to an open [`DawWorkspace`] and becomes the default for newly
    /// opened workspaces.
    pub fn set_daw_undo_memory_budget(&mut self, budget_bytes: usize) -> Result<(), String> {
        if budget_bytes == 0 {
            return Err("DAW undo memory budget must be at least 1 byte".into());
        }
        if let Some(ws) = self.daw_ws.as_deref_mut() {
            ws.set_undo_memory_budget_bytes(budget_bytes)?;
        }
        self.document_undo.daw_memory_budget_bytes = budget_bytes;
        Ok(())
    }

    /// Returns memory usage and eviction statistics for DAW undo/redo history.
    pub fn daw_undo_memory_stats(&self) -> DawUndoMemoryStats {
        match self.daw_ws.as_deref() {
            Some(ws) => ws.undo_memory_stats(),
            None => DawUndoMemoryStats {
                total_bytes: 0,
                audio_bytes: 0,
                metadata_bytes: 0,
                shared_buffer_count: 0,
                budget_bytes: self.document_undo.daw_memory_budget_bytes,
                dropped_entries: 0,
                memory_evictions: 0,
            },
        }
    }

    pub fn daw_begin_undo_group(&mut self, label: impl Into<String>) -> Result<(), String> {
        self.daw_ws
            .as_deref_mut()
            .ok_or_else(|| "Open DAW v2 Workspace first".to_string())?
            .begin_undo_group(label)
    }

    pub fn daw_commit_undo_group(&mut self) -> Result<(), String> {
        self.daw_ws
            .as_deref_mut()
            .ok_or_else(|| "Open DAW v2 Workspace first".to_string())?
            .commit_undo_group()
    }

    pub fn daw_abort_undo_group(&mut self) -> Result<(), String> {
        self.daw_ws
            .as_deref_mut()
            .ok_or_else(|| "Open DAW v2 Workspace first".to_string())?
            .abort_undo_group()?;
        self.sync_daw_ui_summary();
        Ok(())
    }

    fn undo_daw_document(&mut self) -> Result<bool, String> {
        let Some(ws) = self.daw_ws.as_deref_mut() else {
            return Ok(false);
        };
        let changed = ws.undo()?;
        if changed {
            let undo_len = ws.undo_len();
            let redo_len = ws.redo_len();
            self.sync_daw_ui_summary();
            self.mode_status = format!("DAW undo (undo={undo_len} redo={redo_len})");
        }
        Ok(changed)
    }

    fn redo_daw_document(&mut self) -> Result<bool, String> {
        let Some(ws) = self.daw_ws.as_deref_mut() else {
            return Ok(false);
        };
        let changed = ws.redo()?;
        if changed {
            let undo_len = ws.undo_len();
            let redo_len = ws.redo_len();
            self.sync_daw_ui_summary();
            self.mode_status = format!("DAW redo (undo={undo_len} redo={redo_len})");
        }
        Ok(changed)
    }

    // -----------------------------------------------------------------------
    // CAD tracked edits + kernel undo/redo integration
    // -----------------------------------------------------------------------

    /// Edits a named dimension on the open CAD part via [`Self::edit_cad_part_dimension`]
    /// and updates the CAD save-point and bounded history tracker.
    pub fn cad_apply_dimension_edit(&mut self, key: &str, value_mm: f64) -> Result<(), String> {
        self.document_undo.cad.sync(self.cad_part.as_ref());
        self.edit_cad_part_dimension(key, value_mm)
    }

    /// Applies a preset edit independently of any open OCCT part.
    pub fn cad_apply_panel_edit(&mut self, edit: CadPanelEdit) -> Result<bool, String> {
        self.sync_cad_panel_history();
        let label = edit.label();
        let next = stage_cad_panel_edit(&self.workspace.interactive.cad, &edit)?;
        if cad_panel_eq(&self.workspace.interactive.cad, &next) {
            return Ok(false);
        }
        self.document_undo
            .cad_panel
            .replace(&mut self.workspace.interactive.cad, next)?;
        if !self.document_undo.cad_panel.tracked.is_group_active() {
            self.document_undo.panel_for_part = self.panel_owner();
        }
        let digest = self.cad_panel_digest();
        self.document_undo.cad_panel.note_state(digest);
        self.cached_occt_cad_vis_mesh = None;
        self.mode_status = format!("CAD {label}");
        Ok(true)
    }

    pub fn cad_begin_panel_undo_group(&mut self, label: impl Into<String>) -> Result<(), String> {
        self.sync_cad_panel_history();
        self.document_undo
            .cad_panel
            .tracked
            .begin_group(label)
            .map_err(|e| e.to_string())
    }

    pub fn cad_commit_panel_undo_group(&mut self) -> Result<(), String> {
        self.sync_cad_panel_history();
        let changed = self.document_undo.cad_panel.group_start.is_some();
        self.document_undo
            .cad_panel
            .commit_replacements(&mut self.workspace.interactive.cad)?;
        if changed {
            self.document_undo.panel_for_part = self.panel_owner();
        }
        Ok(())
    }

    pub fn cad_abort_panel_undo_group(&mut self) -> Result<(), String> {
        self.sync_cad_panel_history();
        let changed = self.document_undo.cad_panel.group_start.is_some();
        self.document_undo
            .cad_panel
            .abort_replacements(&mut self.workspace.interactive.cad)?;
        let digest = self.cad_panel_digest();
        self.document_undo.cad_panel.note_state(digest);
        if changed {
            self.cached_occt_cad_vis_mesh = None;
        }
        Ok(())
    }

    fn undo_cad_document(&mut self) -> Result<bool, String> {
        self.document_undo.cad.sync(self.cad_part.as_ref());
        if let Some(part) = self.selected_cad_part() {
            if !self.document_undo.cad.can_undo(Some(part)) {
                return Ok(false);
            }
            self.undo_cad_part()?;
            return Ok(true);
        }
        self.sync_cad_panel_history();
        let changed = self
            .document_undo
            .cad_panel
            .tracked
            .try_undo(&mut self.workspace.interactive.cad)
            .map_err(|e| e.to_string())?;
        let digest = self.cad_panel_digest();
        self.document_undo.cad_panel.note_state(digest);
        if changed {
            self.cached_occt_cad_vis_mesh = None;
            self.mode_status = format!(
                "CAD undo (undo={} redo={})",
                self.document_undo.cad_panel.tracked.undo_len(),
                self.document_undo.cad_panel.tracked.redo_len()
            );
        }
        Ok(changed)
    }

    fn redo_cad_document(&mut self) -> Result<bool, String> {
        self.document_undo.cad.sync(self.cad_part.as_ref());
        if let Some(part) = self.selected_cad_part() {
            if !self.document_undo.cad.can_redo(Some(part)) {
                return Ok(false);
            }
            self.redo_cad_part()?;
            return Ok(true);
        }
        self.sync_cad_panel_history();
        let changed = self
            .document_undo
            .cad_panel
            .tracked
            .try_redo(&mut self.workspace.interactive.cad)
            .map_err(|e| e.to_string())?;
        let digest = self.cad_panel_digest();
        self.document_undo.cad_panel.note_state(digest);
        if changed {
            self.cached_occt_cad_vis_mesh = None;
            self.mode_status = format!(
                "CAD redo (undo={} redo={})",
                self.document_undo.cad_panel.tracked.undo_len(),
                self.document_undo.cad_panel.tracked.redo_len()
            );
        }
        Ok(changed)
    }

    // -----------------------------------------------------------------------
    // EDA tracked edits + foundation::undo::History integration
    // -----------------------------------------------------------------------

    /// Applies an [`EdaEdit`] through EDA's bounded [`foundation::undo::History`].
    ///
    /// Returns `Ok(true)` if the document changed and a command was pushed, `Ok(false)`
    /// for a no-op edit (preserving the redo stack), or `Err` on validation failure
    /// (leaving the document and history untouched).
    pub fn eda_apply_undoable_edit(&mut self, edit: EdaEdit) -> Result<bool, String> {
        let target = edit.target();
        // Stage only the edited side. In particular, a grid gesture must
        // never capture an old PCB or its routing reports in the grid stack.
        let current = match target {
            EdaTarget::Board => EdaDocumentState {
                board_doc: self.eda_board_doc.clone(),
                ..Default::default()
            },
            EdaTarget::Grid => EdaDocumentState {
                interactive: self.workspace.interactive.eda.clone(),
                board_doc: None,
            },
        };
        let next = stage_eda_edit(&current, &edit)?;
        if eda_doc_eq(&current, &next) {
            return Ok(false);
        }
        match target {
            EdaTarget::Board => {
                self.sync_eda_history();
                let history = &mut self.document_undo.eda;
                history
                    .board
                    .replace(&mut self.eda_board_doc, next.board_doc)?;
                history
                    .board
                    .note_state(board_digest(self.eda_board_doc.as_ref()));
                history.note_edit(target);
                self.eda_authoring.reset_session();
            }
            EdaTarget::Grid => self.record_grid_edit(next.interactive)?,
        }
        self.mode_status = format!("EDA {}", edit.label());
        Ok(true)
    }

    /// Store the successful route as a single replacement, preserving the
    /// active layer and the report computed for the whole route.
    pub(crate) fn record_grid_edit(&mut self, next: EdaStudioState) -> Result<(), String> {
        self.sync_eda_history();
        let history = &mut self.document_undo.eda;
        let grid = &mut self.workspace.interactive.eda;
        history.grid.replace(grid, next)?;
        history.grid.note_state(grid_digest(grid));
        history.note_edit(EdaTarget::Grid);
        Ok(())
    }

    pub(crate) fn reset_board_history(&mut self, opened_in_ui: bool) {
        let pcb = board_digest(self.eda_board_doc.as_ref());
        let history = &mut self.document_undo.eda.board;
        // Direct installs keep unknown save points. An interactive Open
        // establishes the file as a new clean baseline for this board only.
        let clean = opened_in_ui || !history.is_dirty(pcb);
        history.clear(pcb, clean);
        self.finish_eda_replacement(EdaTarget::Board);
    }

    pub(crate) fn reset_opened_grid_history(&mut self) {
        self.document_undo
            .eda
            .grid
            .clear(grid_digest(&self.workspace.interactive.eda), true);
        self.finish_eda_replacement(EdaTarget::Grid);
    }

    fn finish_eda_replacement(&mut self, target: EdaTarget) {
        // Clear the replaced side first so cancelling a mixed draft can
        // only restore the partner. The file may match the draft exactly.
        self.sync_eda_history();
        self.cancel_eda_draft();
        let history = &mut self.document_undo.eda;
        history.discard_links(target, 0, 0);
        history.selected = target;
    }

    pub fn eda_begin_undo_group(&mut self, label: impl Into<String>) -> Result<(), String> {
        self.sync_eda_history();
        let history = &mut self.document_undo.eda;
        if history.group_active() {
            return Err(UndoError::GroupAlreadyActive.to_string());
        }
        let label = label.into();
        history
            .board
            .tracked
            .begin_group(label.clone())
            .map_err(|e| e.to_string())?;
        history
            .grid
            .tracked
            .begin_group(label)
            .map_err(|e| e.to_string())
    }

    pub fn eda_commit_undo_group(&mut self) -> Result<(), String> {
        self.sync_eda_history();
        let history = &mut self.document_undo.eda;
        let board = history.board.group_start.is_some();
        let grid = history.grid.group_start.is_some();
        history.board.commit_replacements(&mut self.eda_board_doc)?;
        history
            .grid
            .commit_replacements(&mut self.workspace.interactive.eda)?;
        if board {
            history.note_edit(EdaTarget::Board);
        }
        if grid {
            history.note_edit(EdaTarget::Grid);
        }
        if board && grid {
            history.joined.push(JoinedEdit {
                board: Some(history.board.tracked.logical_pos()),
                grid: Some(history.grid.tracked.logical_pos()),
            });
        }
        if let Some(target) = history.pending.take() {
            history.selected = target;
        }
        Ok(())
    }

    pub fn eda_abort_undo_group(&mut self) -> Result<(), String> {
        self.sync_eda_history();
        let history = &mut self.document_undo.eda;
        if !history.group_active() {
            return Err(UndoError::NoActiveGroup.to_string());
        }
        let edited_board = history.board.group_start.is_some();
        self.cancel_eda_draft();
        if edited_board {
            self.eda_authoring.reset_session();
        }
        Ok(())
    }

    fn step_eda_history(&mut self, redo: bool) -> Result<bool, String> {
        self.sync_eda_history();
        let history = &mut self.document_undo.eda;
        if history.group_active() {
            return Err(UndoError::GroupActive.to_string());
        }
        let target = history.selected;
        let status = history.status(
            history.board.last_known_digest,
            history.grid.last_known_digest,
        );
        let available = if redo {
            status.can_redo
        } else {
            status.can_undo
        };
        if !available {
            return Ok(false);
        }
        let step = match target {
            EdaTarget::Board => history.board.tracked.logical_pos(),
            EdaTarget::Grid => history.grid.tracked.logical_pos(),
        } + u64::from(redo);
        let joined = history
            .joined
            .iter()
            .any(|group| group.positions(target).0 == Some(step));
        if joined || target == EdaTarget::Board {
            let board = &mut self.eda_board_doc;
            history.board.step_replacement(board, redo)?;
            history.board.note_state(board_digest(board.as_ref()));
            self.eda_authoring.reset_session();
        }
        if joined || target == EdaTarget::Grid {
            let grid = &mut self.workspace.interactive.eda;
            history.grid.step_replacement(grid, redo)?;
            history.grid.note_state(grid_digest(grid));
        }
        let status = history.status(
            history.board.last_known_digest,
            history.grid.last_known_digest,
        );
        let action = if redo { "redo" } else { "undo" };
        self.mode_status = format!(
            "EDA {action} (undo={} redo={})",
            status.undo_len, status.redo_len
        );
        Ok(true)
    }

    // -----------------------------------------------------------------------
    // Sim tracked edits + foundation::undo::History integration
    // -----------------------------------------------------------------------

    /// Applies a [`SimEdit`] through Sim's bounded [`foundation::undo::History`].
    ///
    /// Returns `Ok(true)` if authored Sim parameters changed, `Ok(false)` for a no-op
    /// (preserving redo), or `Err` on invalid input (leaving state and history untouched).
    pub fn sim_apply_undoable_edit(&mut self, edit: SimEdit) -> Result<bool, String> {
        self.sync_sim_history();
        let next = stage_sim_edit(&self.workspace.interactive.sim, &edit)?;
        self.record_sim_edit(edit, next)
    }

    pub(crate) fn sim_edit_group_active(&self) -> bool {
        self.document_undo.sim.tracked.is_group_active()
    }

    /// Sim commands replay immutable before/after snapshots. Walk them on a
    /// scratch model so a pending solve changes neither the saved inputs nor
    /// the history cursor. Only a current publication commits the walk.
    pub(crate) fn sim_history_at(
        &mut self,
        offset: isize,
        commit: bool,
    ) -> Result<Option<SimStudioState>, String> {
        self.sync_sim_history();
        let tracked = &mut self.document_undo.sim.tracked;
        if tracked.is_group_active() {
            return Err("A Sim edit group is already active".into());
        }
        let count = offset.unsigned_abs();
        let redo = offset > 0;
        if count
            > if redo {
                tracked.redo_len()
            } else {
                tracked.undo_len()
            }
        {
            return Ok(None);
        }
        let mut scratch = self.workspace.interactive.sim.clone();
        let mut step = |redo: bool, state: &mut SimStudioState| {
            let changed = if redo {
                tracked.try_redo(state)
            } else {
                tracked.try_undo(state)
            }
            .map_err(|e| e.to_string())?;
            changed
                .then_some(())
                .ok_or_else(|| "Sim history moved during replay".to_string())
        };
        for done in 0..count {
            if let Err(error) = step(redo, &mut scratch) {
                for _ in 0..done {
                    step(!redo, &mut scratch)?;
                }
                return Err(error);
            }
        }
        if commit {
            self.workspace.interactive.sim = scratch.clone();
            let digest = self.sim_digest();
            self.document_undo.sim.note_state(digest);
        } else {
            let mut restore = scratch.clone();
            for _ in 0..count {
                step(!redo, &mut restore)?;
            }
        }
        Ok(Some(scratch))
    }

    /// An interactive solve supplies the accepted solid as the command's
    /// after-state. An unsuccessful proposal never invalidates the redo stack.
    pub(crate) fn record_sim_edit(
        &mut self,
        edit: SimEdit,
        next: SimStudioState,
    ) -> Result<bool, String> {
        let label = edit.label();
        if sim_authored_eq(&self.workspace.interactive.sim, &next) {
            return Ok(false);
        }
        self.sync_sim_history();
        let cmd = SimEditCommand::from_staged(edit, self.workspace.interactive.sim.clone(), next);
        self.document_undo
            .sim
            .tracked
            .execute(&mut self.workspace.interactive.sim, Box::new(cmd))
            .map_err(|e| e.to_string())?;
        let digest = self.sim_digest();
        self.document_undo.sim.note_state(digest);
        self.mode_status = format!("Sim {label}");
        Ok(true)
    }

    pub fn sim_begin_undo_group(&mut self, label: impl Into<String>) -> Result<(), String> {
        self.sync_sim_history();
        self.document_undo
            .sim
            .tracked
            .begin_group(label)
            .map_err(|e| e.to_string())
    }

    pub fn sim_commit_undo_group(&mut self) -> Result<(), String> {
        self.sync_sim_history();
        self.document_undo
            .sim
            .tracked
            .commit_group()
            .map_err(|e| e.to_string())
    }

    pub fn sim_abort_undo_group(&mut self) -> Result<(), String> {
        self.sync_sim_history();
        let res = self
            .document_undo
            .sim
            .tracked
            .abort_group(&mut self.workspace.interactive.sim)
            .map_err(|e| e.to_string());
        let digest = self.sim_digest();
        self.document_undo.sim.note_state(digest);
        res
    }

    fn undo_sim_document(&mut self) -> Result<bool, String> {
        self.sync_sim_history();
        let changed = self
            .document_undo
            .sim
            .tracked
            .try_undo(&mut self.workspace.interactive.sim)
            .map_err(|e| e.to_string())?;
        let digest = self.sim_digest();
        self.document_undo.sim.note_state(digest);
        if changed {
            self.mode_status = format!(
                "Sim undo (undo={} redo={})",
                self.document_undo.sim.tracked.undo_len(),
                self.document_undo.sim.tracked.redo_len()
            );
        }
        Ok(changed)
    }

    fn redo_sim_document(&mut self) -> Result<bool, String> {
        self.sync_sim_history();
        let changed = self
            .document_undo
            .sim
            .tracked
            .try_redo(&mut self.workspace.interactive.sim)
            .map_err(|e| e.to_string())?;
        let digest = self.sim_digest();
        self.document_undo.sim.note_state(digest);
        if changed {
            self.mode_status = format!(
                "Sim redo (undo={} redo={})",
                self.document_undo.sim.tracked.undo_len(),
                self.document_undo.sim.tracked.redo_len()
            );
        }
        Ok(changed)
    }

    // -----------------------------------------------------------------------
    // Audio pattern tracked edits + foundation::undo::History integration
    // -----------------------------------------------------------------------

    /// Applies an [`AudioPatternEdit`] through Audio pattern's bounded
    /// [`foundation::undo::History`].
    ///
    /// Returns `Ok(true)` if authored pattern state changed, `Ok(false)` for a no-op
    /// (preserving redo), or `Err` on invalid input (leaving state and history untouched).
    pub fn audio_pattern_apply_undoable_edit(
        &mut self,
        edit: AudioPatternEdit,
    ) -> Result<bool, String> {
        self.sync_audio_pattern_history();
        let label = edit.label();
        let before = AudioPatternSnapshot::from_state(&self.workspace.interactive.audio);
        let after = stage_audio_pattern_edit(&before, &edit)?;
        if before.eq_exact(&after) {
            return Ok(false);
        }
        let cmd = AudioPatternEditCommand::from_staged(edit, before, after);
        self.document_undo
            .audio_pattern
            .tracked
            .execute(&mut self.workspace.interactive.audio, Box::new(cmd))
            .map_err(|e| e.to_string())?;
        let digest = self.audio_pattern_digest();
        self.document_undo.audio_pattern.note_state(digest);
        self.mode_status = format!("Audio pattern {label}");
        Ok(true)
    }

    pub fn audio_pattern_begin_undo_group(
        &mut self,
        label: impl Into<String>,
    ) -> Result<(), String> {
        self.sync_audio_pattern_history();
        self.document_undo
            .audio_pattern
            .tracked
            .begin_group(label)
            .map_err(|e| e.to_string())
    }

    pub fn audio_pattern_commit_undo_group(&mut self) -> Result<(), String> {
        self.sync_audio_pattern_history();
        self.document_undo
            .audio_pattern
            .tracked
            .commit_group()
            .map_err(|e| e.to_string())
    }

    pub fn audio_pattern_abort_undo_group(&mut self) -> Result<(), String> {
        self.sync_audio_pattern_history();
        let res = self
            .document_undo
            .audio_pattern
            .tracked
            .abort_group(&mut self.workspace.interactive.audio)
            .map_err(|e| e.to_string());
        let digest = self.audio_pattern_digest();
        self.document_undo.audio_pattern.note_state(digest);
        res
    }

    fn undo_audio_pattern_document(&mut self) -> Result<bool, String> {
        self.sync_audio_pattern_history();
        let changed = self
            .document_undo
            .audio_pattern
            .tracked
            .try_undo(&mut self.workspace.interactive.audio)
            .map_err(|e| e.to_string())?;
        let digest = self.audio_pattern_digest();
        self.document_undo.audio_pattern.note_state(digest);
        if changed {
            self.mode_status = format!(
                "Audio pattern undo (undo={} redo={})",
                self.document_undo.audio_pattern.tracked.undo_len(),
                self.document_undo.audio_pattern.tracked.redo_len()
            );
        }
        Ok(changed)
    }

    fn redo_audio_pattern_document(&mut self) -> Result<bool, String> {
        self.sync_audio_pattern_history();
        let changed = self
            .document_undo
            .audio_pattern
            .tracked
            .try_redo(&mut self.workspace.interactive.audio)
            .map_err(|e| e.to_string())?;
        let digest = self.audio_pattern_digest();
        self.document_undo.audio_pattern.note_state(digest);
        if changed {
            self.mode_status = format!(
                "Audio pattern redo (undo={} redo={})",
                self.document_undo.audio_pattern.tracked.undo_len(),
                self.document_undo.audio_pattern.tracked.redo_len()
            );
        }
        Ok(changed)
    }
}

fn status_from_tracked<D>(
    document: DocumentKind,
    tracked: &TrackedHistory<D>,
) -> DocumentUndoStatus {
    DocumentUndoStatus {
        document,
        can_undo: tracked.can_undo(),
        can_redo: tracked.can_redo(),
        undo_len: tracked.undo_len(),
        redo_len: tracked.redo_len(),
        capacity: tracked.capacity(),
        dropped: tracked.dropped(),
        dirty: tracked.is_dirty(),
    }
}
