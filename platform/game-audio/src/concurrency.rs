//! Bounded concurrency groups limiting simultaneous instances of a sound category with
//! explicit eviction rules (zero heap allocations on the real-time audio thread).

/// Maximum number of distinct concurrency groups supported simultaneously (`0..64`).
pub const MAX_CONCURRENCY_GROUPS: usize = 64;

/// Identifier for a bounded concurrency group (`0..MAX_CONCURRENCY_GROUPS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConcurrencyGroupId(pub u16);

impl ConcurrencyGroupId {
    #[inline]
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Resolution rule applied when a concurrency group is already at `max_instances`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConcurrencyRule {
    /// Reject the incoming sound (`AudioEvent::VoiceRejected`).
    RejectNew,
    /// Evict the oldest playing voice in the group.
    #[default]
    StopOldest,
    /// Evict the quietest playing voice in the group (or reject the incoming sound if it is quieter
    /// than every voice currently in the group).
    StopQuietest,
    /// Evict the voice farthest from the listener in the group (or reject the incoming sound if it
    /// is farther than every voice currently in the group).
    StopFarthest,
    /// Evict the lowest-priority voice in the group, tie-breaking by quietest (or reject the
    /// incoming sound if its priority is strictly lower than every voice in the group).
    StopLowestPriority,
}

/// Configuration for one concurrency group.
///
/// # Stopping voices policy
/// Voices that have already begun stopping (`StopVoice` / `StopAll` fade-out) do **not** count
/// toward `max_instances` and are **not** selected as concurrency eviction victims: a long
/// fade-out will never block a new sound under [`ConcurrencyRule::RejectNew`], nor cause
/// [`ConcurrencyRule::StopOldest`] to pick a voice that is already leaving. Total simultaneous
/// fading voices remain bounded by [`crate::MixerConfig::max_voices`], and real-voice stealing
/// still reclaims stopping voices first when all real slots are full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConcurrencyGroupConfig {
    /// Maximum simultaneous voices allowed in this group (`0` rejects all plays).
    pub max_instances: u16,
    /// Rule deciding which voice gives way when the group is full.
    pub rule: ConcurrencyRule,
}

impl ConcurrencyGroupConfig {
    #[must_use]
    pub const fn new(max_instances: u16, rule: ConcurrencyRule) -> Self {
        Self {
            max_instances,
            rule,
        }
    }
}

/// Pre-allocated fixed-size concurrency group registry owned by the real-time mixer.
#[derive(Debug, Clone)]
pub(crate) struct ConcurrencyTable {
    groups: [Option<ConcurrencyGroupConfig>; MAX_CONCURRENCY_GROUPS],
}

impl Default for ConcurrencyTable {
    fn default() -> Self {
        Self {
            groups: [None; MAX_CONCURRENCY_GROUPS],
        }
    }
}

impl ConcurrencyTable {
    pub fn set(&mut self, id: ConcurrencyGroupId, cfg: ConcurrencyGroupConfig) {
        if let Some(slot) = self.groups.get_mut(id.index()) {
            *slot = Some(cfg);
        }
    }

    pub fn clear(&mut self, id: ConcurrencyGroupId) {
        if let Some(slot) = self.groups.get_mut(id.index()) {
            *slot = None;
        }
    }

    #[inline]
    pub fn get(&self, id: ConcurrencyGroupId) -> Option<ConcurrencyGroupConfig> {
        self.groups.get(id.index()).copied().flatten()
    }
}
