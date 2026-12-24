use std::collections::BTreeMap;

use asset_db::{AssetDb, AssetId, AssetKind, AssetRevision};
use mediaio::export_rgba_png_bytes;

use super::{
    DccPreview, EXPORTED_PNG, MESH, PAINT_PALETTE, PREVIEW, PaintLayer, TexturePaintCanvas,
    default_dcc_stage_mesh_descriptor_bytes,
};
use crate::session::SOURCE;

fn validate_rgba(width: usize, height: usize, bytes: usize) -> Result<(), String> {
    if (width, height) != (64, 64)
        || width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(bytes)
    {
        return Err("expected a complete 64x64 RGBA8 hero texture".into());
    }
    Ok(())
}

fn source_pin(db: &AssetDb, bound: Option<AssetId>) -> Result<AssetRevision, String> {
    let source = db.get_by_uri(SOURCE).ok_or("missing hero source")?;
    if bound.is_some_and(|id| id != source.id) {
        return Err("hero source was replaced, rebind the DCC preset".into());
    }
    let pin = db.source_revision(source.id).map_err(|e| e.to_string())?;
    validate_hero_layout(&pin, source.payload.len())?;
    Ok(pin)
}

pub(crate) fn validate_hero_layout(pin: &AssetRevision, bytes: usize) -> Result<(), String> {
    let dimension = |key: &str| pin.metadata.get(key).and_then(|s| s.parse().ok()).unwrap_or(0);
    validate_rgba(dimension("width"), dimension("height"), bytes)?;
    if pin.kind != AssetKind::Texture || pin.format() != Some("rgba8")
        || pin.metadata.len() != 4
        || pin.metadata.get("strokes").and_then(|s| s.parse::<u64>().ok()).is_none()
    {
        return Err("invalid hero source kind, format or layout".into());
    }
    Ok(())
}

fn binding(pin: &AssetRevision, generation: u64) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("material".into(), "hero/base_color".into()),
        ("source_generation".into(), generation.to_string()),
        ("source_id".into(), pin.id.0.to_string()),
        ("source_uri".into(), pin.uri.clone()),
        ("source_version".into(), pin.version.to_string()),
        ("source_sha256".into(), pin.payload_sha256.clone()),
        ("source_manifest_sha256".into(), pin.manifest_sha256.clone()),
        ("source_layout".into(), "64x64/rgba8/srgb/straight/top-left".into()),
    ])
}

fn checker_pixel(x: usize, y: usize) -> [u8; 4] {
    if ((x / 8) + (y / 8)).is_multiple_of(2) {
        [44, 50, 62, 255]
    } else {
        [56, 63, 78, 255]
    }
}

impl Default for TexturePaintCanvas {
    fn default() -> Self {
        let width = 64usize;
        let height = 64usize;
        let mut pixels = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                pixels.push(checker_pixel(x, y));
            }
        }
        Self {
            width,
            height,
            pixels,
            brush_color: PAINT_PALETTE[0],
            brush_radius: 4.0,
            eraser: false,
            last_png_bytes: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            stroke_count: 0,
            palette_idx: 0,
            generation: 0,
            preview_observer: None,
            preview: None,
            layer: None,
            dcc_mesh_descriptor: None,
            pending_commit: false,
        }
    }
}

impl TexturePaintCanvas {
    pub(crate) fn set_dcc_mesh_descriptor(&mut self, descriptor: Vec<u8>) {
        self.dcc_mesh_descriptor = Some(descriptor);
    }

    pub(crate) fn dcc_mesh_descriptor_bytes(&self) -> Vec<u8> {
        self.dcc_mesh_descriptor
            .clone()
            .unwrap_or_else(|| default_dcc_stage_mesh_descriptor_bytes().to_vec())
    }
    pub(crate) fn start_layer(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.layer = Some(PaintLayer {
            source: None,
            mask: vec![false; self.pixels.len()],
            undo: Vec::new(),
            redo: Vec::new(),
        });
    }

    pub(crate) fn track_source(&mut self, source: &AssetRevision) {
        if let Some(layer) = &mut self.layer {
            layer.source = Some(source.clone());
        }
    }

