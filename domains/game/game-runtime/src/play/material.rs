//! Image Studio's hero/base_color slot. This lives separately from the runner mesh
//! and its ECS subscription, which belong to the game rather than the host.
use super::PlayableGame;
use asset_db::{AssetId, AssetKind, AssetRevision, SubscriberId};
use live_link::LiveDocument;
use std::sync::Arc;

const SOURCE: &str = "textures://hero/painted_albedo.png";
const SUBSCRIBER: &str = "game-runtime/hero/base_color";
pub(super) const ARMOR: [f32; 3] = [0.18, 0.52, 0.94];

/// One immutable render request. Retaining this token does not keep it current.
#[derive(Debug)]
pub struct RunnerMaterial {
    generation: u64,
    revision: AssetRevision,
    rgba: Arc<Vec<u8>>,
    width: usize,
    height: usize,
}

impl RunnerMaterial {
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn revision(&self) -> &AssetRevision {
        &self.revision
    }

    fn new(generation: u64, revision: AssetRevision, rgba: Arc<Vec<u8>>) -> Result<Self, String> {
        let meta = &revision.metadata;
        // The canonical Studio slot implies these conventions even for sources
        // predating explicit color metadata. Never infer encoding from ".png".
        for (key, expected) in [
            ("color_space", "srgb"),
            ("color", "srgb"),
            ("alpha", "straight"),
            ("alpha_mode", "straight"),
            ("origin", "top-left"),
            ("encoding", "rgba8"),
        ] {
            if meta
                .get(key)
                .is_some_and(|v| !v.eq_ignore_ascii_case(expected))
            {
                return Err(format!("unsupported hero texture {key}"));
            }
        }
        let dimension = |key: &str| {
            meta.get(key)
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("invalid hero texture {key}"))
        };
        let width = dimension("width")?;
        let height = dimension("height")?;
        if revision.kind != AssetKind::Texture
            || revision.format() != Some("rgba8")
            || width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(rgba.len())
        {
            return Err("expected tightly packed RGBA8 hero texture".into());
        }
        Ok(Self {
            generation,
            revision,
            rgba,
            width,
            height,
        })
    }

    // Nearest texel, top-left origin. Composite straight alpha over the original
    // opaque armor. Apply lighting in linear space and return display RGB.
    pub(super) fn shade(&self, u: f32, v: f32, light: f32) -> [f32; 3] {
        let x = ((u * self.width as f32) as usize).min(self.width - 1);
        let y = ((v * self.height as f32) as usize).min(self.height - 1);
        let pixel = &self.rgba[4 * (y * self.width + x)..];
        static LINEAR: std::sync::LazyLock<[f32; 256]> =
            std::sync::LazyLock::new(|| std::array::from_fn(|i| linear(i as f32 / 255.)));
        let alpha = f32::from(pixel[3]) / 255.0;
        std::array::from_fn(|i| {
            let base = ARMOR[i] * light;
            let painted = LINEAR[pixel[i] as usize] * light;
            let value = painted * alpha + linear(base) * (1.0 - alpha);
            if value <= 0.0031308 {
                value * 12.92
            } else {
                1.055 * value.powf(1.0 / 2.4) - 0.055
            }
        })
    }
}

