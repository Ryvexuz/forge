//! Fixed-timestep game runtime, A* navgrid, delta replication, and portable bundle packager (Node 4.1).

pub mod audio_fx;
pub mod manifest;
pub mod physics;
pub mod play;
pub mod replication;
pub mod win32_game;
pub mod world;

#[cfg(target_os = "linux")]
pub use audio_device::backend::Playback as GameAudioOut;
#[cfg(not(target_os = "linux"))]
pub use live_link::audio_out::WinmmAudioOut as GameAudioOut;

pub use audio_fx::{GameAudioEngine, GameAudioKind, SpatialAudioEvent};
pub use replication::{FullStateDelta, InputTape, playable_game_checksum};

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};

use asset_db::{AssetId, SubscriberId, fnv1a_64};
use live_link::LiveDocument;

#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeEntity {
    pub id: u64,
    pub name: String,
    pub pos: [f64; 3],
    pub vel: [f64; 3],
    pub mass_kg: f64,
    pub restitution: f64,
    pub asset_id: Option<AssetId>,
    pub asset_version: u64,
    pub asset_hash: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NavGrid {
    pub cols: usize,
    pub rows: usize,
    pub cell_m: f64,
    pub blocked: Vec<bool>,
}

#[derive(Copy, Clone, Eq, PartialEq)]
struct OpenNode {
    f_cost: u64,
    pos: (usize, usize),
}

impl Ord for OpenNode {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .f_cost
            .cmp(&self.f_cost)
            .then_with(|| self.pos.cmp(&other.pos))
    }
}

impl PartialOrd for OpenNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl NavGrid {
    pub fn new(cols: usize, rows: usize, cell_m: f64) -> Self {
        Self {
            cols,
            rows,
            cell_m,
            blocked: vec![false; cols * rows],
        }
    }

    pub fn set_blocked(&mut self, c: usize, r: usize, val: bool) {
        if c < self.cols && r < self.rows {
            self.blocked[r * self.cols + c] = val;
        }
    }

    pub fn is_blocked(&self, c: usize, r: usize) -> bool {
        if c >= self.cols || r >= self.rows {
            return true;
        }
        self.blocked[r * self.cols + c]
    }

    pub fn astar_path(
        &self,
        start: (usize, usize),
        goal: (usize, usize),
    ) -> Option<Vec<(usize, usize)>> {
        if self.is_blocked(start.0, start.1) || self.is_blocked(goal.0, goal.1) {
            return None;
        }
        let n = self.cols * self.rows;
        let idx = |(c, r): (usize, usize)| r * self.cols + c;
        let mut g_score = vec![u64::MAX; n];
        let mut came_from = vec![usize::MAX; n];
        let mut heap = BinaryHeap::new();

        let s_idx = idx(start);
        g_score[s_idx] = 0;
        heap.push(OpenNode {
            f_cost: manhattan(start, goal),
            pos: start,
        });

        while let Some(OpenNode { pos: cur, .. }) = heap.pop() {
            if cur == goal {
                let mut rev = vec![cur];
                let mut ci = idx(cur);
                while came_from[ci] != usize::MAX {
                    ci = came_from[ci];
                    rev.push((ci % self.cols, ci / self.cols));
                }
                rev.reverse();
                return Some(rev);
            }

            let cur_i = idx(cur);
            let cur_g = g_score[cur_i];
            for (dc, dr) in [(-1_isize, 0), (1, 0), (0, -1), (0, 1)] {
                let nc = cur.0 as isize + dc;
                let nr = cur.1 as isize + dr;
                if nc < 0 || nr < 0 {
                    continue;
                }
                let next = (nc as usize, nr as usize);
                if self.is_blocked(next.0, next.1) {
                    continue;
                }
                let next_i = idx(next);
                let tent_g = cur_g.saturating_add(1);
                if tent_g < g_score[next_i] {
                    g_score[next_i] = tent_g;
                    came_from[next_i] = cur_i;
                    heap.push(OpenNode {
                        f_cost: tent_g + manhattan(next, goal),
                        pos: next,
                    });
                }
            }
        }
        None
    }
}

fn manhattan(a: (usize, usize), b: (usize, usize)) -> u64 {
    (a.0.abs_diff(b.0) + a.1.abs_diff(b.1)) as u64
}

#[derive(Debug, Clone, PartialEq)]
pub struct StateDelta {
    pub tick: u64,
    pub updates: Vec<(u64, [f64; 3], [f64; 3])>,
}

#[derive(Debug, Clone)]
pub struct GameRuntime {
    pub tick: u64,
    pub gravity_mps2: f64,
    pub entities: BTreeMap<u64, RuntimeEntity>,
    pub nav: NavGrid,
    next_id: u64,
    asset_sub: Option<SubscriberId>,
}

impl Default for GameRuntime {
    fn default() -> Self {
        Self::new(NavGrid::new(16, 16, 1.0))
    }
}

impl GameRuntime {
    pub fn new(nav: NavGrid) -> Self {
        Self {
            tick: 0,
            gravity_mps2: -9.81,
            entities: BTreeMap::new(),
            nav,
            next_id: 1,
            asset_sub: None,
        }
    }