    pub(crate) fn check_source(&self, db: &AssetDb) -> Result<(), String> {
        validate_rgba(self.width, self.height, self.pixels.as_flattened().len())?;
        let expected = self.layer.as_ref().and_then(|layer| layer.source.as_ref());
        if expected.is_none() && self.preview.is_none() && db.get_by_uri(SOURCE).is_none() {
            return Ok(());
        }
        let pin = source_pin(db, self.preview.as_ref().and_then(|p| p.source))?;
        if pin.version >= u64::MAX - 1 || self.stroke_count >= u64::MAX - 1 {
            return Err("hero asset version or stroke count exhausted".into());
        }
        if expected.is_some_and(|prior| *prior != pin)
            || pin.metadata != self.source_metadata()
            || db.get(pin.id).unwrap().payload.as_slice() != self.pixels.as_flattened()
        {
            return Err("hero source changed outside the graph, reload before editing".into());
        }
        Ok(())
    }

    pub(crate) fn check_source_for_stroke_drag(&self, db: &AssetDb) -> Result<(), String> {
        validate_rgba(self.width, self.height, self.pixels.as_flattened().len())?;
        let expected = self.layer.as_ref().and_then(|layer| layer.source.as_ref());
        if expected.is_none() && self.preview.is_none() && db.get_by_uri(SOURCE).is_none() {
            return Ok(());
        }
        let pin = source_pin(db, self.preview.as_ref().and_then(|p| p.source))?;
        if pin.version >= u64::MAX - 1 || self.stroke_count >= u64::MAX - 1 {
            return Err("hero asset version or stroke count exhausted".into());
        }
        if expected.is_some_and(|prior| *prior != pin) {
            return Err("hero source changed outside the graph, reload before editing".into());
        }
        Ok(())
    }

    pub fn has_pending_commit(&self) -> bool {
        self.pending_commit
    }

    pub(crate) fn mark_pending_commit(&mut self) {
        self.pending_commit = true;
    }

    pub(crate) fn clear_pending_commit(&mut self) {
        self.pending_commit = false;
    }

    /// Commits deferred paint stroke edits to `AssetDb` if dirty.
    pub fn flush_if_dirty(&mut self, db: &mut AssetDb) -> Result<Option<u64>, String> {
        if !self.pending_commit {
            return Ok(None);
        }
        self.commit_to_asset_db(db).map(Some)
    }

    pub(crate) fn mark_override(&mut self, index: usize) {
        if let Some(layer) = &mut self.layer
            && let Some(slot) = layer.mask.get_mut(index)
        {
            *slot = true;
        }
    }

    pub(crate) fn overridden(&self, index: usize) -> bool {
        self.layer.as_ref().is_some_and(|layer| layer.mask[index])
    }

    pub(crate) fn rebase_paint(&mut self, base: &[[u8; 4]]) {
        let layer = self.layer.as_ref().expect("assigned material");
        let apply = |pixels: &mut Vec<[u8; 4]>, mask: &[bool]| {
            for ((pixel, source), covered) in pixels.iter_mut().zip(base).zip(mask) {
                if !covered {
                    *pixel = *source;
                }
            }
        };
        apply(&mut self.pixels, &layer.mask);
        for (history, masks) in [(&mut self.undo_stack, &layer.undo), (&mut self.redo_stack, &layer.redo)] {
            for (pixels, mask) in history.iter_mut().zip(masks) {
                apply(pixels, mask);
            }
        }
    }

    pub fn begin_stroke(&mut self) {
        self.snapshot();
        self.stroke_count += 1;
    }

    pub(crate) fn snapshot(&mut self) {
        const MAX_UNDO: usize = 64;
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(self.pixels.clone());
        self.redo_stack.clear();
        if let Some(layer) = &mut self.layer {
            if layer.undo.len() >= MAX_UNDO {
                layer.undo.remove(0);
            }
            layer.undo.push(layer.mask.clone());
            layer.redo.clear();
        }
    }

    pub fn paint_dab(&mut self, u: f32, v: f32) {
        self.paint_dab_with_pressure(u, v, 1.0);
    }

