//! Full entity replication, 8-way smoothed navigation, and deterministic input replay (Node 4.1).
//!
//! * [`FullStateDelta`] carries spawns, kinematic updates, and despawns between two
//!   [`GameRuntime`] snapshots. [`GameRuntime::apply_full_delta`] validates the base
//!   tick and every value, then verifies the target checksum. It rolls back atomically
//!   on any failure. The `BSWDELTA1` wire codec rejects truncated, tampered,
//!   non-finite, or unknown-tag input.
//! * [`NavGrid`] gains world/cell conversion, an 8-way octile A* that never cuts
//!   corners, supercover line-of-sight, and greedy path smoothing.
//! * [`InputTape`] records a [`PlayableGame`] input sequence and replays it on another
//!   instance. Replay fails closed when the final [`playable_game_checksum`] differs.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap};

use asset_db::{AssetId, fnv1a_64};

use crate::play::PlayableGame;
use crate::win32_game::InputState;
use crate::{GameRuntime, NavGrid, RuntimeEntity};

/// Magic header of the binary [`FullStateDelta`] wire format.
pub const DELTA_MAGIC: &[u8; 9] = b"BSWDELTA1";
/// Magic first line of the text [`InputTape`] format.
pub const TAPE_MAGIC: &str = "BSWTAPE1";

const TAG_END: u8 = 0;
const TAG_SPAWN: u8 = 1;
const TAG_UPDATE: u8 = 2;
const TAG_DESPAWN: u8 = 3;

/// Cost of a cardinal step in [`NavGrid::astar_path_8way`].
pub const NAV_COST_CARDINAL: u64 = 10;
/// Cost of a diagonal step in [`NavGrid::astar_path_8way`].
pub const NAV_COST_DIAGONAL: u64 = 14;

/// Complete replication delta from a baseline runtime (`base_tick`) to a target (`tick`).
#[derive(Debug, Clone, PartialEq)]
pub struct FullStateDelta {
    pub base_tick: u64,
    pub tick: u64,
    /// Entities to create, with their full state, sorted by ID.
    pub spawns: Vec<RuntimeEntity>,
    /// `(id, pos, vel)` for entities in both snapshots whose kinematics changed, sorted by ID.
    pub updates: Vec<(u64, [f64; 3], [f64; 3])>,
    /// Entity IDs to remove, sorted ascending. Despawns apply before spawns, so one ID
    /// in both lists replaces that entity.
    pub despawns: Vec<u64>,
    /// [`GameRuntime::state_checksum`] of the target runtime.
    pub target_checksum: u64,
}

fn all_finite(v: &[f64; 3]) -> bool {
    v.iter().all(|x| x.is_finite())
}

impl FullStateDelta {
    /// Checks the delta's own consistency: finite values and no duplicate IDs.
    pub fn validate(&self) -> Result<(), String> {
        let mut spawn_ids = BTreeSet::new();
        for ent in &self.spawns {
            if !spawn_ids.insert(ent.id) {
                return Err(format!("duplicate spawn id {}", ent.id));
            }
            if !all_finite(&ent.pos) || !all_finite(&ent.vel) {
                return Err(format!("non-finite kinematics in spawn {}", ent.id));
            }
            if !ent.mass_kg.is_finite() || !ent.restitution.is_finite() {
                return Err(format!("non-finite physical value in spawn {}", ent.id));
            }
        }
        let mut despawn_ids = BTreeSet::new();
        for &id in &self.despawns {
            if !despawn_ids.insert(id) {
                return Err(format!("duplicate despawn id {id}"));
            }
        }
        let mut update_ids = BTreeSet::new();
        for (id, pos, vel) in &self.updates {
            if !update_ids.insert(*id) {
                return Err(format!("duplicate update id {id}"));
            }
            if spawn_ids.contains(id) || despawn_ids.contains(id) {
                return Err(format!("update id {id} is also spawned or despawned"));
            }
            if !all_finite(pos) || !all_finite(vel) {
                return Err(format!("non-finite kinematics in update {id}"));
            }
        }
        Ok(())
    }