    pub fn bind_live_document(&mut self, doc: &mut LiveDocument, label: &str) {
        self.asset_sub = Some(doc.subscribe(label, None));
    }

    pub fn spawn_entity(
        &mut self,
        name: impl Into<String>,
        pos: [f64; 3],
        vel: [f64; 3],
        mass_kg: f64,
        restitution: f64,
        asset_id: Option<AssetId>,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.entities.insert(
            id,
            RuntimeEntity {
                id,
                name: name.into(),
                pos,
                vel,
                mass_kg: mass_kg.max(0.001),
                restitution: restitution.clamp(0.0, 1.0),
                asset_id,
                asset_version: 1,
                asset_hash: 0,
            },
        );
        id
    }

    pub fn spawn_from_live_link(
        &mut self,
        doc: &LiveDocument,
        part_id: &str,
        entity_name: &str,
        pos: [f64; 3],
    ) -> Result<u64, String> {
        let body = doc.spawn_game_body(part_id).map_err(|e| e.to_string())?;
        let eid = self.spawn_entity(
            entity_name,
            pos,
            [0.0, 0.0, 0.0],
            body.mass_kg,
            body.restitution_coeff,
            Some(body.source_asset),
        );
        if let Some(rec) = doc.db.get(body.source_asset)
            && let Some(ent) = self.entities.get_mut(&eid)
        {
            // The generic entity constructor clamps arbitrary input. A verified
            // physical part can legitimately weigh less than one gram.
            ent.mass_kg = body.mass_kg;
            ent.asset_version = rec.version;
            ent.asset_hash = rec.content_hash;
        }
        Ok(eid)
    }

    pub fn sync_live_assets(&mut self, doc: &mut LiveDocument) -> usize {
        if doc.in_transaction() {
            return 0;
        }
        let Some(sub) = self.asset_sub else {
            return 0;
        };
        let events = doc.db.drain_events(sub);
        let mut updated = 0;
        for ev in events {
            // Never attach a newer revision label to an older mass or bounce.
            // Only the current, verified CAD record can supply all three.
            let physical = if let Some(part) = ev.uri.strip_prefix("live://cad/") {
                let Ok(body) = doc.spawn_game_body(part) else {
                    continue;
                };
                if body.source_asset != ev.id
                    || !doc.db.get(ev.id).is_some_and(|rec| {
                        rec.version == ev.version && rec.content_hash == ev.content_hash
                    })
                {
                    continue;
                }
                Some(body)
            } else {
                None
            };
            for ent in self.entities.values_mut() {
                if ent.asset_id == Some(ev.id) {
                    if let Some(body) = &physical {
                        ent.mass_kg = body.mass_kg;
                        ent.restitution = body.restitution_coeff;
                    }
                    ent.asset_version = ev.version;
                    ent.asset_hash = ev.content_hash;
                    updated += 1;
                }
            }
        }
        updated
    }

    pub fn step_fixed(&mut self, dt: f64) {
        self.step_except(dt, None);
    }

    // The host's solver already integrated its entity, including ground contact.
    fn step_except(&mut self, dt: f64, solved: Option<u64>) {
        self.tick += 1;
        for ent in self.entities.values_mut() {
            if Some(ent.id) != solved && ent.mass_kg < 1.0e6 {
                ent.vel[1] += self.gravity_mps2 * dt;
                for axis in 0..3 {
                    ent.pos[axis] += ent.vel[axis] * dt;
                }
                if ent.pos[1] < 0.0 {
                    ent.pos[1] = 0.0;
                    if ent.vel[1] < 0.0 {
                        ent.vel[1] = -ent.vel[1] * ent.restitution;
                    }
                }
            }
        }
    }

    pub fn diff_delta(&self, baseline: &GameRuntime) -> StateDelta {
        let mut updates = Vec::new();
        for (&id, ent) in &self.entities {
            let changed = match baseline.entities.get(&id) {
                None => true,
                Some(prev) => prev.pos != ent.pos || prev.vel != ent.vel,
            };
            if changed {
                updates.push((id, ent.pos, ent.vel));
            }
        }
        StateDelta {
            tick: self.tick,
            updates,
        }
    }

    pub fn apply_delta(&mut self, delta: &StateDelta) {
        self.tick = delta.tick;
        for &(id, pos, vel) in &delta.updates {
            if let Some(ent) = self.entities.get_mut(&id) {
                ent.pos = pos;
                ent.vel = vel;
            }
        }
    }

