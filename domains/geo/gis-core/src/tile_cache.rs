//! Slippy-tile hierarchy helpers and byte-budgeted LRU tile cache.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::mem::size_of;

use crate::proj::{LonLat, TileCoord, lonlat_to_tile};
use crate::raster::DemGrid;

/// Maximum supported slippy-map zoom level (`2^30` tiles per axis).
pub const MAX_SLIPPY_ZOOM: u8 = 30;

/// Errors returned by slippy-tile helpers and [`TileCache`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TileCacheError {
    InvalidZoom { zoom: u8 },
    OutOfRangeCoord(TileCoord),
    InvalidBounds(String),
    InvalidBudget { max_bytes: usize, max_entries: usize },
    EntryTooLarge { bytes: usize, max_bytes: usize },
    CachePinnedFull,
}

impl fmt::Display for TileCacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidZoom { zoom } => {
                write!(f, "invalid zoom level {zoom} (max {MAX_SLIPPY_ZOOM})")
            }
            Self::OutOfRangeCoord(c) => {
                write!(
                    f,
                    "tile coordinate out of range: z={}, x={}, y={}",
                    c.z, c.x, c.y
                )
            }
            Self::InvalidBounds(msg) => write!(f, "invalid bounds: {msg}"),
            Self::InvalidBudget {
                max_bytes,
                max_entries,
            } => write!(
                f,
                "invalid cache budget: max_bytes={max_bytes}, max_entries={max_entries} (both must be > 0)"
            ),
            Self::EntryTooLarge { bytes, max_bytes } => {
                write!(f, "entry size {bytes} bytes exceeds cache budget {max_bytes}")
            }
            Self::CachePinnedFull => {
                write!(f, "cache cannot make room because remaining entries are pinned")
            }
        }
    }
}

impl std::error::Error for TileCacheError {}

/// Composite cache key scoping a [`TileCoord`] to a logical layer.
///
/// Ordered deterministically by `(layer_id, coord.z, coord.x, coord.y)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileKey {
    pub layer_id: u32,
    pub coord: TileCoord,
}

impl TileKey {
    fn sort_key(&self) -> (u32, u8, u32, u32) {
        (self.layer_id, self.coord.z, self.coord.x, self.coord.y)
    }
}

impl PartialOrd for TileKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TileKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.sort_key().cmp(&other.sort_key())
    }
}

/// Validates that `coord.z <= MAX_SLIPPY_ZOOM` and `coord.x, coord.y < 2^coord.z`.
pub fn validate_tile_coord(coord: TileCoord) -> Result<(), TileCacheError> {
    if coord.z > MAX_SLIPPY_ZOOM {
        return Err(TileCacheError::InvalidZoom { zoom: coord.z });
    }
    let limit = 1_u64 << coord.z;
    if u64::from(coord.x) >= limit || u64::from(coord.y) >= limit {
        return Err(TileCacheError::OutOfRangeCoord(coord));
    }
    Ok(())
}

/// Returns the parent tile at `coord.z - 1`, or `Ok(None)` at zoom 0.
pub fn tile_parent(coord: TileCoord) -> Result<Option<TileCoord>, TileCacheError> {
    validate_tile_coord(coord)?;
    if coord.z == 0 {
        return Ok(None);
    }
    Ok(Some(TileCoord {
        z: coord.z - 1,
        x: coord.x / 2,
        y: coord.y / 2,
    }))
}

/// Returns the four child tiles at `coord.z + 1` in row-major `[NW, NE, SW, SE]` order.
///
/// Fails with [`TileCacheError::InvalidZoom`] when `coord.z == MAX_SLIPPY_ZOOM`.
pub fn tile_children(coord: TileCoord) -> Result<[TileCoord; 4], TileCacheError> {
    validate_tile_coord(coord)?;
    if coord.z == MAX_SLIPPY_ZOOM {
        return Err(TileCacheError::InvalidZoom { zoom: coord.z });
    }
    let z = coord.z + 1;
    let x = coord.x * 2;
    let y = coord.y * 2;
    Ok([
        TileCoord { z, x, y },
        TileCoord { z, x: x + 1, y },
        TileCoord { z, x, y: y + 1 },
        TileCoord {
            z,
            x: x + 1,
            y: y + 1,
        },
    ])
}