    /// Encodes the delta in the `BSWDELTA1` binary format with a trailing FNV-1a-64 checksum.
    pub fn encode_bytes(&self) -> Result<Vec<u8>, String> {
        self.validate()?;
        let mut out = Vec::with_capacity(64 + self.spawns.len() * 96 + self.updates.len() * 56);
        out.extend_from_slice(DELTA_MAGIC);
        put_u64(&mut out, self.base_tick);
        put_u64(&mut out, self.tick);
        put_u64(&mut out, self.target_checksum);
        for ent in &self.spawns {
            out.push(TAG_SPAWN);
            put_u64(&mut out, ent.id);
            let name = ent.name.as_bytes();
            let len = u32::try_from(name.len()).map_err(|_| "entity name too long")?;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(name);
            put_vec3(&mut out, &ent.pos);
            put_vec3(&mut out, &ent.vel);
            put_f64(&mut out, ent.mass_kg);
            put_f64(&mut out, ent.restitution);
            match ent.asset_id {
                Some(a) => {
                    out.push(1);
                    put_u64(&mut out, a.0);
                }
                None => out.push(0),
            }
            put_u64(&mut out, ent.asset_version);
            put_u64(&mut out, ent.asset_hash);
        }
        for (id, pos, vel) in &self.updates {
            out.push(TAG_UPDATE);
            put_u64(&mut out, *id);
            put_vec3(&mut out, pos);
            put_vec3(&mut out, vel);
        }
        for &id in &self.despawns {
            out.push(TAG_DESPAWN);
            put_u64(&mut out, id);
        }
        out.push(TAG_END);
        let sum = fnv1a_64(&out);
        put_u64(&mut out, sum);
        Ok(out)
    }

    /// Decodes a `BSWDELTA1` buffer. Fails closed on a bad magic or checksum, on
    /// truncation, trailing bytes, unknown tags, non-finite values, or duplicate IDs.
    pub fn decode_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < DELTA_MAGIC.len() + 8 {
            return Err("delta truncated".into());
        }
        let (payload, trailer) = bytes.split_at(bytes.len() - 8);
        let expected = u64::from_le_bytes(trailer.try_into().map_err(|_| "bad trailer")?);
        if fnv1a_64(payload) != expected {
            return Err("delta checksum mismatch".into());
        }
        let mut rd = Reader {
            buf: payload,
            at: 0,
        };
        if rd.take(DELTA_MAGIC.len())? != DELTA_MAGIC {
            return Err("invalid delta magic".into());
        }
        let base_tick = rd.u64()?;
        let tick = rd.u64()?;
        let target_checksum = rd.u64()?;
        let mut spawns = Vec::new();
        let mut updates = Vec::new();
        let mut despawns = Vec::new();
        loop {
            match rd.u8()? {
                TAG_END => break,
                TAG_SPAWN => {
                    let id = rd.u64()?;
                    let len =
                        u32::from_le_bytes(rd.take(4)?.try_into().map_err(|_| "bad name length")?)
                            as usize;
                    let name = std::str::from_utf8(rd.take(len)?)
                        .map_err(|_| "entity name invalid utf-8")?
                        .to_string();
                    let pos = rd.vec3()?;
                    let vel = rd.vec3()?;
                    let mass_kg = rd.f64()?;
                    let restitution = rd.f64()?;
                    let asset_id = match rd.u8()? {
                        0 => None,
                        1 => Some(AssetId(rd.u64()?)),
                        other => return Err(format!("unknown asset flag {other}")),
                    };
                    let asset_version = rd.u64()?;
                    let asset_hash = rd.u64()?;
                    spawns.push(RuntimeEntity {
                        id,
                        name,
                        pos,
                        vel,
                        mass_kg,
                        restitution,
                        asset_id,
                        asset_version,
                        asset_hash,
                    });
                }
                TAG_UPDATE => {
                    let id = rd.u64()?;
                    let pos = rd.vec3()?;
                    let vel = rd.vec3()?;
                    updates.push((id, pos, vel));
                }
                TAG_DESPAWN => despawns.push(rd.u64()?),
                other => return Err(format!("unknown delta tag {other}")),
            }
        }
        if rd.at != payload.len() {
            return Err("trailing bytes after delta end tag".into());
        }
        let delta = Self {
            base_tick,
            tick,
            spawns,
            updates,
            despawns,
            target_checksum,
        };
        delta.validate()?;
        Ok(delta)
    }
}

fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_f64(out: &mut Vec<u8>, v: f64) {
    out.extend_from_slice(&v.to_bits().to_le_bytes());
}

fn put_vec3(out: &mut Vec<u8>, v: &[f64; 3]) {
    for &x in v {
        put_f64(out, x);
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(n)
            .filter(|&e| e <= self.buf.len())
            .ok_or("delta truncated")?;
        let s = &self.buf[self.at..end];
        self.at = end;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().map_err(|_| "delta truncated")?,
        ))
    }

    fn f64(&mut self) -> Result<f64, String> {
        let v = f64::from_bits(self.u64()?);
        if v.is_finite() {
            Ok(v)
        } else {
            Err("non-finite value in delta".into())
        }
    }

    fn vec3(&mut self) -> Result<[f64; 3], String> {
        Ok([self.f64()?, self.f64()?, self.f64()?])
    }
}

impl GameRuntime {
    /// Removes an entity, returning it if it existed.
    pub fn despawn_entity(&mut self, id: u64) -> Option<RuntimeEntity> {
        self.entities.remove(&id)
    }

    /// Computes the full delta that turns `baseline` into `self`.
    ///
    /// Entities only in `self` are spawned and entities only in `baseline` are
    /// despawned. An entity whose non-kinematic fields (name, mass, restitution, asset
    /// binding) changed is replaced, that is despawned and spawned again. Every list is
    /// sorted by entity ID.
    pub fn diff_full_delta(&self, baseline: &GameRuntime) -> FullStateDelta {
        let mut spawns = Vec::new();
        let mut updates = Vec::new();
        let mut despawns = Vec::new();
        for (&id, prev) in &baseline.entities {
            match self.entities.get(&id) {
                None => despawns.push(id),
                Some(cur) if !same_identity(prev, cur) => despawns.push(id),
                Some(_) => {}
            }
        }
        for (&id, cur) in &self.entities {
            match baseline.entities.get(&id) {
                Some(prev) if same_identity(prev, cur) => {
                    if !same_bits(&prev.pos, &cur.pos) || !same_bits(&prev.vel, &cur.vel) {
                        updates.push((id, cur.pos, cur.vel));
                    }
                }
                _ => spawns.push(cur.clone()),
            }
        }
        FullStateDelta {
            base_tick: baseline.tick,
            tick: self.tick,
            spawns,
            updates,
            despawns,
            target_checksum: self.state_checksum(),
        }
    }

    /// Applies a [`FullStateDelta`] atomically.
    ///
    /// Requires `self.tick == delta.base_tick`. Applies despawns, then spawns, then
    /// updates. Then sets the tick and verifies `state_checksum() == delta.target_checksum`.
    /// On any error the runtime is left exactly as it was.
    pub fn apply_full_delta(&mut self, delta: &FullStateDelta) -> Result<(), String> {
        delta.validate()?;
        if self.tick != delta.base_tick {
            return Err(format!(
                "base tick mismatch: runtime at {}, delta from {}",
                self.tick, delta.base_tick
            ));
        }
        let snapshot = (self.entities.clone(), self.tick, self.next_id);
        let result = self.apply_full_delta_unchecked(delta);
        if result.is_err() {
            (self.entities, self.tick, self.next_id) = snapshot;
        }
        result
    }

