//! Interactive state engines for CAD, Geo, Image/Texture Paint, Dev Self-Host, and Audio/DAW Studios.

use std::collections::BTreeMap;
use std::f32::consts::TAU;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use asset_db::{AssetDb, AssetKind};
use live_link::{
    LevelBiome, LiveDocument, MaterialSpec, PlayableLevel, encode_pcm16_wav_bytes,
    export_parametric_step_ap214, generate_synthetic_dem_ascii,
};

const CAD_SOLID_NAMES: [&str; 3] = ["filleted_bracket", "flanged_plate", "chamfered_block"];
const GEO_PRESETS: [(&str, LevelBiome); 3] = [
    ("alpine_ridge", LevelBiome::Alpine),
    ("volcanic_caldera", LevelBiome::Volcanic),
    ("river_canyon", LevelBiome::Forest),
];
const PAINT_PALETTE: [[u8; 4]; 6] = [
    [235, 140, 52, 255],  // Forge Amber
    [68, 178, 224, 255],  // Glacier Cyan
    [88, 186, 98, 255],   // Alpine Moss
    [214, 72, 64, 255],   // Volcanic Ember
    [232, 232, 238, 255], // Chalk White
    [34, 38, 46, 255],    // Slate Charcoal
];

#[derive(Debug, Clone)]
pub struct CadStudioState {
    pub solid_kind_idx: usize,
    pub dims_m: [f32; 3],
    pub fillet_r_m: f32,
    pub last_step_bytes: usize,
    pub last_tri_count: usize,
}

impl Default for CadStudioState {
    fn default() -> Self {
        Self {
            solid_kind_idx: 0,
            dims_m: [0.24, 0.14, 0.08],
            fillet_r_m: 0.012,
            last_step_bytes: 0,
            last_tri_count: 0,
        }
    }
}

impl CadStudioState {
    pub fn solid_name(&self) -> &'static str {
        CAD_SOLID_NAMES[self.solid_kind_idx % CAD_SOLID_NAMES.len()]
    }

    pub fn cycle_solid(&mut self) {
        self.solid_kind_idx = (self.solid_kind_idx + 1) % CAD_SOLID_NAMES.len();
    }

    pub fn adjust_fillet(&mut self, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        let min_dim = self.dims_m[0].min(self.dims_m[1]).min(self.dims_m[2]);
        let max_fillet = (min_dim * 0.45).max(0.0);
        self.fillet_r_m = (self.fillet_r_m + delta).clamp(0.0, max_fillet);
    }

    pub fn adjust_scale(&mut self, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        let factor = (1.0 + delta).clamp(0.25, 4.0);
        for d in &mut self.dims_m {
            *d = (*d * factor).clamp(0.02, 10.0);
        }
        let min_dim = self.dims_m[0].min(self.dims_m[1]).min(self.dims_m[2]);
        let max_fillet = (min_dim * 0.45).max(0.0);
        self.fillet_r_m = self.fillet_r_m.clamp(0.0, max_fillet);
    }

    pub fn export_step_and_publish(
        &mut self,
        doc: &mut LiveDocument,
    ) -> Result<(String, String), String> {
        let part_name = self.solid_name();
        let step_text = export_parametric_step_ap214(part_name, self.dims_m, self.fillet_r_m)?;

        let segs = if self.fillet_r_m > 1e-4 { 6 } else { 2 };
        let tri_count = match self.solid_kind_idx % 3 {
            0 => 192 + segs * 48,
            1 => 240 + segs * 48,
            _ => 96 + segs * 24,
        };
        let vert_count = tri_count / 2 + 12;

        let rec = doc
            .publish_cad_part(
                part_name,
                [
                    f64::from(self.dims_m[0]),
                    f64::from(self.dims_m[1]),
                    f64::from(self.dims_m[2]),
                ],
                MaterialSpec::aluminum_6061(),
                vert_count,
                tri_count,
            )
            .map_err(|e| e.to_string())?;

        let uri = format!("cad://exports/{part_name}.step");
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), "STEP-AP214".into());
        meta.insert("part".into(), part_name.into());
        meta.insert("fillet_r_m".into(), format!("{:.4}", self.fillet_r_m));
        meta.insert("tris".into(), tri_count.to_string());

        let step_bytes = step_text.as_bytes().to_vec();
        self.last_step_bytes = step_bytes.len();
        self.last_tri_count = tri_count;

        let step_id = doc.db.upsert(&uri, AssetKind::Generic, step_bytes, meta);
        let _ = doc.db.add_dependency(step_id, rec.asset_id);

        Ok((uri, step_text))
    }
}