    /// Packs a self-contained checksummed text/binary portable build artifact (`BSWGAME1`).
    pub fn pack_portable_bundle(&self) -> Vec<u8> {
        let mut body = format!(
            "BSWGAME1\ntick={}\ngrav={:.9}\nnav={},{},{:.6}\n",
            self.tick, self.gravity_mps2, self.nav.cols, self.nav.rows, self.nav.cell_m
        );
        let blocked_bits: String = self
            .nav
            .blocked
            .iter()
            .map(|&b| if b { '1' } else { '0' })
            .collect();
        body.push_str(&format!("blocked={blocked_bits}\n"));
        for ent in self.entities.values() {
            body.push_str(&format!(
                "ent={}|{}|{:.9},{:.9},{:.9}|{:.9},{:.9},{:.9}|{:.9}|{:.9}|{}|{}|{}\n",
                ent.id,
                ent.name,
                ent.pos[0],
                ent.pos[1],
                ent.pos[2],
                ent.vel[0],
                ent.vel[1],
                ent.vel[2],
                ent.mass_kg,
                ent.restitution,
                ent.asset_id.map_or(0, |a| a.0),
                ent.asset_version,
                ent.asset_hash
            ));
        }
        let sum = fnv1a_64(body.as_bytes());
        body.push_str(&format!("sha={sum:016x}\n"));
        body.into_bytes()
    }

    pub fn unpack_portable_bundle(bytes: &[u8]) -> Result<Self, String> {
        let text = std::str::from_utf8(bytes).map_err(|_| "bundle invalid utf-8")?;
        let sha_pos = text.rfind("sha=").ok_or("missing bundle checksum trailer")?;
        let payload = &text[..sha_pos];
        let trailer = text[sha_pos..].trim();
        let expected_hex = trailer
            .strip_prefix("sha=")
            .ok_or("malformed sha line")?;
        let expected_sum =
            u64::from_str_radix(expected_hex, 16).map_err(|_| "bad hex checksum")?;
        let actual_sum = fnv1a_64(payload.as_bytes());
        if actual_sum != expected_sum {
            return Err("bundle checksum mismatch".into());
        }

        let mut lines = payload.lines();
        if lines.next() != Some("BSWGAME1") {
            return Err("invalid bundle magic".into());
        }
        let mut tick = 0_u64;
        let mut gravity = -9.81_f64;
        let mut nav = NavGrid::new(1, 1, 1.0);
        let mut entities = BTreeMap::new();
        let mut max_id = 0_u64;

        for line in lines {
            if let Some(v) = line.strip_prefix("tick=") {
                tick = v.parse().map_err(|_| "bad tick")?;
            } else if let Some(v) = line.strip_prefix("grav=") {
                gravity = v.parse().map_err(|_| "bad gravity")?;
            } else if let Some(v) = line.strip_prefix("nav=") {
                let p: Vec<&str> = v.split(',').collect();
                if p.len() != 3 {
                    return Err("bad nav line".into());
                }
                let cols: usize = p[0].parse().map_err(|_| "bad cols")?;
                let rows: usize = p[1].parse().map_err(|_| "bad rows")?;
                let cell: f64 = p[2].parse().map_err(|_| "bad cell")?;
                nav = NavGrid::new(cols, rows, cell);
            } else if let Some(v) = line.strip_prefix("blocked=") {
                nav.blocked = v.chars().map(|c| c == '1').collect();
            } else if let Some(v) = line.strip_prefix("ent=") {
                let f: Vec<&str> = v.split('|').collect();
                if f.len() != 9 {
                    return Err("bad ent line".into());
                }
                let id: u64 = f[0].parse().map_err(|_| "bad id")?;
                max_id = max_id.max(id);
                let name = f[1].to_string();
                let pos = parse_vec3(f[2])?;
                let vel = parse_vec3(f[3])?;
                let mass_kg: f64 = f[4].parse().map_err(|_| "bad mass")?;
                let restitution: f64 = f[5].parse().map_err(|_| "bad rest")?;
                let aid_raw: u64 = f[6].parse().map_err(|_| "bad aid")?;
                let ver: u64 = f[7].parse().map_err(|_| "bad ver")?;
                let hash: u64 = f[8].parse().map_err(|_| "bad hash")?;
                entities.insert(
                    id,
                    RuntimeEntity {
                        id,
                        name,
                        pos,
                        vel,
                        mass_kg,
                        restitution,
                        asset_id: if aid_raw == 0 {
                            None
                        } else {
                            Some(AssetId(aid_raw))
                        },
                        asset_version: ver,
                        asset_hash: hash,
                    },
                );
            }
        }

        Ok(Self {
            tick,
            gravity_mps2: gravity,
            entities,
            nav,
            next_id: max_id + 1,
            asset_sub: None,
        })
    }

    pub fn state_checksum(&self) -> u64 {
        let mut s = format!("t={};", self.tick);
        for ent in self.entities.values() {
            s.push_str(&format!(
                "{}:{:.6},{:.6},{:.6};",
                ent.id, ent.pos[0], ent.pos[1], ent.pos[2]
            ));
        }
        fnv1a_64(s.as_bytes())
    }
}

fn parse_vec3(s: &str) -> Result<[f64; 3], String> {
    let p: Vec<&str> = s.split(',').collect();
    if p.len() != 3 {
        return Err("bad vec3".into());
    }
    Ok([
        p[0].parse().map_err(|_| "bad x")?,
        p[1].parse().map_err(|_| "bad y")?,
        p[2].parse().map_err(|_| "bad z")?,
    ])
}