    fn apply_full_delta_unchecked(&mut self, delta: &FullStateDelta) -> Result<(), String> {
        for &id in &delta.despawns {
            if self.entities.remove(&id).is_none() {
                return Err(format!("despawn of unknown entity {id}"));
            }
        }
        let mut max_id = None;
        for ent in &delta.spawns {
            if self.entities.contains_key(&ent.id) {
                return Err(format!("spawn of existing entity {}", ent.id));
            }
            self.entities.insert(ent.id, ent.clone());
            max_id = max_id.max(Some(ent.id));
        }
        for &(id, pos, vel) in &delta.updates {
            let ent = self
                .entities
                .get_mut(&id)
                .ok_or_else(|| format!("update of unknown entity {id}"))?;
            ent.pos = pos;
            ent.vel = vel;
        }
        self.tick = delta.tick;
        if let Some(max_id) = max_id {
            self.next_id = self.next_id.max(max_id.saturating_add(1));
        }
        let actual = self.state_checksum();
        if actual != delta.target_checksum {
            return Err(format!(
                "state checksum mismatch: got {actual:016x}, expected {:016x}",
                delta.target_checksum
            ));
        }
        Ok(())
    }
}

fn same_bits(a: &[f64; 3], b: &[f64; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

fn same_identity(a: &RuntimeEntity, b: &RuntimeEntity) -> bool {
    a.name == b.name
        && a.mass_kg.to_bits() == b.mass_kg.to_bits()
        && a.restitution.to_bits() == b.restitution.to_bits()
        && a.asset_id == b.asset_id
        && a.asset_version == b.asset_version
        && a.asset_hash == b.asset_hash
}

impl NavGrid {
    fn cell_free(&self, c: usize, r: usize) -> bool {
        c < self.cols && r < self.rows && self.blocked.get(r * self.cols + c).is_some_and(|&b| !b)
    }

    fn cell_size_valid(&self) -> bool {
        self.cell_m.is_finite() && self.cell_m > 0.0
    }

    /// Maps a world-space `[x, z]` point to its grid cell `(col, row)`.
    ///
    /// The grid's origin corner is at world `(0, 0)` and it covers
    /// `[0, cols * cell_m) x [0, rows * cell_m)`. Returns `None` outside that area or for
    /// non-finite input.
    pub fn world_to_cell(&self, xz: [f64; 2]) -> Option<(usize, usize)> {
        if !self.cell_size_valid() || !xz[0].is_finite() || !xz[1].is_finite() {
            return None;
        }
        let c = (xz[0] / self.cell_m).floor();
        let r = (xz[1] / self.cell_m).floor();
        if c < 0.0 || r < 0.0 || c >= self.cols as f64 || r >= self.rows as f64 {
            return None;
        }
        Some((c as usize, r as usize))
    }

    /// Returns the world-space `[x, z]` center of a cell, or `None` if it is out of range.
    pub fn cell_to_world(&self, cell: (usize, usize)) -> Option<[f64; 2]> {
        if !self.cell_size_valid() || cell.0 >= self.cols || cell.1 >= self.rows {
            return None;
        }
        Some([
            (cell.0 as f64 + 0.5) * self.cell_m,
            (cell.1 as f64 + 0.5) * self.cell_m,
        ])
    }

    /// 8-connected A* with exact integer octile costs: 10 for a cardinal step and 14 for
    /// a diagonal step.
    ///
    /// A diagonal step needs both orthogonally adjacent cells to be free, so paths never
    /// cut corners. Ties break first on the lower heuristic, then on the lower
    /// `(row, col)`, so the result is deterministic.
    pub fn astar_path_8way(
        &self,
        start: (usize, usize),
        goal: (usize, usize),
    ) -> Option<Vec<(usize, usize)>> {
        if !self.cell_free(start.0, start.1) || !self.cell_free(goal.0, goal.1) {
            return None;
        }
        let n = self.cols.checked_mul(self.rows)?;
        let idx = |(c, r): (usize, usize)| r * self.cols + c;
        let mut g_score = vec![u64::MAX; n];
        let mut came_from = vec![usize::MAX; n];
        let mut closed = vec![false; n];
        let mut heap = BinaryHeap::new();

        g_score[idx(start)] = 0;
        let h0 = octile(start, goal);
        heap.push(Reverse((h0, h0, start.1, start.0)));

        while let Some(Reverse((_, _, r, c))) = heap.pop() {
            let cur = (c, r);
            let cur_i = idx(cur);
            if closed[cur_i] {
                continue;
            }
            closed[cur_i] = true;
            if cur == goal {
                let mut rev = vec![cur];
                let mut ci = cur_i;
                while came_from[ci] != usize::MAX {
                    ci = came_from[ci];
                    rev.push((ci % self.cols, ci / self.cols));
                }
                rev.reverse();
                return Some(rev);
            }
            let cur_g = g_score[cur_i];
            for (dc, dr) in [
                (0_isize, -1_isize),
                (-1, 0),
                (1, 0),
                (0, 1),
                (-1, -1),
                (1, -1),
                (-1, 1),
                (1, 1),
            ] {
                let nc = c as isize + dc;
                let nr = r as isize + dr;
                if nc < 0 || nr < 0 {
                    continue;
                }
                let next = (nc as usize, nr as usize);
                if !self.cell_free(next.0, next.1) {
                    continue;
                }
                let diagonal = dc != 0 && dr != 0;
                if diagonal && (!self.cell_free(next.0, r) || !self.cell_free(c, next.1)) {
                    continue;
                }
                let next_i = idx(next);
                if closed[next_i] {
                    continue;
                }
                let step = if diagonal {
                    NAV_COST_DIAGONAL
                } else {
                    NAV_COST_CARDINAL
                };
                let tent_g = cur_g.saturating_add(step);
                if tent_g < g_score[next_i] {
                    g_score[next_i] = tent_g;
                    came_from[next_i] = cur_i;
                    let h = octile(next, goal);
                    heap.push(Reverse((tent_g + h, h, next.1, next.0)));
                }
            }
        }
        None
    }

    /// Total octile cost of a path under the [`NavGrid::astar_path_8way`] metric, or `None` if
    /// two consecutive cells are not 8-adjacent.
    pub fn path_cost_8way(path: &[(usize, usize)]) -> Option<u64> {
        let mut total = 0_u64;
        for w in path.windows(2) {
            let dc = w[0].0.abs_diff(w[1].0);
            let dr = w[0].1.abs_diff(w[1].1);
            total += match (dc, dr) {
                (1, 0) | (0, 1) => NAV_COST_CARDINAL,
                (1, 1) => NAV_COST_DIAGONAL,
                _ => return None,
            };
        }
        Some(total)
    }

    /// Supercover line-of-sight between two cell centers.
    ///
    /// Every cell the segment passes through must be free. Where the segment crosses a
    /// grid corner exactly, both cells beside that corner must be free.
    pub fn has_line_of_sight(&self, a: (usize, usize), b: (usize, usize)) -> bool {
        if !self.cell_free(a.0, a.1) || !self.cell_free(b.0, b.1) {
            return false;
        }
        let (mut x, mut y) = (a.0 as i128, a.1 as i128);
        let dx = (b.0 as i128 - x).abs();
        let dy = (b.1 as i128 - y).abs();
        let sx = if b.0 as i128 > x { 1 } else { -1 };
        let sy = if b.1 as i128 > y { 1 } else { -1 };
        let free = |x: i128, y: i128| x >= 0 && y >= 0 && self.cell_free(x as usize, y as usize);
        let mut error = dx - dy;
        let mut remaining = dx + dy;
        while remaining > 0 {
            if error > 0 {
                x += sx;
                error -= 2 * dy;
                remaining -= 1;
            } else if error < 0 {
                y += sy;
                error += 2 * dx;
                remaining -= 1;
            } else {
                if !free(x + sx, y) || !free(x, y + sy) {
                    return false;
                }
                x += sx;
                y += sy;
                error += 2 * dx - 2 * dy;
                remaining -= 2;
            }
            if !free(x, y) {
                return false;
            }
        }
        true
    }

    /// Greedy line-of-sight shortcutting. From each anchor, jumps to the farthest later
    /// waypoint that it can see.
    ///
    /// Keeps the first and last cells. Each output segment passes
    /// [`NavGrid::has_line_of_sight`] whenever the input's consecutive cells do, which
    /// holds for any [`NavGrid::astar_path_8way`] result.
    pub fn smooth_path(&self, path: &[(usize, usize)]) -> Vec<(usize, usize)> {
        if path.len() <= 2 {
            return path.to_vec();
        }
        let mut out = vec![path[0]];
        let mut anchor = 0;
        while anchor < path.len() - 1 {
            let next = (anchor + 2..path.len())
                .rev()
                .find(|&j| self.has_line_of_sight(path[anchor], path[j]))
                .unwrap_or(anchor + 1);
            out.push(path[next]);
            anchor = next;
        }
        out
    }

    /// World-space path query. Maps both points to cells, runs
    /// [`NavGrid::astar_path_8way`] and [`NavGrid::smooth_path`], and returns the
    /// world-space centers of the smoothed cells.
    pub fn find_world_path(&self, start_xz: [f64; 2], goal_xz: [f64; 2]) -> Option<Vec<[f64; 2]>> {
        let start = self.world_to_cell(start_xz)?;
        let goal = self.world_to_cell(goal_xz)?;
        let path = self.astar_path_8way(start, goal)?;
        self.smooth_path(&path)
            .into_iter()
            .map(|cell| self.cell_to_world(cell))
            .collect()
    }
}

fn octile(a: (usize, usize), b: (usize, usize)) -> u64 {
    let dx = a.0.abs_diff(b.0) as u64;
    let dy = a.1.abs_diff(b.1) as u64;
    let (lo, hi) = if dx < dy { (dx, dy) } else { (dy, dx) };
    NAV_COST_CARDINAL * hi + (NAV_COST_DIAGONAL - NAV_COST_CARDINAL) * lo
}

/// Deterministic checksum of a [`PlayableGame`]'s simulation state.
///
/// Hashes the world's `state_checksum` and tick, the exact bits of each entity's
/// kinematics, the player, camera, and score fields, and the crystal, drone, and
/// campaign state. The checksum uses exact `f32`/`f64` bit patterns, so even a
/// one-ULP drift changes it.
pub fn playable_game_checksum(game: &PlayableGame) -> u64 {
    let mut b = Vec::with_capacity(512);
    let u64s = |b: &mut Vec<u8>, v: u64| b.extend_from_slice(&v.to_le_bytes());
    u64s(&mut b, game.world.state_checksum());
    u64s(&mut b, game.world.tick);
    for ent in game.world.entities.values() {
        u64s(&mut b, ent.id);
        for v in ent.pos.iter().chain(&ent.vel) {
            u64s(&mut b, v.to_bits());
        }
    }
    let f32s = |b: &mut Vec<u8>, v: &[f32]| {
        for x in v {
            b.extend_from_slice(&x.to_bits().to_le_bytes());
        }
    };
    f32s(&mut b, &game.player_pos);
    f32s(&mut b, &game.player_vel);
    f32s(&mut b, &game.cam_eye);
    f32s(
        &mut b,
        &[
            game.player_yaw,
            game.cam_yaw,
            game.cam_pitch,
            game.invuln_timer,
            game.dist_moved,
            game.elapsed_secs,
            game.run_phase,
            game.stamina,
        ],
    );
    b.push(u8::from(game.grounded));
    b.push(u8::from(game.audio_muted));
    b.extend_from_slice(&game.health.to_le_bytes());
    b.extend_from_slice(&game.combo.to_le_bytes());
    u64s(&mut b, game.player_entity_id);
    u64s(&mut b, game.campaign_index as u64);
    u64s(&mut b, game.crystals.len() as u64);
    for c in &game.crystals {
        u64s(&mut b, c.entity_id);
        b.push(u8::from(c.collected));
        f32s(&mut b, &c.pos);
    }
    u64s(&mut b, game.drones.len() as u64);
    for d in &game.drones {
        u64s(&mut b, d.entity_id);
        f32s(&mut b, &d.pos);
        f32s(&mut b, &d.vel);
        f32s(&mut b, &[d.yaw, d.dist_moved]);
        u64s(&mut b, d.wp_idx as u64);
        u64s(&mut b, d.path_cursor as u64);
        u64s(&mut b, d.steps_taken);
    }
    fnv1a_64(&b)
}

/// Deterministic, checksummed recording of a [`PlayableGame`] input sequence.
#[derive(Debug, Clone, PartialEq)]
pub struct InputTape {
    /// `game.world.tick` when recording started.
    pub seed_tick: u64,
    /// [`playable_game_checksum`] when recording started. Replay requires the same
    /// starting state.
    pub seed_checksum: u64,
    /// Fixed step passed to every [`PlayableGame::step`].
    pub dt: f32,
    pub frames: Vec<InputState>,
    /// [`playable_game_checksum`] after the last frame.
    pub expected_final_checksum: u64,
}

const INPUT_FLAG_COUNT: u32 = 12;

fn input_flags(i: &InputState) -> u16 {
    [
        i.forward,
        i.backward,
        i.left,
        i.right,
        i.sprint,
        i.jump,
        i.cam_left,
        i.cam_right,
        i.reset_pressed,
        i.next_level_pressed,
        i.mute_toggled,
        i.close_requested,
    ]
    .iter()
    .enumerate()
    .fold(0, |acc, (bit, &on)| acc | (u16::from(on) << bit))
}

fn input_from_flags(flags: u16, mouse_dx: f32, mouse_dy: f32) -> Result<InputState, String> {
    if flags >> INPUT_FLAG_COUNT != 0 {
        return Err(format!("unknown input flag bits {flags:04x}"));
    }
    let on = |bit: u32| flags & (1 << bit) != 0;
    Ok(InputState {
        forward: on(0),
        backward: on(1),
        left: on(2),
        right: on(3),
        sprint: on(4),
        jump: on(5),
        cam_left: on(6),
        cam_right: on(7),
        reset_pressed: on(8),
        next_level_pressed: on(9),
        mute_toggled: on(10),
        close_requested: on(11),
        mouse_dx,
        mouse_dy,
    })
}

fn check_tape_inputs(dt: f32, frames: &[InputState]) -> Result<(), String> {
    if !dt.is_finite() || dt <= 0.0 {
        return Err(format!("tape dt must be finite and positive, got {dt}"));
    }
    if let Some(i) = frames
        .iter()
        .position(|f| !f.mouse_dx.is_finite() || !f.mouse_dy.is_finite())
    {
        return Err(format!("non-finite mouse delta in tape frame {i}"));
    }
    Ok(())
}

impl InputTape {
    /// Steps `game` with each frame at fixed `dt` and records the start and end checksums.
    pub fn record(
        game: &mut PlayableGame,
        dt: f32,
        frames: Vec<InputState>,
    ) -> Result<Self, String> {
        check_tape_inputs(dt, &frames)?;
        let seed_tick = game.world.tick;
        let seed_checksum = playable_game_checksum(game);
        for frame in &frames {
            game.step(frame, dt);
        }
        Ok(Self {
            seed_tick,
            seed_checksum,
            dt,
            frames,
            expected_final_checksum: playable_game_checksum(game),
        })
    }

    /// Replays the tape on `game` and returns the final checksum.
    ///
    /// Fails closed if the starting tick or checksum differs from the recording, or if
    /// the final checksum does not match `expected_final_checksum`.
    pub fn verify_on_game(&self, game: &mut PlayableGame) -> Result<u64, String> {
        check_tape_inputs(self.dt, &self.frames)?;
        if game.world.tick != self.seed_tick {
            return Err(format!(
                "replay seed tick mismatch: game at {}, tape from {}",
                game.world.tick, self.seed_tick
            ));
        }
        let start = playable_game_checksum(game);
        if start != self.seed_checksum {
            return Err(format!(
                "replay seed state mismatch: got {start:016x}, expected {:016x}",
                self.seed_checksum
            ));
        }
        for frame in &self.frames {
            game.step(frame, self.dt);
        }
        let actual = playable_game_checksum(game);
        if actual != self.expected_final_checksum {
            return Err(format!(
                "replay desync: final checksum {actual:016x}, expected {:016x}",
                self.expected_final_checksum
            ));
        }
        Ok(actual)
    }

    /// Encodes the tape as `BSWTAPE1` text with a trailing FNV-1a-64 `sum=` line. Floats
    /// are stored as exact bit patterns.
    pub fn encode_text(&self) -> Result<String, String> {
        check_tape_inputs(self.dt, &self.frames)?;
        let mut s = format!(
            "{TAPE_MAGIC}\nseed_tick={}\nseed_sum={:016x}\ndt={:08x}\nframes={}\n",
            self.seed_tick,
            self.seed_checksum,
            self.dt.to_bits(),
            self.frames.len()
        );
        for f in &self.frames {
            s.push_str(&format!(
                "f={:04x},{:08x},{:08x}\n",
                input_flags(f),
                f.mouse_dx.to_bits(),
                f.mouse_dy.to_bits()
            ));
        }
        s.push_str(&format!("final={:016x}\n", self.expected_final_checksum));
        let sum = fnv1a_64(s.as_bytes());
        s.push_str(&format!("sum={sum:016x}\n"));
        Ok(s)
    }

    /// Decodes `BSWTAPE1` text. Fails closed on a checksum mismatch, bad magic, malformed
    /// or out-of-order lines, a frame count mismatch, unknown flag bits, or non-finite floats.
    pub fn decode_text(text: &str) -> Result<Self, String> {
        let body = text
            .strip_suffix('\n')
            .ok_or("tape missing final newline")?;
        let sum_at = body.rfind('\n').ok_or("tape truncated")? + 1;
        let (payload, trailer) = body.split_at(sum_at);
        let expected = trailer
            .strip_prefix("sum=")
            .filter(|h| h.len() == 16)
            .and_then(|h| u64::from_str_radix(h, 16).ok())
            .ok_or("malformed tape checksum line")?;
        if fnv1a_64(payload.as_bytes()) != expected {
            return Err("tape checksum mismatch".into());
        }

        let mut lines = payload.lines();
        if lines.next() != Some(TAPE_MAGIC) {
            return Err("invalid tape magic".into());
        }
        let mut field = |key: &str| -> Result<&str, String> {
            lines
                .next()
                .and_then(|l| l.strip_prefix(key))
                .ok_or_else(|| format!("missing tape field {key}"))
        };
        let seed_tick: u64 = field("seed_tick=")?.parse().map_err(|_| "bad seed_tick")?;
        let seed_checksum = parse_hex_u64(field("seed_sum=")?)?;
        let dt = f32::from_bits(parse_hex_u32(field("dt=")?)?);
        let count: usize = field("frames=")?.parse().map_err(|_| "bad frame count")?;
        let mut frames = Vec::with_capacity(count.min(1 << 20));
        for _ in 0..count {
            let v = field("f=")?;
            let parts: Vec<&str> = v.split(',').collect();
            let [flags, dx, dy] = parts.as_slice() else {
                return Err("malformed tape frame".into());
            };
            if flags.len() != 4 {
                return Err("malformed tape frame flags".into());
            }
            let flags = u16::from_str_radix(flags, 16).map_err(|_| "bad frame flags")?;
            let dx = f32::from_bits(parse_hex_u32(dx)?);
            let dy = f32::from_bits(parse_hex_u32(dy)?);
            frames.push(input_from_flags(flags, dx, dy)?);
        }
        let expected_final_checksum = parse_hex_u64(field("final=")?)?;
        if lines.next().is_some() {
            return Err("unexpected trailing tape lines".into());
        }
        check_tape_inputs(dt, &frames)?;
        Ok(Self {
            seed_tick,
            seed_checksum,
            dt,
            frames,
            expected_final_checksum,
        })
    }
}

fn parse_hex_u64(s: &str) -> Result<u64, String> {
    if s.len() != 16 {
        return Err(format!("bad 64-bit hex field {s:?}"));
    }
    u64::from_str_radix(s, 16).map_err(|_| format!("bad 64-bit hex field {s:?}"))
}

fn parse_hex_u32(s: &str) -> Result<u32, String> {
    if s.len() != 8 {
        return Err(format!("bad 32-bit hex field {s:?}"));
    }
    u32::from_str_radix(s, 16).map_err(|_| format!("bad 32-bit hex field {s:?}"))
}