#[derive(Debug, Clone)]
pub struct GeoStudioState {
    pub preset_idx: usize,
    pub elevation_scale: f32,
    pub seed: u64,
    pub loaded_dem_name: String,
    pub last_dem_dims: (usize, usize),
}

impl Default for GeoStudioState {
    fn default() -> Self {
        Self {
            preset_idx: 0,
            elevation_scale: 14.0,
            seed: 42,
            loaded_dem_name: GEO_PRESETS[0].0.to_string(),
            last_dem_dims: (0, 0),
        }
    }
}

impl GeoStudioState {
    pub fn preset_name(&self) -> &'static str {
        GEO_PRESETS[self.preset_idx % GEO_PRESETS.len()].0
    }

    pub fn biome(&self) -> LevelBiome {
        GEO_PRESETS[self.preset_idx % GEO_PRESETS.len()].1
    }

    pub fn cycle_preset(&mut self) {
        self.preset_idx = (self.preset_idx + 1) % GEO_PRESETS.len();
        self.loaded_dem_name = self.preset_name().to_string();
    }

    pub fn adjust_elevation(&mut self, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        self.elevation_scale = (self.elevation_scale + delta).clamp(1.0, 80.0);
    }

    pub fn build_playable_level(&mut self, doc: &mut LiveDocument) -> Result<PlayableLevel, String> {
        let preset = self.preset_name();
        let grid_size = 33usize;
        let asc = generate_synthetic_dem_ascii(preset, grid_size, self.seed)?;
        let mut level = PlayableLevel::from_esri_ascii_dem(preset, &asc, 96.0, self.elevation_scale)
            .map_err(|e| e.to_string())?;
        level.biome = self.biome();

        let level_text = level.to_text().map_err(|e| e.to_string())?;
        let uri = format!("geo://levels/{preset}.bslevel");
        let mut meta = BTreeMap::new();
        meta.insert("preset".into(), preset.into());
        meta.insert("biome".into(), level.biome.as_str().into());
        meta.insert("dims".into(), format!("{grid_size}x{grid_size}"));
        doc.db
            .upsert(uri, AssetKind::Scene, level_text.into_bytes(), meta);

        self.loaded_dem_name = preset.to_string();
        self.last_dem_dims = (grid_size, grid_size);
        Ok(level)
    }
}

#[derive(Debug, Clone)]
pub struct TexturePaintCanvas {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<[u8; 4]>,
    pub brush_color: [u8; 4],
    pub brush_radius: f32,
    pub undo_stack: Vec<Vec<[u8; 4]>>,
    pub redo_stack: Vec<Vec<[u8; 4]>>,
    pub stroke_count: u64,
    palette_idx: usize,
}

impl Default for TexturePaintCanvas {
    fn default() -> Self {
        let width = 64usize;
        let height = 64usize;
        let mut pixels = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let checker = ((x / 8) + (y / 8)) % 2 == 0;
                let c = if checker {
                    [44, 50, 62, 255]
                } else {
                    [56, 63, 78, 255]
                };
                pixels.push(c);
            }
        }
        Self {
            width,
            height,
            pixels,
            brush_color: PAINT_PALETTE[0],
            brush_radius: 4.0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            stroke_count: 0,
            palette_idx: 0,
        }
    }
}