/// Lists all slippy tiles at `zoom` covering the WGS84 bounding box `[sw, ne]`.
///
/// - Enforces `zoom <= MAX_SLIPPY_ZOOM`, finite coordinates, `lat in [-90, 90]`,
///   `lon in [-180, 180]`, and `sw.lat_deg <= ne.lat_deg`.
/// - Poles are clamped to Web Mercator limits via [`lonlat_to_tile`].
/// - Supports antimeridian wrap when `sw.lon_deg > ne.lon_deg`, returning the
///   deduplicated union of `[0..=x_east]` and `[x_west..=2^zoom - 1]` (or the
///   full row `[0..=2^zoom - 1]` when those spans touch or overlap).
/// - Output is deduplicated and ordered row-major (`y` ascending from north to
///   south, `x` ascending within each row).
/// - Enforces `max_tiles` using overflow-safe arithmetic before allocating.
pub fn tiles_covering_wgs84(
    sw: LonLat,
    ne: LonLat,
    zoom: u8,
    max_tiles: usize,
) -> Result<Vec<TileCoord>, TileCacheError> {
    if zoom > MAX_SLIPPY_ZOOM {
        return Err(TileCacheError::InvalidZoom { zoom });
    }
    if !sw.lon_deg.is_finite()
        || !sw.lat_deg.is_finite()
        || !ne.lon_deg.is_finite()
        || !ne.lat_deg.is_finite()
    {
        return Err(TileCacheError::InvalidBounds(
            "coordinates must be finite".to_string(),
        ));
    }
    if !(-90.0..=90.0).contains(&sw.lat_deg) || !(-90.0..=90.0).contains(&ne.lat_deg) {
        return Err(TileCacheError::InvalidBounds(
            "latitude must be within [-90, 90]".to_string(),
        ));
    }
    if !(-180.0..=180.0).contains(&sw.lon_deg) || !(-180.0..=180.0).contains(&ne.lon_deg) {
        return Err(TileCacheError::InvalidBounds(
            "longitude must be within [-180, 180]".to_string(),
        ));
    }
    if sw.lat_deg > ne.lat_deg {
        return Err(TileCacheError::InvalidBounds(
            "south-west latitude must be <= north-east latitude".to_string(),
        ));
    }

    let sw_tile = lonlat_to_tile(sw, zoom);
    let ne_tile = lonlat_to_tile(ne, zoom);

    // Web Mercator y increases southward: north edge (ne.lat) <= south edge (sw.lat).
    let y_min = ne_tile.y.min(sw_tile.y);
    let y_max = ne_tile.y.max(sw_tile.y);
    let y_count = u64::from(y_max) - u64::from(y_min) + 1;

    let max_idx = (1_u32 << zoom) - 1;
    let (x_ranges, range_count, x_count): ([(u32, u32); 2], usize, u64) =
        if sw.lon_deg <= ne.lon_deg {
            let x_min = sw_tile.x.min(ne_tile.x);
            let x_max = sw_tile.x.max(ne_tile.x);
            let count = u64::from(x_max) - u64::from(x_min) + 1;
            ([(x_min, x_max), (0, 0)], 1, count)
        } else {
            let x_west = sw_tile.x;
            let x_east = ne_tile.x;
            if u64::from(x_east) + 1 >= u64::from(x_west) {
                ([(0, max_idx), (0, 0)], 1, 1_u64 << zoom)
            } else {
                let left_count = u64::from(x_east) + 1;
                let right_count = u64::from(max_idx) - u64::from(x_west) + 1;
                ([(0, x_east), (x_west, max_idx)], 2, left_count + right_count)
            }
        };

    let total_u64 = y_count.checked_mul(x_count).ok_or_else(|| {
        TileCacheError::InvalidBounds("tile count overflows u64".to_string())
    })?;
    let max_tiles_u64 = u64::try_from(max_tiles).unwrap_or(u64::MAX);
    if total_u64 > max_tiles_u64 {
        return Err(TileCacheError::InvalidBounds(format!(
            "tile count {total_u64} exceeds max_tiles {max_tiles}"
        )));
    }
    let total = usize::try_from(total_u64).map_err(|_| {
        TileCacheError::InvalidBounds(format!("tile count {total_u64} exceeds usize::MAX"))
    })?;

    let mut out = Vec::with_capacity(total);
    for y in y_min..=y_max {
        for &(x_start, x_end) in &x_ranges[..range_count] {
            for x in x_start..=x_end {
                out.push(TileCoord { z: zoom, x, y });
            }
        }
    }
    Ok(out)
}