fn linear(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

#[derive(Default)]
pub(super) struct RunnerSlot {
    generation: u64,
    source: Option<(AssetId, u64)>,
    subscriber: Option<SubscriberId>,
    latest: Option<Arc<RunnerMaterial>>,
}

impl PlayableGame {
    /// Call before each host draw. Supply a monotonically increasing generation
    /// on document replacement, reload or explicit rebinding after URI recreation.
    /// Unchanged requests share one immutable texture and revision.
    pub fn prepare_runner_material(
        &mut self,
        doc: &mut LiveDocument,
        generation: u64,
    ) -> Result<Arc<RunnerMaterial>, String> {
        let slot = &mut self.runner_slot;
        if generation < slot.generation {
            return Err("stale hero document generation".into());
        }
        if generation > slot.generation {
            *slot = RunnerSlot {
                generation,
                ..Default::default()
            };
        }
        // AssetDb subscriptions are permanent. Share one notification queue per
        // document across runner views. Always check the record too, since
        // another view may have drained a wakeup or the store may be new.
        let db = &mut doc.db;
        let mut sid = slot
            .subscriber
            .filter(|&id| db.subscriber_name(id) == Some(SUBSCRIBER))
            .unwrap_or(SubscriberId(0));
        while let Some(name) = db.subscriber_name(sid) {
            if name == SUBSCRIBER {
                break;
            }
            sid.0 += 1;
        }
        if db.subscriber_name(sid).is_none() {
            sid = db.subscribe(SUBSCRIBER, Some(AssetKind::Texture));
        }
        slot.subscriber = Some(sid);
        let invalidated = db.drain_events(sid).iter().any(|event| event.uri == SOURCE);
        let Some(record) = db.get_by_uri(SOURCE) else {
            slot.latest = None;
            return Err("missing hero texture".into());
        };
        let (id, version) = slot.source.get_or_insert((record.id, record.version));
        if *id != record.id {
            return Err("hero texture identity changed, rebind the document".into());
        }
        if record.version < *version {
            return Err("stale hero texture version".into());
        }
        // Even an invalid newer source supersedes the previous request.
        *version = record.version;
        if let Some(latest) = &slot.latest
            && !invalidated
            && record.version == latest.revision.version
            && Arc::ptr_eq(&record.payload, &latest.rgba)
            && record.metadata == latest.revision.metadata
            && record.kind == latest.revision.kind
            && db.dependencies(record.id).is_empty()
        {
            return Ok(latest.clone());
        }
        let revision = db.source_revision(record.id).map_err(|e| e.to_string())?;
        if let Some(latest) = &slot.latest {
            if revision == latest.revision {
                return Ok(latest.clone());
            }
            if revision.version == latest.revision.version {
                return Err("conflicting hero texture revision".into());
            }
        }
        let material = Arc::new(RunnerMaterial::new(
            generation,
            revision,
            record.payload.clone(),
        )?);
        slot.latest = Some(material.clone());
        Ok(material)
    }

    /// Submit a potentially delayed request. A newer edit or load invalidates
    /// the old token even if the numeric IDs and payload happen to match.
    pub fn render_prepared(
        &mut self,
        doc: &mut LiveDocument,
        generation: u64,
        request: &Arc<RunnerMaterial>,
        buf: &mut [u8],
        w: usize,
        h: usize,
    ) -> Result<(), String> {
        let current = self.prepare_runner_material(doc, generation)?;
        if !Arc::ptr_eq(&current, request) {
            return Err("stale hero material request".into());
        }
        self.draw_material(buf, w, h, &current, true)
    }

    /// Draw the active document's current hero material and return the exact
    /// submitted revision. On error the caller's BGRA8 buffer remains untouched.
    pub fn render_with_document(
        &mut self,
        doc: &mut LiveDocument,
        generation: u64,
        buf: &mut [u8],
        w: usize,
        h: usize,
    ) -> Result<Arc<RunnerMaterial>, String> {
        let material = self.prepare_runner_material(doc, generation)?;
        self.draw_material(buf, w, h, &material, true)?;
        Ok(material)
    }

    /// Render the same scene and live material for an embedded preview. The
    /// host supplies its own controls instead of the standalone game's HUD.
    pub fn render_preview_with_document(
        &mut self,
        doc: &mut LiveDocument,
        generation: u64,
        buf: &mut [u8],
        w: usize,
        h: usize,
    ) -> Result<Arc<RunnerMaterial>, String> {
        let material = self.prepare_runner_material(doc, generation)?;
        self.draw_material(buf, w, h, &material, false)?;
        Ok(material)
    }

    fn draw_material(
        &mut self,
        buf: &mut [u8],
        w: usize,
        h: usize,
        material: &RunnerMaterial,
        show_hud: bool,
    ) -> Result<(), String> {
        if w.checked_mul(h)
            .and_then(|n| n.checked_mul(4))
            .is_none_or(|n| n == 0 || n > buf.len())
        {
            return Err("invalid BGRA8 runner frame dimensions".into());
        }
        self.render_scene(buf, w, h, Some(material), show_hud);
        Ok(())
    }
}