impl TexturePaintCanvas {
    pub fn begin_stroke(&mut self) {
        const MAX_UNDO: usize = 64;
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(self.pixels.clone());
        self.redo_stack.clear();
        self.stroke_count += 1;
    }

    pub fn paint_dab(&mut self, u: f32, v: f32) {
        if !u.is_finite() || !v.is_finite() || self.width == 0 || self.height == 0 {
            return;
        }
        let cx = u.clamp(0.0, 1.0) * (self.width - 1) as f32;
        let cy = v.clamp(0.0, 1.0) * (self.height - 1) as f32;
        let r = self.brush_radius.clamp(0.5, 32.0);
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
                    let falloff = (1.0 - (d2.sqrt() / r).powi(2)).clamp(0.2, 1.0);
                    let idx = y * self.width + x;
                    let dst = self.pixels[idx];
                    self.pixels[idx] = [
                        blend_channel(dst[0], self.brush_color[0], falloff),
                        blend_channel(dst[1], self.brush_color[1], falloff),
                        blend_channel(dst[2], self.brush_color[2], falloff),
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
        self.pixels = prev;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(self.pixels.clone());
        self.pixels = next;
        true
    }

    pub fn cycle_color(&mut self) {
        self.palette_idx = (self.palette_idx + 1) % PAINT_PALETTE.len();
        self.brush_color = PAINT_PALETTE[self.palette_idx];
    }

    pub fn commit_to_asset_db(&mut self, db: &mut AssetDb) -> u64 {
        let mut payload = Vec::with_capacity(self.pixels.len() * 4);
        for px in &self.pixels {
            payload.extend_from_slice(px);
        }
        let mut meta = BTreeMap::new();
        meta.insert("width".into(), self.width.to_string());
        meta.insert("height".into(), self.height.to_string());
        meta.insert("format".into(), "rgba8".into());
        meta.insert("strokes".into(), self.stroke_count.to_string());

        let uri = "textures://hero/painted_albedo.png";
        let id = db.upsert(uri, AssetKind::Texture, payload, meta);
        db.get(id).map_or(1, |r| r.version)
    }
}

fn blend_channel(dst: u8, src: u8, alpha: f32) -> u8 {
    let d = f32::from(dst);
    let s = f32::from(src);
    (d + (s - d) * alpha).round().clamp(0.0, 255.0) as u8
}

#[derive(Debug, Clone, Default)]
pub struct DevWorkspaceState {
    pub crates: Vec<String>,
    pub selected_crate_idx: usize,
    pub files: Vec<String>,
    pub selected_file_idx: usize,
    pub preview_lines: Vec<String>,
    pub last_command: String,
    pub last_exit_code: Option<i32>,
    pub last_output_lines: Vec<String>,
}

impl DevWorkspaceState {
    pub fn scan_workspace(&mut self, forge_root: &Path) -> Result<usize, String> {
        if !forge_root.is_dir() {
            return Err(format!(
                "forge_root '{}' does not exist or is not a directory",
                forge_root.display()
            ));
        }

        let mut found = Vec::new();
        let core_dir = forge_root.join("core");
        if core_dir.is_dir()
            && let Ok(entries) = fs::read_dir(&core_dir)
        {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir()
                    && p.join("Cargo.toml").is_file()
                    && let Some(name) = p.file_name().and_then(|s| s.to_str())
                {
                    found.push(format!("core/{name}"));
                }
            }
        }

        let groups_dir = forge_root.join("groups");
        if groups_dir.is_dir()
            && let Ok(groups) = fs::read_dir(&groups_dir)
        {
            for grp in groups.flatten() {
                let gp = grp.path();
                if !gp.is_dir() {
                    continue;
                }
                let Some(gname) = gp.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Ok(crates) = fs::read_dir(&gp) {
                    for entry in crates.flatten() {
                        let p = entry.path();
                        if p.is_dir()
                            && p.join("Cargo.toml").is_file()
                            && let Some(cname) = p.file_name().and_then(|s| s.to_str())
                        {
                            found.push(format!("groups/{gname}/{cname}"));
                        }
                    }
                }
            }
        }