/// Returns `true` if tiles `a` and `b` overlap in slippy-tile space.
///
/// Aligns both tiles to `max(a.z, b.z)` using exact `u64` bit shifts over
/// half-open `[x, x + 1) x [y, y + 1)` intervals, so tiles sharing only an
/// edge or corner return `false`.
pub fn tile_bounds_intersect(a: TileCoord, b: TileCoord) -> Result<bool, TileCacheError> {
    validate_tile_coord(a)?;
    validate_tile_coord(b)?;

    let z_max = a.z.max(b.z);
    let da = z_max - a.z;
    let db = z_max - b.z;

    let ax0 = u64::from(a.x) << da;
    let ax1 = (u64::from(a.x) + 1) << da;
    let ay0 = u64::from(a.y) << da;
    let ay1 = (u64::from(a.y) + 1) << da;

    let bx0 = u64::from(b.x) << db;
    let bx1 = (u64::from(b.x) + 1) << db;
    let by0 = u64::from(b.y) << db;
    let by1 = (u64::from(b.y) + 1) << db;

    let x_overlap = ax0 < bx1 && bx0 < ax1;
    let y_overlap = ay0 < by1 && by0 < ay1;
    Ok(x_overlap && y_overlap)
}

/// Byte budget and entry count configuration for [`TileCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileCacheConfig {
    pub max_bytes: usize,
    pub max_entries: usize,
}

/// Reports the accounted byte size of a cached tile payload.
pub trait TileByteSize {
    fn byte_size(&self) -> usize;
}

impl TileByteSize for Vec<u8> {
    fn byte_size(&self) -> usize {
        self.len()
    }
}

impl TileByteSize for Box<[u8]> {
    fn byte_size(&self) -> usize {
        self.len()
    }
}

impl TileByteSize for DemGrid {
    fn byte_size(&self) -> usize {
        size_of::<Self>().saturating_add(self.data.len().saturating_mul(size_of::<f64>()))
    }
}

/// Point-in-time snapshot of [`TileCache`] usage and cumulative counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileCacheStats {
    pub entries: usize,
    pub used_bytes: usize,
    pub max_entries: usize,
    pub max_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub pins_active: usize,
}

struct CacheEntry<T> {
    value: T,
    bytes: usize,
    seq: u64,
    pin_count: u32,
}

/// Byte- and entry-budgeted LRU tile cache with refcounted pinning.
///
/// Backed by a `HashMap` for key lookup and a `BTreeSet<(u64, TileKey)>`
/// ordered by monotonic access sequence for `O(log n)` LRU maintenance.
pub struct TileCache<T> {
    config: TileCacheConfig,
    entries: HashMap<TileKey, CacheEntry<T>>,
    lru: BTreeSet<(u64, TileKey)>,
    next_seq: u64,
    used_bytes: usize,
    hits: u64,
    misses: u64,
    evictions: u64,
    pins_active: usize,
}

impl<T> TileCache<T> {
    /// Creates an empty cache with the given budget.
    ///
    /// Fails with [`TileCacheError::InvalidBudget`] if either limit is 0.
    pub fn new(config: TileCacheConfig) -> Result<Self, TileCacheError> {
        if config.max_bytes == 0 || config.max_entries == 0 {
            return Err(TileCacheError::InvalidBudget {
                max_bytes: config.max_bytes,
                max_entries: config.max_entries,
            });
        }
        Ok(Self {
            config,
            entries: HashMap::new(),
            lru: BTreeSet::new(),
            next_seq: 0,
            used_bytes: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            pins_active: 0,
        })
    }