    /// Stamps a brush dab at `(u, v)` modulated by normalized pen pressure (`0.05..=1.0`).
    pub fn paint_dab_with_pressure(&mut self, u: f32, v: f32, pressure: f32) {
        if !u.is_finite() || !v.is_finite() || self.width == 0 || self.height == 0 {
            return;
        }
        let p = if pressure.is_finite() {
            pressure.clamp(0.05, 1.0)
        } else {
            1.0
        };
        let cx = u.clamp(0.0, 1.0) * (self.width - 1) as f32;
        let cy = v.clamp(0.0, 1.0) * (self.height - 1) as f32;
        let r = (self.brush_radius * (0.35 + 0.65 * p)).clamp(0.5, 32.0);
        let alpha_scale = 0.25 + 0.75 * p;
        let r_sq = r * r;

        let min_x = (cx - r).floor().max(0.0) as usize;
        let max_x = ((cx + r).ceil().min((self.width - 1) as f32)) as usize;
        let min_y = (cy - r).floor().max(0.0) as usize;
        let max_y = ((cy + r).ceil().min((self.height - 1) as f32)) as usize;

        for y in min_y..=max_y {
            let dy = y as f32 - cy;
            for x in min_x..=max_x {
                let dx = x as f32 - cx;
                let d2 = dx * dx + dy * dy;
                if d2 <= r_sq {
                    let falloff = ((1.0 - (d2.sqrt() / r).powi(2)).clamp(0.2, 1.0) * alpha_scale)
                        .clamp(0.05, 1.0);
                    let idx = y * self.width + x;
                    self.mark_override(idx);
                    let dst = self.pixels[idx];
                    let target = if self.eraser {
                        checker_pixel(x, y)
                    } else {
                        self.brush_color
                    };
                    self.pixels[idx] = [
                        blend_channel(dst[0], target[0], falloff),
                        blend_channel(dst[1], target[1], falloff),
                        blend_channel(dst[2], target[2], falloff),
                        255,
                    ];
                }
            }
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(self.pixels.clone());
        if let Some(layer) = &mut self.layer {
            let prior = layer.undo.pop().expect("paired paint undo");
            layer.redo.push(std::mem::replace(&mut layer.mask, prior));
        }
        self.pixels = prev;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(self.pixels.clone());
        if let Some(layer) = &mut self.layer {
            let next_mask = layer.redo.pop().expect("paired paint redo");
            layer.undo.push(std::mem::replace(&mut layer.mask, next_mask));
        }
        self.pixels = next;
        true
    }

    pub fn cycle_color(&mut self) {
        self.eraser = false;
        self.palette_idx = (self.palette_idx + 1) % PAINT_PALETTE.len();
        self.brush_color = PAINT_PALETTE[self.palette_idx];
    }

    pub fn adjust_radius(&mut self, delta: f32) {
        if delta.is_finite() {
            self.brush_radius = (self.brush_radius + delta).clamp(1.0, 16.0);
        }
    }

    pub fn toggle_eraser(&mut self) {
        self.eraser = !self.eraser;
    }

    /// Syncs composited multi-layer [`crate::studio_shell::ImageDocument`] edits into this
    /// 64×64 Habit texture-paint canvas (1:1 when matching size, linear box-filtered otherwise).
    pub fn sync_from_image_doc(
        &mut self,
        doc: &crate::studio_shell::ImageDocument,
    ) -> Result<(), String> {
        doc.sync_to_habit_canvas(self).map_err(|e| e.to_string())
    }

    pub fn sample_rgb_f32(&self, u: f32, v: f32) -> [f32; 3] {
        Self::sample_pixels(&self.pixels, self.width, self.height, u, v)
    }

    pub(crate) fn sample_pixels(pixels: &[[u8; 4]], width: usize, height: usize, u: f32, v: f32) -> [f32; 3] {
        if width == 0 || height == 0 || pixels.is_empty() {
            return [0.75, 0.78, 0.82];
        }
        let u = if u.is_finite() { u.clamp(0.0, 1.0) } else { 0.5 };
        let v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.5 };
        let px = ((u * (width - 1) as f32).round() as usize).min(width - 1);
        let py = ((v * (height - 1) as f32).round() as usize).min(height - 1);
        let [r, g, b, _] = pixels[py * width + px];
        [f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0]
    }