        found.sort();
        if found.is_empty() {
            return Err(format!(
                "no Cargo crates discovered under '{}'",
                forge_root.display()
            ));
        }

        self.crates = found;
        self.selected_crate_idx = 0;
        self.select_crate(0, forge_root);
        Ok(self.crates.len())
    }

    pub fn select_crate(&mut self, idx: usize, forge_root: &Path) {
        let Some(rel_crate) = self.crates.get(idx).cloned() else {
            return;
        };
        self.selected_crate_idx = idx;
        let crate_dir = forge_root.join(&rel_crate);
        let mut files = Vec::new();
        collect_crate_files(&crate_dir, &crate_dir, &mut files);
        files.sort();
        self.files = files;
        self.selected_file_idx = 0;
        self.preview_lines.clear();
        if !self.files.is_empty() {
            self.select_file(0, forge_root);
        }
    }

    pub fn select_file(&mut self, idx: usize, forge_root: &Path) {
        let Some(rel_crate) = self.crates.get(self.selected_crate_idx) else {
            return;
        };
        let Some(rel_file) = self.files.get(idx) else {
            return;
        };
        self.selected_file_idx = idx;
        let full_path = forge_root.join(rel_crate).join(rel_file);
        match fs::read_to_string(&full_path) {
            Ok(content) => {
                self.preview_lines = content.lines().take(80).map(str::to_string).collect();
            }
            Err(e) => {
                self.preview_lines = vec![format!("error reading {}: {e}", full_path.display())];
            }
        }
    }

    pub fn run_check_selected(&mut self, repo_root: &Path) -> Result<i32, String> {
        let rel_crate = self
            .crates
            .get(self.selected_crate_idx)
            .ok_or_else(|| "no crate selected in DevWorkspaceState".to_string())?
            .clone();
        if !repo_root.is_dir() {
            return Err(format!(
                "invalid repo_root '{}': directory does not exist",
                repo_root.display()
            ));
        }

        let forge_dir = if repo_root.join("projects").join("forge").join("Cargo.toml").is_file() {
            repo_root.join("projects").join("forge")
        } else if repo_root.join("Cargo.toml").is_file() {
            repo_root.to_path_buf()
        } else {
            return Err(format!(
                "invalid repo_root '{}': could not locate forge workspace",
                repo_root.display()
            ));
        };

        let crate_dir = forge_dir.join(&rel_crate);
        let pkg_name = read_cargo_package_name(&crate_dir).ok_or_else(|| {
            format!(
                "selected crate '{rel_crate}' missing readable Cargo.toml under '{}'",
                forge_dir.display()
            )
        })?;

        let broadsword_exe = repo_root.join("build").join("bin").join("broadsword.exe");
        let (output, cmd_desc) = if broadsword_exe.is_file() {
            let cmd = format!(
                "{} run forge -- cargo check --offline -p {pkg_name}",
                broadsword_exe.display()
            );
            let out = Command::new(&broadsword_exe)
                .args(["run", "forge", "--", "cargo", "check", "--offline", "-p", &pkg_name])
                .current_dir(repo_root)
                .output()
                .map_err(|e| format!("failed to launch broadsword.exe: {e}"))?;
            (out, cmd)
        } else {
            let cmd = format!("cargo check --offline -p {pkg_name}");
            let out = Command::new("cargo")
                .args(["check", "--offline", "-p", &pkg_name])
                .current_dir(&forge_dir)
                .output()
                .map_err(|e| format!("failed to launch cargo check: {e}"))?;
            (out, cmd)
        };

        let code = output.status.code().unwrap_or(-1);
        let mut lines = Vec::new();
        for l in String::from_utf8_lossy(&output.stdout).lines() {
            lines.push(l.to_string());
        }
        for l in String::from_utf8_lossy(&output.stderr).lines() {
            lines.push(l.to_string());
        }
        if lines.len() > 120 {
            let start = lines.len() - 120;
            lines.drain(0..start);
        }

        self.last_command = cmd_desc;
        self.last_exit_code = Some(code);
        self.last_output_lines = lines;
        Ok(code)
    }
}