    fn alloc_seq(&mut self) -> u64 {
        if let Some(next) = self.next_seq.checked_add(1) {
            self.next_seq = next;
            return next;
        }
        // Reindex sequence numbers only after u64::MAX operations.
        let ordered_keys: Vec<TileKey> = self.lru.iter().map(|&(_, k)| k).collect();
        self.lru.clear();
        let mut seq = 0_u64;
        for key in ordered_keys {
            seq += 1;
            if let Some(entry) = self.entries.get_mut(&key) {
                entry.seq = seq;
            }
            self.lru.insert((seq, key));
        }
        self.next_seq = seq + 1;
        self.next_seq
    }

    /// Inserts `value` using [`TileByteSize::byte_size`] as its accounted size.
    pub fn insert(
        &mut self,
        key: TileKey,
        value: T,
    ) -> Result<Vec<(TileKey, T)>, TileCacheError>
    where
        T: TileByteSize,
    {
        let bytes = value.byte_size();
        self.insert_with_size(key, value, bytes)
    }

    /// Inserts `value` with an explicit accounted `byte_size`.
    ///
    /// - Validates `key.coord` and ensures `byte_size <= max_bytes` before any mutation.
    /// - Plans eviction feasibility before mutating; returns
    ///   [`TileCacheError::CachePinnedFull`] with zero mutation if pinned entries
    ///   prevent meeting the budget.
    /// - When replacing an existing `key`, preserves its pin count, updates its
    ///   value, size, and LRU position (making it MRU), does not evict itself,
    ///   and does not count the replacement as an eviction.
    /// - Returns all other evicted unpinned entries in LRU-first eviction order
    ///   and increments `evictions` once per evicted victim.
    pub fn insert_with_size(
        &mut self,
        key: TileKey,
        value: T,
        byte_size: usize,
    ) -> Result<Vec<(TileKey, T)>, TileCacheError> {
        validate_tile_coord(key.coord)?;
        if byte_size > self.config.max_bytes {
            return Err(TileCacheError::EntryTooLarge {
                bytes: byte_size,
                max_bytes: self.config.max_bytes,
            });
        }

        let max_bytes = self.config.max_bytes as u128;
        let existing_bytes = self.entries.get(&key).map(|e| e.bytes);
        let (mut projected_entries, mut projected_bytes) = match existing_bytes {
            Some(old_bytes) => (
                self.entries.len(),
                (self.used_bytes - old_bytes) as u128 + byte_size as u128,
            ),
            None => (
                self.entries.len() + 1,
                self.used_bytes as u128 + byte_size as u128,
            ),
        };

        let mut to_evict = Vec::new();
        if projected_entries > self.config.max_entries || projected_bytes > max_bytes {
            for &(_, cand_key) in &self.lru {
                if projected_entries <= self.config.max_entries && projected_bytes <= max_bytes {
                    break;
                }
                if cand_key == key {
                    continue;
                }
                let entry = &self.entries[&cand_key];
                if entry.pin_count > 0 {
                    continue;
                }
                to_evict.push(cand_key);
                projected_entries -= 1;
                projected_bytes -= entry.bytes as u128;
            }
            if projected_entries > self.config.max_entries || projected_bytes > max_bytes {
                return Err(TileCacheError::CachePinnedFull);
            }
        }

        let mut evicted = Vec::with_capacity(to_evict.len());
        for victim_key in to_evict {
            let victim = self
                .entries
                .remove(&victim_key)
                .expect("planned eviction key must exist");
            self.lru.remove(&(victim.seq, victim_key));
            self.used_bytes -= victim.bytes;
            self.evictions += 1;
            evicted.push((victim_key, victim.value));
        }

        let seq = self.alloc_seq();
        if existing_bytes.is_some() {
            let entry = self
                .entries
                .get_mut(&key)
                .expect("existing key must remain after eviction");
            self.lru.remove(&(entry.seq, key));
            self.used_bytes = self.used_bytes - entry.bytes + byte_size;
            entry.value = value;
            entry.bytes = byte_size;
            entry.seq = seq;
            self.lru.insert((seq, key));
        } else {
            self.entries.insert(
                key,
                CacheEntry {
                    value,
                    bytes: byte_size,
                    seq,
                    pin_count: 0,
                },
            );
            self.lru.insert((seq, key));
            self.used_bytes += byte_size;
        }

        Ok(evicted)
    }