    pub fn export_png_and_publish(&mut self, db: &mut AssetDb) -> Result<Vec<u8>, String> {
        let mut meta = self.export_binding(db)?;
        let png = export_rgba_png_bytes(self.width as u32, self.height as u32, self.pixels.as_flattened())?;
        self.last_png_bytes = png.len();
        meta.extend(self.source_metadata());
        meta.insert("format".into(), "png".into());
        db.upsert(
            EXPORTED_PNG,
            AssetKind::Texture,
            png.clone(),
            meta,
        );
        Ok(png)
    }

    pub(crate) fn source_metadata(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("width".into(), self.width.to_string()),
            ("height".into(), self.height.to_string()),
            ("format".into(), "rgba8".into()),
            ("strokes".into(), self.stroke_count.to_string()),
        ])
    }

    /// Export the exact committed image. Never replace an existing source with a stale canvas.
    pub(crate) fn export_binding(&mut self, db: &mut AssetDb) -> Result<BTreeMap<String, String>, String> {
        if self.layer.is_some() {
            self.check_source(db)?;
        }
        if db.get_by_uri(SOURCE).is_none() && self.preview.is_none() {
            self.commit_to_asset_db(db)?;
        }
        let pin = source_pin(db, self.preview.as_ref().and_then(|p| p.source))?;
        if pin.metadata != self.source_metadata()
            || db.get(pin.id).unwrap().payload.as_slice() != self.pixels.as_flattened()
        {
            return Err("commit the current hero canvas before export".into());
        }
        Ok(binding(&pin, self.generation))
    }

    pub fn commit_to_asset_db(&mut self, db: &mut AssetDb) -> Result<u64, String> {
        validate_rgba(self.width, self.height, self.pixels.as_flattened().len())?;
        let id = db.upsert(
            SOURCE,
            AssetKind::Texture,
            self.pixels.as_flattened().to_vec(),
            self.source_metadata(),
        );
        let version = db.get(id).expect("just published source").version;
        if let Some(layer) = &mut self.layer {
            layer.source = Some(db.source_revision(id).map_err(|e| e.to_string())?);
        }
        self.pending_commit = false;
        // The source is committed even when a consumer is stale. Report that
        // separately through dcc_preview_error and the host's frame status.
        let _ = self.sync_dcc_preview(db);
        Ok(version)
    }

    pub(crate) fn pending_preview_upload(&self) -> bool {
        match &self.preview {
            Some(p) => p.pending_upload && p.error.is_none(),
            None => true,
        }
    }

    pub(crate) fn mark_preview_uploaded(&mut self) {
        if let Some(preview) = &mut self.preview {
            preview.pending_upload = false;
        }
    }

    pub(crate) fn preview_pixels<'a>(&self, db: &'a AssetDb) -> Result<Option<&'a [[u8; 4]]>, String> {
        let Some(preview) = &self.preview else { return Ok(None) };
        if let Some(error) = &preview.error {
            return Err(format!("DCC preview stale: {error}"));
        }
        let record = db.get_by_uri(PREVIEW).ok_or("missing DCC preview")?;
        validate_rgba(64, 64, record.payload.len())?;
        Ok(Some(record.payload.as_chunks::<4>().0))
    }

    pub fn dcc_preview_error(&self) -> Option<&str> {
        self.preview.as_ref()?.error.as_deref()
    }

    pub(crate) fn preview_source(&self) -> Option<AssetId> {
        self.preview.as_ref().and_then(|preview| preview.source)
    }

    /// Only an explicit preset activation may accept a recreated source ID.
    pub(crate) fn rebind_generation(
        &mut self,
        db: &AssetDb,
        game_source: Option<AssetId>,
    ) -> Result<Option<u64>, String> {
        let Some(current) = db.get_by_uri(SOURCE) else { return Ok(None) };
        let prior = self.preview.as_ref().and_then(|p| p.source);
        if [prior, game_source].into_iter().flatten().any(|id| id != current.id) {
            source_pin(db, None)?;
            self.generation = self.generation.checked_add(1).ok_or("generation exhausted")?;
            Ok(Some(self.generation))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn bind_dcc_preview(&mut self, db: &mut AssetDb) -> Result<(), String> {
        let first = self.preview.is_none();
        self.preview_observer
            .get_or_insert_with(|| db.subscribe("DCC hero albedo", None));
        self.preview.get_or_insert(DccPreview {
            source: None,
            error: None,
            pending_upload: false,
        });
        // A fresh DCC preset can start on the built-in canvas. Never replace
        // a missing bound source on an automatic refresh.
        if first && db.get_by_uri(SOURCE).is_none() {
            self.commit_to_asset_db(db)?;
        }
        self.refresh_preview(db, true).map(|_| ())
    }

    pub(crate) fn resume_preview(&mut self, old: &mut Self, generation: u64, db: &mut AssetDb) {
        self.generation = generation;
        self.preview_observer = old.preview_observer.take();
        self.preview = old.preview.take();
        self.dcc_mesh_descriptor = old.dcc_mesh_descriptor.clone();
        if self.preview.is_some() {
            let _ = self.refresh_preview(db, true);
        }
    }

    pub(crate) fn reset_project_artwork(&mut self, generation: u64, db: &mut AssetDb) {
        let preview_observer = self.preview_observer.take();
        if let Some(observer) = preview_observer {
            db.drain_events(observer);
        }
        *self = Self {
            generation,
            preview_observer,
            ..Self::default()
        };
    }

    /// Also drain on frame submission to catch edits from other document producers.
    pub fn sync_dcc_preview(&mut self, db: &mut AssetDb) -> Result<bool, String> {
        let Some(observer) = self.preview_observer else {
            return Ok(false);
        };
        let events = db.drain_events(observer);
        let Some(preview) = &self.preview else {
            return Ok(false);
        };
        if !events
            .iter()
            .any(|event| matches!(event.uri.as_str(), SOURCE | MESH | PREVIEW))
        {
            return match &preview.error {
                Some(e) => Err(e.clone()),
                None => Ok(false),
            };
        }
        self.refresh_preview(db, false)
    }

    fn refresh_preview(&mut self, db: &mut AssetDb, rebind: bool) -> Result<bool, String> {
        let mesh_descriptor = rebind.then(|| self.dcc_mesh_descriptor_bytes());
        let preview = self.preview.as_mut().expect("bound DCC preset");
        let bound = if rebind { None } else { preview.source };
        let result = (|| {
            let pin = source_pin(db, bound)?;
            let mut meta = binding(&pin, self.generation);
            meta.extend(pin.metadata.clone());
            meta.insert("studio".into(), "DCC Studio".into());
            meta.insert("node".into(), "4.3".into());
            let mesh = if let Some(payload) = mesh_descriptor {
                db.upsert(
                    MESH,
                    AssetKind::Mesh,
                    payload,
                    BTreeMap::from([
                        ("studio".into(), "DCC Studio".into()),
                        ("node".into(), "4.3".into()),
                    ]),
                )
            } else {
                db.get_by_uri(MESH).filter(|m| m.kind == AssetKind::Mesh)
                    .ok_or("missing DCC hero mesh")?.id
            };
            let bytes = db.get(pin.id).unwrap().payload.to_vec();
            let prior = db.get_by_uri(PREVIEW).map(|r| (r.id, r.version));
            let id = db.upsert(PREVIEW, AssetKind::Texture, bytes, meta);
            db.add_dependency(id, mesh).map_err(|e| e.to_string())?;
            db.add_dependency(id, pin.id).map_err(|e| e.to_string())?;
            preview.source = Some(pin.id);
            let changed = prior != Some((id, db.get(id).unwrap().version));
            preview.pending_upload |= changed;
            Ok(changed)
        })();
        // Publication is synchronous with exclusive access. Consume our own
        // notification without discarding any future source edit.
        if let Some(observer) = self.preview_observer {
            db.drain_events(observer);
        }
        preview.error = result.as_ref().err().cloned();
        result
    }
}

fn blend_channel(dst: u8, src: u8, alpha: f32) -> u8 {
    let d = f32::from(dst);
    let s = f32::from(src);
    (d + (s - d) * alpha).round().clamp(0.0, 255.0) as u8
}