fn collect_crate_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p: PathBuf = entry.path();
        if p.is_dir() {
            if let Some(name) = p.file_name().and_then(|s| s.to_str())
                && matches!(name, "src" | "tests" | "examples")
            {
                collect_crate_files(root, &p, out);
            }
        } else if p.is_file() {
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
            let is_cargo = p.file_name().and_then(|s| s.to_str()) == Some("Cargo.toml");
            if (is_cargo || ext == "rs")
                && let Ok(rel) = p.strip_prefix(root)
            {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

fn read_cargo_package_name(crate_dir: &Path) -> Option<String> {
    let text = fs::read_to_string(crate_dir.join("Cargo.toml")).ok()?;
    let mut in_pkg = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_pkg = line == "[package]";
            continue;
        }
        if in_pkg && let Some(rest) = line.strip_prefix("name") {
            let rest = rest.trim();
            if let Some(val) = rest.strip_prefix('=') {
                let name = val.trim().trim_matches('"').trim_matches('\'');
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct AudioPatternState {
    pub bpm: f32,
    pub playing: bool,
    pub playhead_step: usize,
    pub steps: [[bool; 16]; 4],
    pub last_wav_bytes: usize,
    pub last_peak: f32,
    pub spectrum_bands: [f32; 8],
    step_accum_secs: f32,
}

impl Default for AudioPatternState {
    fn default() -> Self {
        let mut steps = [[false; 16]; 4];
        // Kick
        for s in [0, 4, 8, 12] {
            steps[0][s] = true;
        }
        // Snare
        for s in [4, 12] {
            steps[1][s] = true;
        }
        // Bass
        for s in [0, 3, 6, 8, 10, 14] {
            steps[2][s] = true;
        }
        // Lead
        for s in [2, 7, 11, 15] {
            steps[3][s] = true;
        }
        Self {
            bpm: 120.0,
            playing: false,
            playhead_step: 0,
            steps,
            last_wav_bytes: 0,
            last_peak: 0.0,
            spectrum_bands: [0.0; 8],
            step_accum_secs: 0.0,
        }
    }
}

impl AudioPatternState {
    pub fn toggle_step(&mut self, track: usize, step: usize) {
        if track < self.steps.len() && step < 16 {
            self.steps[track][step] = !self.steps[track][step];
        }
    }

    pub fn toggle_play(&mut self) {
        self.playing = !self.playing;
    }

    pub fn advance(&mut self, dt_secs: f32) {
        if !self.playing || !dt_secs.is_finite() || dt_secs <= 0.0 {
            return;
        }
        let step_dur = 60.0 / (self.bpm.clamp(40.0, 240.0) * 4.0);
        self.step_accum_secs += dt_secs;
        while self.step_accum_secs >= step_dur {
            self.step_accum_secs -= step_dur;
            self.playhead_step = (self.playhead_step + 1) % 16;
            for band in &mut self.spectrum_bands {
                *band *= 0.65;
            }
            let st = self.playhead_step;
            if self.steps[0][st] {
                self.spectrum_bands[0] = 0.95;
                self.spectrum_bands[1] = 0.72;
            }
            if self.steps[1][st] {
                self.spectrum_bands[3] = 0.85;
                self.spectrum_bands[5] = 0.65;
            }
            if self.steps[2][st] {
                self.spectrum_bands[1] = self.spectrum_bands[1].max(0.82);
                self.spectrum_bands[2] = 0.78;
            }
            if self.steps[3][st] {
                self.spectrum_bands[4] = 0.76;
                self.spectrum_bands[6] = 0.88;
                self.spectrum_bands[7] = 0.62;
            }
        }
    }

    pub fn synthesize_wav(&mut self) -> Vec<u8> {
        let sample_rate: u32 = 22_050;
        let bpm = self.bpm.clamp(40.0, 240.0);
        let step_secs = 60.0 / (bpm * 4.0);
        let samples_per_step = ((step_secs * sample_rate as f32).round() as usize).max(256);
        let total_samples = samples_per_step * 16;
        let mut mix = vec![0.0_f32; total_samples];

        let bass_freqs = [55.0_f32, 65.41, 73.42, 82.41];
        let lead_freqs = [440.0_f32, 523.25, 587.33, 659.25];

        for step in 0..16 {
            let base = step * samples_per_step;
            let kick_on = self.steps[0][step];
            let snare_on = self.steps[1][step];
            let bass_on = self.steps[2][step];
            let lead_on = self.steps[3][step];
            let bass_f = bass_freqs[(step / 4) % bass_freqs.len()];
            let lead_f = lead_freqs[step % lead_freqs.len()];

            for i in 0..samples_per_step {
                let t = i as f32 / sample_rate as f32;
                let mut s = 0.0_f32;
                if kick_on {
                    let env = (-t * 22.0).exp();
                    let freq = 48.0 + 120.0 * (-t * 36.0).exp();
                    s += (TAU * freq * t).sin() * env * 0.55;
                }
                if snare_on {
                    let env = (-t * 28.0).exp();
                    let noise = ((i as u32).wrapping_mul(1664525).wrapping_add(1013904223) >> 16) as f32
                        / 32768.0
                        - 1.0;
                    let body = (TAU * 190.0 * t).sin();
                    s += (noise * 0.65 + body * 0.35) * env * 0.40;
                }
                if bass_on {
                    let env = (-t * 9.0).exp();
                    s += (TAU * bass_f * t).sin() * env * 0.35;
                }
                if lead_on {
                    let env = (-t * 11.0).exp();
                    let tri = (TAU * lead_f * t).sin() + 0.25 * (TAU * lead_f * 2.0 * t).sin();
                    s += tri * env * 0.28;
                }
                mix[base + i] = s.clamp(-0.98, 0.98);
            }
        }

        let mut peak = 0.0_f32;
        let mut bands = [0.0_f32; 8];
        let band_chunk = (total_samples / 8).max(1);
        let mut pcm = Vec::with_capacity(total_samples);
        for (idx, &v) in mix.iter().enumerate() {
            let av = v.abs();
            if av > peak {
                peak = av;
            }
            let b = (idx / band_chunk).min(7);
            if av > bands[b] {
                bands[b] = av;
            }
            pcm.push((v * i16::MAX as f32).round() as i16);
        }

        let wav = encode_pcm16_wav_bytes(sample_rate, &pcm);
        self.last_wav_bytes = wav.len();
        self.last_peak = peak;
        self.spectrum_bands = bands;
        wav
    }

    pub fn synthesize_wav_and_publish(&mut self, db: &mut AssetDb) -> Vec<u8> {
        let wav = self.synthesize_wav();
        let bpm = self.bpm.clamp(40.0, 240.0);

        let mut meta = BTreeMap::new();
        meta.insert("format".into(), "wav_pcm16".into());
        meta.insert("sample_rate".into(), "22050".into());
        meta.insert("bpm".into(), format!("{bpm:.1}"));
        meta.insert("bytes".into(), wav.len().to_string());
        db.upsert(
            "audio://masters/track_01_master.wav",
            AssetKind::Audio,
            wav.clone(),
            meta,
        );

        wav
    }
}

#[derive(Debug, Clone, Default)]
pub struct StudioInteractiveState {
    pub cad: CadStudioState,
    pub geo: GeoStudioState,
    pub paint: TexturePaintCanvas,
    pub dev: DevWorkspaceState,
    pub audio: AudioPatternState,
}