    /// Looks up `key`, updating its LRU position and hit/miss counters.
    pub fn get(&mut self, key: &TileKey) -> Option<&T> {
        if !self.entries.contains_key(key) {
            self.misses += 1;
            return None;
        }
        self.hits += 1;
        let new_seq = self.alloc_seq();
        let entry = self.entries.get_mut(key).expect("checked entry exists");
        self.lru.remove(&(entry.seq, *key));
        entry.seq = new_seq;
        self.lru.insert((new_seq, *key));
        Some(&entry.value)
    }

    /// Looks up `key` without modifying LRU order or hit/miss counters.
    pub fn peek(&self, key: &TileKey) -> Option<&T> {
        self.entries.get(key).map(|entry| &entry.value)
    }

    /// Increments the saturating pin refcount for `key`.
    ///
    /// Returns `true` if `key` exists, `false` otherwise. Updates `pins_active`
    /// when transitioning from 0 to 1.
    pub fn pin(&mut self, key: &TileKey) -> bool {
        let Some(entry) = self.entries.get_mut(key) else {
            return false;
        };
        if entry.pin_count == 0 {
            self.pins_active += 1;
        }
        entry.pin_count = entry.pin_count.saturating_add(1);
        true
    }

    /// Decrements the saturating pin refcount for `key`.
    ///
    /// Returns `true` if an active pin was decremented (`pin_count > 0`), or
    /// `false` if `key` is missing or already unpinned. Updates `pins_active`
    /// when transitioning from 1 to 0.
    pub fn unpin(&mut self, key: &TileKey) -> bool {
        let Some(entry) = self.entries.get_mut(key) else {
            return false;
        };
        if entry.pin_count == 0 {
            return false;
        }
        entry.pin_count -= 1;
        if entry.pin_count == 0 {
            self.pins_active -= 1;
        }
        true
    }

    /// Removes `key` from the cache regardless of pin state.
    ///
    /// Does not increment `evictions`.
    pub fn remove(&mut self, key: &TileKey) -> Option<T> {
        let entry = self.entries.remove(key)?;
        self.lru.remove(&(entry.seq, *key));
        self.used_bytes -= entry.bytes;
        if entry.pin_count > 0 {
            self.pins_active -= 1;
        }
        Some(entry.value)
    }

    /// Evicts all unpinned entries belonging to `layer_id` in LRU-first order.
    ///
    /// Updates `used_bytes` and increments `evictions` for each evicted entry.
    pub fn evict_layer(&mut self, layer_id: u32) -> Vec<(TileKey, T)> {
        let victims: Vec<TileKey> = self
            .lru
            .iter()
            .filter_map(|&(_, key)| {
                if key.layer_id == layer_id && self.entries[&key].pin_count == 0 {
                    Some(key)
                } else {
                    None
                }
            })
            .collect();

        let mut evicted = Vec::with_capacity(victims.len());
        for victim_key in victims {
            let entry = self
                .entries
                .remove(&victim_key)
                .expect("victim key must exist");
            self.lru.remove(&(entry.seq, victim_key));
            self.used_bytes -= entry.bytes;
            self.evictions += 1;
            evicted.push((victim_key, entry.value));
        }
        evicted
    }

    /// Removes all entries and resets live usage (`used_bytes`, `pins_active`,
    /// sequence counter). Cumulative `hits`, `misses`, and `evictions` are preserved.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.lru.clear();
        self.next_seq = 0;
        self.used_bytes = 0;
        self.pins_active = 0;
    }

    /// Returns a snapshot of current cache usage and cumulative counters.
    pub fn stats(&self) -> TileCacheStats {
        TileCacheStats {
            entries: self.entries.len(),
            used_bytes: self.used_bytes,
            max_entries: self.config.max_entries,
            max_bytes: self.config.max_bytes,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            pins_active: self.pins_active,
        }
    }

    /// Returns all cached keys ordered from most-recently-used (MRU) to
    /// least-recently-used (LRU).
    pub fn lru_order_keys(&self) -> Vec<TileKey> {
        self.lru.iter().rev().map(|&(_, key)| key).collect()
    }
}
