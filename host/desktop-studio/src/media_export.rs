//! Offline Studio render. The frame index is the clock for both the timeline and the muxer.
//!
//! [`DesktopStudioApp::export_media_mp4`] waits for the movie.
//! [`DesktopStudioApp::start_mp4_export`] copies what the Media view shows and
//! runs the same render, encode and check on a worker. The movie is written to a
//! private folder and moved to its place once it is complete.
use super::{
    DesktopStudioApp, JsonValue, VIEWPORT_HEIGHT, VIEWPORT_WIDTH, VisBufferSceneSource,
    capability_pipeline, parse_json, resolve_studio_ffmpeg,
};
use crate::background_actions::{
    BackgroundAction, FileRevision, Publication, StagedFiles, StagingDir, StagingPlan, Step,
    asset_state, output_revision,
};
use crate::path_requests::{
    check_parent_folder, check_writable_target, target_exists, write_file_staged,
};
use crate::studio_shell::StudioId;
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};
use timeline::time::{Rate, TICKS_PER_SECOND, Time};
use timeline::view::TimelineView;

/// MP4 and MP4 AS both record this many frames of the viewport. The API
/// still accepts an explicit duration and rate independently of these buttons.
pub(crate) const REEL_FRAMES: usize = 30;
pub(crate) const DEFAULT_RATE: Rate = Rate { num: 15, den: 1 };
const RATE: usize = 22_050;
const REEL_URI: &str = "media://deliverables/reel_master.mp4";

#[derive(Debug, Clone, Copy)]
struct ExportClock {
    rate: Rate,
    frames: usize,
    step: Time,
    samples: usize,
}

impl ExportClock {
    fn new(frames: usize, rate: Rate) -> Result<Self, String> {
        if frames == 0 {
            return Err("MP4 export requires frames >= 1".into());
        }
        let step = Time::from_frames(1, rate).map_err(|_| "invalid MP4 frame rate")?;
        let duration = step
            .checked_mul(i64::try_from(frames).map_err(|_| "MP4 duration overflow")?)
            .map_err(|_| "MP4 duration overflow")?;
        let ticks = i128::from(TICKS_PER_SECOND);
        // Round the end of the reel once, nearest sample with ties upward.
        let samples = usize::try_from((i128::from(duration.0) * RATE as i128 + ticks / 2) / ticks)
            .map_err(|_| "MP4 audio duration overflow")?;
        if samples == 0 {
            return Err("invalid MP4 audio duration".into());
        }
        // Slow rates can turn even one frame into hours of decoded PCM.
        mediaio::limits::DecodeLimits::standard_4k().check_audio(
            2,
            RATE as u32,
            samples as u64,
            4,
        )?;
        Ok(Self {
            rate,
            frames,
            step,
            samples,
        })
    }

    fn fps(self) -> String {
        if self.rate.den == 1 {
            self.rate.num.to_string()
        } else {
            format!("{}/{}", self.rate.num, self.rate.den)
        }
    }

    fn position(self, start: Time, length: Time, index: usize) -> Time {
        let t = i128::from(start.0) + index as i128 * i128::from(self.step.0);
        Time(t.rem_euclid(i128::from(length.0)) as i64)
    }
}

/// Own the raw frames, audio and encoder output from their first write,
/// including when rendering stops before there is a complete movie.
struct MovieStage {
    folder: StagingDir,
    files: StagedFiles,
    // Handle-captured revisions of completed files. Checking against them
    // catches both path replacements and same-inode edits after writing.
    pinned: BTreeMap<PathBuf, FileRevision>,
}

impl MovieStage {
    fn new(folder: StagingDir) -> Self {
        Self {
            folder,
            files: StagedFiles::default(),
            pinned: BTreeMap::new(),
        }
    }

    fn create(&mut self, path: &Path) -> Result<&mut fs::File, String> {
        self.folder.check_owner()?;
        self.files
            .create(path)
            .map_err(|e| format!("create {}: {e}", path.display()))
    }

    /// Pin a completed file to its owned handle's revision and verify that the
    /// path still points to that same handle rather than a replacement.
    fn pin(&mut self, path: &Path) -> Result<FileRevision, String> {
        self.folder.check_owner()?;
        let revision = self.files.revision(path)?;
        if output_revision(path)?.as_ref() != Some(&revision) {
            return Err(format!("staged MP4 changed: {}", path.display()));
        }
        self.pinned.insert(path.to_owned(), revision.clone());
        Ok(revision)
    }

    fn check_pinned(
        &self,
        path: &Path,
        expected: &FileRevision,
        changed: &str,
    ) -> Result<(), String> {
        self.folder.check_owner()?;
        let owned = self.files.revision(path)?;
        if owned != *expected || output_revision(path)?.as_ref() != Some(expected) {
            return Err(changed.into());
        }
        Ok(())
    }

    fn check(&self) -> Result<(), String> {
        self.folder.check_owner()?;
        self.files.check("MP4")?;
        for (path, expected) in &self.pinned {
            let changed = format!("staged MP4 changed: {}", path.display());
            self.check_pinned(path, expected, &changed)?;
        }
        Ok(())
    }

    fn read_pinned(
        &self,
        path: &Path,
        expected: &FileRevision,
        changed: &str,
    ) -> Result<Vec<u8>, String> {
        self.check_pinned(path, expected, changed)?;
        let mut file = fs::File::open(path).map_err(|e| format!("read verified MP4: {e}"))?;
        let meta = file
            .metadata()
            .map_err(|e| format!("read verified MP4: {e}"))?;
        if FileRevision::from_file(&file).map_err(|e| format!("read verified MP4: {e}"))?
            != *expected
        {
            return Err(changed.into());
        }
        let len = usize::try_from(meta.len()).map_err(|_| "staged MP4 is too large")?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|e| format!("read verified MP4: {e}"))?;
        bytes.resize(len, 0);
        file.read_exact(&mut bytes)
            .map_err(|e| format!("read verified MP4: {e}"))?;
        if file
            .read(&mut [0u8; 1])
            .map_err(|e| format!("read verified MP4: {e}"))?
            != 0
            || FileRevision::from_file(&file).map_err(|e| format!("read verified MP4: {e}"))?
                != *expected
        {
            return Err(changed.into());
        }
        self.check_pinned(path, expected, changed)?;
        Ok(bytes)
    }

    fn published(&mut self, path: &Path) {
        self.pinned.remove(path);
        self.files.published(path);
    }

    fn cleanup(&mut self) -> Result<(), String> {
        self.folder.cleanup_with(|root| {
            self.files.remove_in(root);
            fs::remove_dir(root)
        })
    }
}

impl Drop for MovieStage {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

/// A complete, verified movie that is still in its private folder.
struct StagedMovie {
    path: PathBuf,
    bytes: Vec<u8>,
    clock: ExportClock,
    stage: MovieStage,
    revision: FileRevision,
}

impl StagedMovie {
    fn move_to(&mut self, dest: &Path) -> std::io::Result<()> {
        fs::rename(&self.path, dest)?;
        self.stage.published(&self.path);
        Ok(())
    }

    /// Check the exact bytes verified by the worker before publishing the
    /// file or recording its bytes as the current reel.
    fn check_contents(&self) -> Result<(), String> {
        let changed = "staged MP4 changed before publication";
        self.stage
            .check_pinned(&self.path, &self.revision, changed)?;
        let mut file = fs::File::open(&self.path).map_err(|e| format!("inspect MP4: {e}"))?;
        if FileRevision::from_file(&file).map_err(|e| format!("inspect MP4: {e}"))?
            != self.revision
        {
            return Err(changed.into());
        }
        let mut buf = [0u8; 64 * 1024];
        for expected in self.bytes.chunks(buf.len()) {
            let chunk = &mut buf[..expected.len()];
            file.read_exact(chunk)
                .map_err(|e| format!("check MP4: {e}"))?;
            if chunk != expected {
                return Err(changed.into());
            }
        }
        if file
            .read(&mut [0u8; 1])
            .map_err(|e| format!("check MP4: {e}"))?
            != 0
            || FileRevision::from_file(&file).map_err(|e| format!("check MP4: {e}"))?
                != self.revision
        {
            return Err(changed.into());
        }
        self.stage
            .check_pinned(&self.path, &self.revision, changed)?;
        Ok(())
    }
}

/// Copies fields of the app into a closure that sets them on another app.
macro_rules! copy_fields {
    ($app:expr, $($field:ident),+ $(,)?) => {{
        $(let $field = $app.$field.clone();)+
        move |app: &mut DesktopStudioApp| {
            $(app.$field = $field;)+
        }
    }};
}

impl DesktopStudioApp {
    /// Render the current Studio viewport at 15 frames per second.
    pub fn export_media_mp4(&mut self, out_path: &Path, frames: usize) -> Result<usize, String> {
        self.export_media_mp4_at_rate(out_path, frames, DEFAULT_RATE)
    }

    /// Sample animation, displayed tone and source-frame index from the media
    /// playhead at exact frame offsets, wrapping at the timeline end. The audible
    /// DSP pattern starts at output zero and is trimmed or padded with silence.
    /// This records the Studio viewport with its existing scene preview.
    /// The full stereo decode must fit the standard mediaio verification budget.
    pub fn export_media_mp4_at_rate(
        &mut self,
        out_path: &Path,
        frames: usize,
        rate: Rate,
    ) -> Result<usize, String> {
        let out_path = &self.named_path(out_path);
        let movie = self.render_movie_to(out_path, out_path, frames, rate)?;
        Ok(self.record_movie(movie))
    }

    /// The typed prompt can still lose a race for a new file after encoding.
    /// Do not record a temporary movie as the current reel.
    pub(crate) fn export_chosen_mp4(
        &mut self,
        path: &Path,
        frames: usize,
        parents: bool,
        overwrite: bool,
    ) -> Result<usize, String> {
        let movie = write_file_staged(path, parents, overwrite, |staged| {
            self.render_movie_to(staged, path, frames, DEFAULT_RATE)
        })?;
        Ok(self.record_movie(movie))
    }

    fn render_movie_to(
        &mut self,
        out_path: &Path,
        final_path: &Path,
        frames: usize,
        rate: Rate,
    ) -> Result<StagedMovie, String> {
        let clock = ExportClock::new(frames, rate)?;
        let sources = self.export_sources();
        sources.check_outputs([final_path])?;
        let ffmpeg = resolve_studio_ffmpeg()?;
        // Only publish a complete, verified file. A private staging directory also
        // prevents simultaneous exports from sharing raw frames or audio.
        let folder = StagingDir::create(StagingDir::path_beside(out_path, "export"))?;
        let undo_depth = self.media_history.depth();
        let mut movie = self.stage_movie(folder, &ffmpeg, clock, undo_depth, &|_, _| Ok(()))?;
        movie.check_contents()?;
        sources.check_outputs([final_path])?;
        movie
            .move_to(out_path)
            .map_err(|e| format!("publish MP4 {}: {e}", out_path.display()))?;
        Ok(movie)
    }

    /// Starts [`Self::export_media_mp4`] in the background and returns the job
    /// number. The movie shows the Media view as it is now, whatever is edited
    /// meanwhile. An existing file is replaced only by a complete movie.
    pub fn start_mp4_export(&mut self, out_path: &Path, frames: usize) -> Result<u64, String> {
        self.start_mp4_export_with_options(out_path, frames, true, true)
    }

    /// As [`Self::start_mp4_export`], for a path chosen in the path prompt.
    pub fn start_mp4_export_with_options(
        &mut self,
        out_path: &Path,
        frames: usize,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<u64, String> {
        let out_path = &self.named_path(out_path);
        self.check_action_free(BackgroundAction::ExportMp4)?;
        if !self.can_export_mp4_in_background() {
            return Err("Switch to Media to export an MP4 in the background".into());
        }
        let clock = ExportClock::new(frames, DEFAULT_RATE)?;
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        if !allow_overwrite && target_exists(out_path) {
            return Err(format!(
                "Target exists — refusing to overwrite {}",
                out_path.display()
            ));
        }
        let out_path = std::path::absolute(out_path).map_err(|e| format!("MP4 path: {e}"))?;
        let destination = output_revision(&out_path)?;
        let staging = StagingPlan::beside(&out_path, "export", create_missing_parents)?;
        self.export_sources().check_outputs([out_path.as_path()])?;
        self.verify_invariants()?;
        let show_scene = self.copy_media_scene()?;
        let undo_depth = self.media_history.depth();
        let recorded = asset_state(&self.workspace.context.doc.db, REEL_URI);
        let previous_bytes = self.workspace.interactive.media.last_mp4_bytes;
        self.start_action(BackgroundAction::ExportMp4, move |step| {
            let ffmpeg = resolve_studio_ffmpeg()?;
            step(0.02, "copying the scene")?;
            let mut scene = Self::new_cpu_preview();
            show_scene(&mut scene);
            let folder = staging.create()?;
            let mut movie = scene.stage_movie(folder, &ffmpeg, clock, undo_depth, step)?;
            Ok(Box::new(move |app: &mut Self| {
                // The worker already created any approved missing parents.
                // A removed or replaced one cannot be recreated here.
                movie.stage.folder.check_owner()?;
                write_file_staged(
                    &out_path,
                    false,
                    allow_overwrite && destination.is_some(),
                    |staged| {
                        movie.check_contents()?;
                        if allow_overwrite && output_revision(&out_path)? != destination {
                            return Err(format!(
                                "MP4 target changed before publication: {}",
                                out_path.display()
                            ));
                        }
                        // The user may have saved or bound the chosen file while encoding.
                        app.export_sources().check_outputs([out_path.as_path()])?;
                        movie
                            .move_to(staged)
                            .map_err(|e| format!("publish MP4 {}: {e}", out_path.display()))
                    },
                )?;
                let len = movie.bytes.len();
                let mut status = format!("MP4 exported ({len}B)");
                if let Err(warning) = movie.stage.cleanup() {
                    status.push_str(&format!(" (movie published, cleanup failed: {warning})"));
                }
                // A reel recorded since the start is newer than this one.
                if asset_state(&app.workspace.context.doc.db, REEL_URI) == recorded
                    && app.workspace.interactive.media.last_mp4_bytes == previous_bytes
                {
                    app.record_movie(movie);
                }
                Ok(Publication::Published(status))
            }))
        })
    }

    /// The worker copies what the Media view draws. The other views have live
    /// previews that cannot be copied.
    pub(crate) fn can_export_mp4_in_background(&self) -> bool {
        self.active_studio == StudioId::Media
    }

    /// Copies everything `compose_current_frame` and the timeline drivers read in
    /// the Media view. The result sets it on the worker's own app.
    fn copy_media_scene(&mut self) -> Result<impl FnOnce(&mut Self) + Send + 'static, String> {
        // The theme may have been changed since the last frame was drawn.
        self.sync_shell_appearance();
        let fields = copy_fields!(
            self,
            shell_appearance,
            active_studio,
            last_outcome,
            orbit_yaw,
            orbit_pitch,
            camera_zoom,
            camera_pan_offset,
            imported_focus,
            active_instanced_scene,
            paused,
            frame_index,
            adaptive_enabled,
            adaptive_viz,
            use_gpu_visbuffer,
            use_gpu_two_pass,
            gpu_backend_label,
            gpu_rgba_scratch,
            last_gpu_cut_stats,
            preview_warning,
            vis_scene_source,
            sculpt_mode,
            brush,
            sculpt_stamps,
            sculpt_refit_count,
            last_refit_us,
            placement_tool,
            placed_entities,
            selected_entity_id,
            playtest,
            active_biome,
            sun_angle_idx,
            mode_status,
            timeline_sample,
            hero_anim_phase,
            pen_pressure,
            pen_active,
            last_input_latency_ms,
            viewport_inspector,
            gi_grid,
            cut_config,
        );
        let live = &self.timeline_view;
        let mut timeline_view = TimelineView::new(
            live.timeline.clone(),
            live.zoom(),
            live.scroll(),
            live.size(),
        )
        .map_err(|e| format!("copy the timeline: {e:?}"))?;
        timeline_view.playhead = live.playhead;
        timeline_view.selection = live.selection;

        let workspace = &self.workspace;
        let (theme, theme_generation) = (workspace.theme, workspace.theme_generation);
        let (active_mode, panels) = (workspace.active_mode, workspace.panels.clone());
        let keymap = workspace.keymap.clone();
        let interactive = workspace.interactive.clone();
        let db = workspace.context.doc.db.clone();
        let dag = self
            .active_instanced_scene
            .is_none()
            .then(|| self.dag().clone());
        let imported = self.vis_scene_source == VisBufferSceneSource::ImportedMesh
            && self.imported_dag.is_some();
        Ok(move |app: &mut Self| {
            fields(app);
            app.timeline_view = timeline_view;
            app.workspace.theme = theme;
            app.workspace.theme_generation = theme_generation;
            app.workspace.keymap = keymap;
            app.workspace.active_mode = active_mode;
            app.workspace.panels = panels;
            app.workspace.interactive = interactive;
            app.workspace.context.doc.db = db;
            if let Some(dag) = dag {
                if imported {
                    app.imported_dag = Some(dag);
                } else {
                    app.mutable_grid.dag = dag;
                }
            }
        })
    }

    /// Renders, encodes and checks the movie in `folder`.
    fn stage_movie(
        &mut self,
        folder: StagingDir,
        ffmpeg: &Path,
        clock: ExportClock,
        undo_depth: usize,
        step: Step<'_>,
    ) -> Result<StagedMovie, String> {
        let samples = clock.samples;
        let raw = folder.file("frames.bgra");
        let wav = folder.file("pattern.wav");
        let movie = folder.file("reel.mp4");
        let mut stage = MovieStage::new(folder);
        let audio = capability_pipeline::execute_real_audio_dsp_wav(
            &mut self.workspace.interactive.audio.clone(),
            &mut asset_db::AssetDb::new(),
        )?;
        stage
            .create(&wav)?
            .write_all(&audio.wav_bytes)
            .map_err(|e| format!("write export audio: {e}"))?;
        stage.pin(&wav)?;
        let file = stage.create(&raw)?;
        self.render_media_frames(std::io::BufWriter::new(file), clock, undo_depth, step)?;
        stage.pin(&raw)?;

        step(0.75, "encoding")?;
        stage.check()?;
        // The MP4 muxer needs a seekable file. Give FFmpeg the exact handle
        // we created so it never opens or truncates a replacement by name.
        let encoded = stage
            .create(&movie)?
            .try_clone()
            .map_err(|e| format!("open MP4 output: {e}"))?;
        run(Command::new(ffmpeg)
            .args([
                "-v",
                "error",
                "-xerror",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "bgra",
                "-s",
                &format!("{VIEWPORT_WIDTH}x{VIEWPORT_HEIGHT}"),
                "-framerate",
                &clock.fps(),
                "-i",
            ])
            .arg(&raw)
            .arg("-i")
            .arg(&wav)
            .args([
                "-c:v",
                "libopenh264",
                "-rc_mode",
                "bitrate",
                // Keep small source-frame label changes legible at 720p.
                "-b:v",
                "4M",
                "-pix_fmt",
                "yuv420p",
                // Preserve the sRGB framebuffer transfer. Use limited-range
                // BT.709 for RGB→YUV and declare the same values on decode.
                "-vf",
                "scale=out_color_matrix=bt709:out_range=tv",
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "iec61966-2-1",
                "-color_range",
                "tv",
                // OpenH264 can drop the primaries and transfer from the SPS.
                "-bsf:v",
                "h264_metadata=colour_primaries=1:transfer_characteristics=13:matrix_coefficients=1:video_full_range_flag=0",
                "-af",
                &format!("apad,atrim=end_sample={samples}"),
                "-c:a",
                "aac",
                "-movie_timescale",
                &RATE.to_string(),
                "-f",
                "mp4",
                "fd:",
            ])
            .stdout(encoded))?;
        step(0.9, "checking the movie")?;
        // Capture the revision from the owned output handle before verifying
        // by path, so a replacement cannot be adopted as our encoded file.
        let revision = stage.pin(&movie)?;
        stage.check()?;
        verify_movie(ffmpeg, &movie, clock, &audio.wav_bytes)?;

        let bytes =
            stage.read_pinned(&movie, &revision, "staged MP4 changed during verification")?;
        Ok(StagedMovie {
            path: movie,
            bytes,
            clock,
            stage,
            revision,
        })
    }

    /// Makes a published movie the project's current reel. Returns its size.
    fn record_movie(&mut self, movie: StagedMovie) -> usize {
        let StagedMovie { bytes, clock, .. } = movie;
        let len = bytes.len();
        self.workspace.interactive.media.last_mp4_bytes = len;
        self.workspace.context.doc.db.upsert(
            REEL_URI,
            asset_db::AssetKind::Generic,
            bytes,
            [
                ("format".into(), "mp4_h264_aac".into()),
                ("frames".into(), clock.frames.to_string()),
                ("fps".into(), clock.fps()),
                ("audio_samples".into(), clock.samples.to_string()),
                ("bytes".into(), len.to_string()),
            ]
            .into(),
        );
        len
    }

    #[cfg(test)]
    fn write_media_frames(&mut self, writer: impl Write, clock: ExportClock) -> Result<(), String> {
        let undo_depth = self.media_history.depth();
        self.render_media_frames(writer, clock, undo_depth, &|_, _| Ok(()))
    }

    /// Writes raw frames in the selected theme. `undo_depth` is the number the
    /// Media panel shows, which a worker cannot take from its own empty history.
    fn render_media_frames(
        &mut self,
        mut writer: impl Write,
        clock: ExportClock,
        undo_depth: usize,
        step: Step<'_>,
    ) -> Result<(), String> {
        self.verify_invariants()?;
        self.sync_shell_appearance();
        let media = &self.workspace.interactive.media;
        let seconds = media.playhead_sec;
        let length_ticks = f64::from(media.timeline_len_sec) * TICKS_PER_SECOND as f64;
        if !seconds.is_finite()
            || !(0.0..=media.timeline_len_sec).contains(&seconds)
            || !(1.0..i64::MAX as f64).contains(&length_ticks)
        {
            return Err("invalid media transport for MP4 export".into());
        }
        let start = Time((f64::from(seconds) * TICKS_PER_SECOND as f64).round() as i64);
        let length = Time(length_ticks.round() as i64);
        let camera = self.compute_camera_view();
        let cut = if self.active_instanced_scene.is_some() {
            Default::default()
        } else {
            self.dag().select_cut(&camera, &self.cut_config)
        };
        let mut preview = super::StudioFramebuffer::new(VIEWPORT_WIDTH, VIEWPORT_HEIGHT);
        preview.set_chrome_palette(self.framebuffer.palette(), self.framebuffer.theme().clone());
        let saved = (
            self.timeline_view.playhead,
            self.timeline_sample,
            self.hero_anim_phase,
            std::mem::replace(&mut self.framebuffer, preview),
            std::mem::replace(&mut self.last_cut, cut),
        );
        // Render without stepping the live 60 Hz transport, camera, audio or playtest.
        let result = (|| {
            let mut row = Vec::with_capacity(VIEWPORT_WIDTH * 4);
            for i in 0..clock.frames {
                step(
                    0.1 + 0.65 * i as f32 / clock.frames as f32,
                    &format!("rendering frame {} of {}", i + 1, clock.frames),
                )?;
                let t = clock.position(start, length, i);
                // Seconds are a display value only. Feeding them back into the
                // drivers loses a source frame at e.g. 1 + 2/15 seconds.
                self.workspace.interactive.media.playhead_sec =
                    (t.0 as f64 / TICKS_PER_SECOND as f64) as f32;
                self.timeline_view.scrub_to(t);
                self.evaluate_live_timeline();
                self.timeline_sample.undo_depth = undo_depth;
                self.compose_current_frame(&camera);
                for pixels in self.framebuffer().pixels().chunks(VIEWPORT_WIDTH) {
                    row.clear();
                    for px in pixels {
                        row.extend_from_slice(&px.to_le_bytes());
                    }
                    writer
                        .write_all(&row)
                        .map_err(|e| format!("rawvideo write failed: {e}"))?;
                }
            }
            writer
                .flush()
                .map_err(|e| format!("rawvideo flush failed: {e}"))
        })();
        self.workspace.interactive.media.playhead_sec = seconds;
        (
            self.timeline_view.playhead,
            self.timeline_sample,
            self.hero_anim_phase,
            self.framebuffer,
            self.last_cut,
        ) = saved;
        result
    }
}

fn run(cmd: &mut Command) -> Result<Vec<u8>, String> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let output = cmd.output().map_err(|e| format!("run {name}: {e}"))?;
    if !output.status.success() || !output.stderr.is_empty() {
        return Err(format!(
            "{name} ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(output.stdout)
}

fn verify_timing(json: &JsonValue, clock: ExportClock) -> Result<(), String> {
    fn text<'a>(item: &'a JsonValue, key: &str) -> Option<&'a str> {
        item.get(key).and_then(JsonValue::as_str)
    }
    fn number(item: &JsonValue, key: &str) -> Result<u64, String> {
        item.get(key)
            .and_then(JsonValue::as_u64)
            .ok_or_else(|| format!("invalid MP4 {key}"))
    }
    fn ratio(item: &JsonValue, key: &str) -> Result<(u64, u64), String> {
        let (num, den) = text(item, key)
            .and_then(|s| s.split_once('/'))
            .ok_or_else(|| format!("missing MP4 {key}"))?;
        let positive = |n: &str| {
            n.parse::<u32>()
                .ok()
                .filter(|n| *n != 0)
                .map(u64::from)
                .ok_or_else(|| format!("invalid MP4 {key}"))
        };
        Ok((positive(num)?, positive(den)?))
    }
    let streams = json
        .get("streams")
        .and_then(JsonValue::as_array)
        .ok_or("missing MP4 streams")?;
    let stream = |codec: &str| {
        streams
            .iter()
            .find(|s| text(s, "codec_name") == Some(codec))
            .ok_or_else(|| format!("missing {codec} stream"))
    };
    let video = stream("h264")?;
    let audio = stream("aac")?;
    if text(video, "color_space") != Some("bt709")
        || text(video, "color_range") != Some("tv")
        || text(video, "color_primaries") != Some("bt709")
        || text(video, "color_transfer") != Some("iec61966-2-1")
    {
        return Err("expected limited BT.709 video with sRGB transfer".into());
    }
    if streams.len() != 2 || number(video, "start_pts")? != 0 || number(audio, "start_pts")? != 0 {
        return Err("expected two MP4 streams starting at zero".into());
    }
    let (num, den) = ratio(video, "avg_frame_rate")?;
    let (tb_num, tb_den) = ratio(video, "time_base")?;
    let ticks = tb_den * u64::from(clock.rate.den);
    let divisor = tb_num * u64::from(clock.rate.num);
    if num * u64::from(clock.rate.den) != den * u64::from(clock.rate.num) || ticks % divisor != 0 {
        return Err(format!(
            "unexpected MP4 cadence, expected {} fps",
            clock.fps()
        ));
    }
    let step = ticks / divisor;
    if step.checked_mul(clock.frames as u64) != Some(number(video, "duration_ts")?) {
        return Err(format!(
            "expected {} frames at {} fps",
            clock.frames,
            clock.fps()
        ));
    }
    if text(audio, "sample_rate") != Some("22050")
        || number(audio, "channels")? != 2
        || ratio(audio, "time_base")? != (1, RATE as u64)
        || number(audio, "duration_ts")? != clock.samples as u64
    {
        return Err(format!(
            "expected {} stereo AAC samples at {RATE} Hz",
            clock.samples
        ));
    }
    let frames = json
        .get("frames")
        .and_then(JsonValue::as_array)
        .ok_or("missing MP4 frames")?;
    let (mut index, mut sample) = (0, 0_u64);
    for frame in frames {
        let pts = number(frame, "pts")?;
        let duration = number(frame, "duration")?;
        match text(frame, "media_type") {
            Some("video")
                if index < clock.frames && pts == index as u64 * step && duration == step =>
            {
                index += 1
            }
            Some("audio")
                if pts == sample
                    && duration > 0
                    && duration == number(frame, "nb_samples")?
                    && duration <= clock.samples as u64 - sample =>
            {
                sample += duration
            }
            _ => {
                return Err(format!(
                    "invalid MP4 frame at PTS {pts} after {index} video frames and {sample} samples"
                ));
            }
        }
    }
    if index != clock.frames || sample != clock.samples as u64 {
        return Err(format!(
            "incomplete MP4, decoded {index} video frames and {sample} samples"
        ));
    }
    Ok(())
}

fn probe_movie(ffmpeg: &Path, movie: &Path) -> Result<JsonValue, String> {
    let probe = ffmpeg.with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    let fields = "stream=codec_name,avg_frame_rate,time_base,start_pts,duration_ts,sample_rate,channels,color_range,color_space,color_primaries,color_transfer:frame=media_type,pts,duration,nb_samples";
    let info = run(Command::new(probe)
        .args(["-v", "error", "-show_entries", fields, "-of", "json", "-i"])
        .arg(movie))?;
    parse_json(&String::from_utf8_lossy(&info)).map_err(|e| format!("invalid ffprobe output: {e}"))
}

fn verify_movie(ffmpeg: &Path, movie: &Path, clock: ExportClock, wav: &[u8]) -> Result<(), String> {
    verify_timing(&probe_movie(ffmpeg, movie)?, clock)?;

    // Decode the complete edit list. Trimming here would hide unwanted AAC padding.
    let source = mediaio::wav::decode_wav(wav, &mediaio::limits::DecodeLimits::standard_4k())
        .map_err(|e| format!("read export pattern: {e}"))?;
    let n = clock.samples;
    let pcm = run(Command::new(ffmpeg)
        .args(["-v", "error", "-xerror", "-i"])
        .arg(movie)
        .args(["-map", "0:a:0", "-f", "s16le", "pipe:1"]))?;
    if pcm.len() != n * 4 {
        return Err(format!(
            "expected {n} stereo samples, decoded {} bytes",
            pcm.len()
        ));
    }

    let mut energy = 0.0;
    let mut error = 0.0;
    let original = source
        .data
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .chain(std::iter::repeat([0; 2]));
    for (a, &b) in original.zip(pcm.as_chunks::<2>().0) {
        let expected = f64::from(i16::from_le_bytes(a));
        let decoded = f64::from(i16::from_le_bytes(b));
        energy += expected.powi(2);
        error += (expected - decoded).powi(2);
    }
    // Allow lossy coding noise and a small absolute floor for quiet or muted tracks.
    if error > 0.5 * energy + 32.0_f64.powi(2) * (2 * n) as f64 {
        return Err("decoded AAC does not match the timed source pattern".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_offsets_select_source_frames_and_tone_samples_without_seconds_roundtrip() {
        let mut app = DesktopStudioApp::new();
        app.select_studio(crate::studio_shell::StudioId::Media);
        app.workspace.interactive.media.scrub_to(1.);
        app.sync_timeline_playhead_from_media();
        let clock = ExportClock::new(3, DEFAULT_RATE).unwrap();
        let mut output = Vec::new();
        app.write_media_frames(&mut output, clock).unwrap();
        let t = clock.position(Time(TICKS_PER_SECOND), Time(16 * TICKS_PER_SECOND), 2);
        assert_eq!(t.to_samples(22_050).unwrap(), 24_990);
        app.timeline_view.scrub_to(t);
        app.evaluate_live_timeline();
        assert_eq!(app.timeline_sample.video_frame, 34);
        let tone = 0.35 * (std::f64::consts::TAU * 220.0 * 24_990.0 / 22_050.0).sin();
        assert!((app.timeline_sample.audio_sample - tone).abs() < 1e-10);
        assert!(
            (app.timeline_sample.anim_value - std::f64::consts::TAU * 17. / 240.).abs() < 1e-12
        );
        // Compare the actual third frame's visible driver labels to the exact
        // tick render and confirm that a one-frame displacement is detectable.
        let matches_label = |app: &DesktopStudioApp| {
            (296..312).all(|y| {
                (32..244).all(|x| {
                    let idx = y * VIEWPORT_WIDTH + x;
                    let offset = (2 * VIEWPORT_WIDTH * VIEWPORT_HEIGHT + idx) * 4;
                    app.framebuffer().pixels()[idx].to_le_bytes() == output[offset..offset + 4]
                })
            })
        };
        app.compose_current_frame(&app.compute_camera_view());
        assert!(matches_label(&app));
        app.timeline_sample.video_frame -= 1;
        app.compose_current_frame(&app.compute_camera_view());
        assert!(!matches_label(&app));
        let film = ExportClock::new(30, Rate::new(24, 1).unwrap()).unwrap();
        assert_eq!(
            film.position(
                Time(31 * TICKS_PER_SECOND / 2),
                Time(16 * TICKS_PER_SECOND),
                12
            ),
            Time(0)
        );
    }

    #[test]
    fn live_song_and_input_details_stay_out_of_reel_frames() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        let footer = |app: &mut DesktopStudioApp| {
            app.select_studio(StudioId::Media);
            app.step_and_render().unwrap();
            let positions = (693..706).flat_map(|y| (26..434).map(move |x| y * VIEWPORT_WIDTH + x));
            let window: Vec<_> = positions
                .clone()
                .flat_map(|i| app.framebuffer().pixels()[i].to_le_bytes())
                .collect();
            let mut raw = Vec::new();
            app.write_media_frames(&mut raw, ExportClock::new(1, DEFAULT_RATE).unwrap())
                .unwrap();
            let reel: Vec<_> = positions
                .flat_map(|i| &raw[4 * i..4 * i + 4])
                .copied()
                .collect();
            (window, reel)
        };
        let (before, original) = footer(&mut app);
        app.select_studio(StudioId::Audio);
        app.open_daw_workspace().unwrap();
        let (after, exported) = footer(&mut app);
        assert!(
            before != after,
            "the visible source must reflect the open song"
        );
        assert!(
            original == exported,
            "the live song details leaked into the reel"
        );
    }

    #[test]
    fn frames_use_the_selected_theme() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::Media);
        let clock = ExportClock::new(1, DEFAULT_RATE).unwrap();
        let mut dark = Vec::new();
        app.write_media_frames(&mut dark, clock).unwrap();
        // Changed on the workspace, as scripts do, and not drawn yet.
        app.workspace
            .set_theme(crate::studio_shell::StudioTheme::DaylightCad);
        let mut daylight = Vec::new();
        app.write_media_frames(&mut daylight, clock).unwrap();
        assert!(daylight != dark);

        app.sync_timeline_playhead_from_media();
        app.evaluate_live_timeline();
        let camera = app.compute_camera_view();
        app.last_cut = app.dag().select_cut(&camera, &app.cut_config);
        app.compose_current_frame(&camera);
        let shown: Vec<u8> = app
            .framebuffer()
            .pixels()
            .iter()
            .flat_map(|px| px.to_le_bytes())
            .collect();
        assert!(daylight == shown, "the reel must look like the window");
    }

    #[test]
    fn copied_instances_render_the_snapshot_even_after_a_source_change() {
        check_instance_snapshot(false);
    }

    #[test]
    fn copied_instances_keep_the_selected_biome_and_sun() {
        check_instance_snapshot(true);
    }

    fn check_instance_snapshot(relight: bool) {
        use adaptive_geom::{ClusterDag, DagScene, SourceMesh};

        let mut app = DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::Media);
        let mut instances = DagScene::new();
        let mut mesh = SourceMesh::icosphere(2, 1.);
        mesh.colors.fill([1.; 3]);
        let slot = instances.add_mesh("sphere", ClusterDag::build(&mesh));
        instances
            .add_instance_trs(3, slot, [4., 1., 5.], 0.6, 1.5, [0., 1., 0.])
            .unwrap();
        app.load_instanced_scene_to_visbuffer(instances);
        if relight {
            app.cycle_biome();
            app.cycle_sun_angle();
        }
        let clock = ExportClock::new(1, DEFAULT_RATE).unwrap();
        let mut expected = Vec::new();
        app.write_media_frames(&mut expected, clock).unwrap();
        let snapshot = app.copy_media_scene().unwrap();
        app.restore_terrain_to_visbuffer();
        let mut terrain = Vec::new();
        app.write_media_frames(&mut terrain, clock).unwrap();
        assert!(terrain != expected);

        let mut worker = DesktopStudioApp::new_cpu_preview();
        snapshot(&mut worker);
        assert_eq!(worker.sun_angle_idx, usize::from(relight));
        assert_eq!(worker.active_biome, app.active_biome);
        let scene = worker.active_instanced_scene.as_ref().unwrap();
        assert_eq!(scene.instances[0].color_tint, [0., 1., 0.]);
        let mut frames = Vec::new();
        worker.write_media_frames(&mut frames, clock).unwrap();
        assert!(
            frames == expected,
            "worker lost the preview source or its camera"
        );
    }

    /// The raw frames show what a lossy movie could hide.
    #[test]
    fn a_copied_scene_draws_the_same_frames() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::Media);
        app.set_theme(crate::studio_shell::StudioTheme::HighContrast);
        app.workspace.interactive.media.scrub_to(3.5);
        app.sync_timeline_playhead_from_media();
        app.execute_mode_ui_action(crate::modes_ui::ModeUiAction::MediaSplitClip)
            .unwrap();
        assert!(app.media_history.depth() > 0);
        app.orbit_yaw = 1.2;
        app.camera_pan_offset = [3.0, 1.0, -2.0];
        app.mode_status = "drawn in the frame".into();
        app.step_and_render().unwrap();

        let clock = ExportClock::new(2, DEFAULT_RATE).unwrap();
        let mut expected = Vec::new();
        app.write_media_frames(&mut expected, clock).unwrap();

        let undo_depth = app.media_history.depth();
        let show_scene = app.copy_media_scene().unwrap();
        // Later edits stay out of the copy.
        app.orbit_yaw = 0.0;
        app.workspace.interactive.media.scrub_to(9.0);
        app.set_theme(crate::studio_shell::StudioTheme::DaylightCad);
        let copied = std::thread::spawn(move || {
            let mut scene = DesktopStudioApp::new_cpu_preview();
            show_scene(&mut scene);
            let mut frames = Vec::new();
            scene
                .render_media_frames(&mut frames, clock, undo_depth, &|_, _| Ok(()))
                .map(|()| frames)
        })
        .join()
        .unwrap()
        .unwrap();
        assert!(copied == expected);
    }

    #[test]
    fn bar_end_and_reel_end_round_once() {
        let mut app = DesktopStudioApp::new();
        for (tempo, samples) in [(60., 88_200), (120., 44_100), (240., 22_050)] {
            let audio = &mut app.workspace.interactive.audio;
            audio.bpm = tempo;
            let pattern = capability_pipeline::execute_real_audio_dsp_wav(
                audio,
                &mut asset_db::AssetDb::new(),
            )
            .unwrap();
            assert_eq!(pattern.total_frames, samples);
        }
        for (frames, num, den, samples) in [
            (30, 15, 1, 44_100),
            (30, 24, 1, 27_563),
            (30, 30_000, 1001, 22_072),
            (1, 60, 1, 368),
        ] {
            assert_eq!(
                ExportClock::new(frames, Rate::new(num, den).unwrap())
                    .unwrap()
                    .samples,
                samples
            );
        }
        assert!(ExportClock::new(0, DEFAULT_RATE).is_err());
        assert!(ExportClock::new(usize::MAX, DEFAULT_RATE).is_err());
        let large = ExportClock::new(1, Rate::new(1, 3600).unwrap()).unwrap_err();
        assert!(large.contains("max_bytes"), "{large}");
        for rate in [
            Rate { num: 0, den: 1 },
            Rate { num: 1, den: 0 },
            Rate { num: 11, den: 1 },
        ] {
            assert!(ExportClock::new(30, rate).is_err());
        }
    }

    #[test]
    fn second_frame_write_failure_restores_the_live_timeline() {
        let mut app = DesktopStudioApp::new();
        app.select_studio(crate::studio_shell::StudioId::Media);
        app.workspace.interactive.media.playing = true;
        app.workspace.interactive.media.scrub_to(15.99);
        app.sync_timeline_playhead_from_media();
        let start = app.timeline_view.playhead;
        let sample = app.timeline_sample;
        let phase = app.hero_anim_phase;
        // Exactly one frame fits. The second frame wraps around the timeline
        // before the real slice writer runs out of capacity.
        let mut buf = vec![0; VIEWPORT_WIDTH * VIEWPORT_HEIGHT * 4];
        let prior = app.framebuffer().pixels().to_owned();
        let mut sink = buf.as_mut_slice();
        let error = app
            .write_media_frames(&mut sink, ExportClock::new(2, DEFAULT_RATE).unwrap())
            .unwrap_err();
        assert!(error.contains("rawvideo write"), "{error}");
        assert!(sink.is_empty());
        assert!(app.framebuffer().pixels() == prior);
        assert_eq!(app.timeline_view.playhead, start);
        assert_eq!(app.timeline_sample, sample);
        assert_eq!(app.hero_anim_phase, phase);
        assert_eq!(app.workspace.interactive.media.playhead_sec, 15.99);
        assert!(app.workspace.interactive.media.playing);
    }

    #[test]
    fn verified_single_frame_rejects_wrong_length_and_missing_cue() {
        let mut app = DesktopStudioApp::new();
        let path = std::env::temp_dir().join(format!("studio-muted-{}.mp4", std::process::id()));
        let ffmpeg = resolve_studio_ffmpeg().unwrap();
        let audible = capability_pipeline::execute_real_audio_dsp_wav(
            &mut app.workspace.interactive.audio.clone(),
            &mut asset_db::AssetDb::new(),
        )
        .unwrap();
        app.workspace.interactive.audio.track_muted = [true; 4];
        app.export_media_mp4(&path, 1).unwrap();
        // Perturb decoded frame positions without changing rate or duration.
        let info = probe_movie(&ffmpeg, &path).unwrap();
        let clock = ExportClock::new(1, DEFAULT_RATE).unwrap();
        verify_timing(&info, clock).unwrap();
        let mut untagged = info.clone();
        let JsonValue::Object(root) = &mut untagged else {
            panic!("ffprobe root")
        };
        let Some(JsonValue::Array(streams)) = root.get_mut("streams") else {
            panic!("missing streams")
        };
        let video = streams
            .iter_mut()
            .find(|s| s.get("codec_name").and_then(JsonValue::as_str) == Some("h264"));
        let Some(JsonValue::Object(fields)) = video else {
            panic!("missing video stream")
        };
        assert!(fields.remove("color_transfer").is_some());
        assert!(
            verify_timing(&untagged, clock)
                .unwrap_err()
                .contains("sRGB transfer")
        );
        for kind in ["video", "audio"] {
            let mut displaced = info.clone();
            let JsonValue::Object(root) = &mut displaced else {
                panic!("ffprobe root")
            };
            let Some(JsonValue::Array(frames)) = root.get_mut("frames") else {
                panic!("missing frames")
            };
            let frame = frames
                .iter_mut()
                .find(|f| f.get("media_type").and_then(JsonValue::as_str) == Some(kind))
                .unwrap();
            let JsonValue::Object(fields) = frame else {
                panic!("missing fields")
            };
            assert_eq!(
                fields.insert("pts".into(), JsonValue::Int(1)),
                Some(JsonValue::Int(0))
            );
            let failure = verify_timing(&displaced, clock).unwrap_err();
            assert!(failure.contains("invalid MP4 frame at PTS 1"), "{failure}");
        }
        let wrong_length = verify_movie(
            &ffmpeg,
            &path,
            ExportClock::new(2, DEFAULT_RATE).unwrap(),
            &audible.wav_bytes,
        )
        .unwrap_err();
        assert!(wrong_length.contains("expected 2 frames"), "{wrong_length}");
        let wrong_audio = verify_movie(
            &ffmpeg,
            &path,
            ExportClock::new(1, DEFAULT_RATE).unwrap(),
            &audible.wav_bytes,
        )
        .unwrap_err();
        assert!(
            wrong_audio.contains("timed source pattern"),
            "{wrong_audio}"
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn movie_stage_pins_revision_to_owned_handle_and_rejects_replacement() {
        let root = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "movie-stage-pin",
        );
        let stage_dir = root.join("stage");
        let mut stage = MovieStage::new(StagingDir::create(stage_dir.clone()).unwrap());
        let movie = stage.folder.file("reel.mp4");
        stage
            .create(&movie)
            .unwrap()
            .write_all(b"encoded-movie")
            .unwrap();

        let worker_copy = root.join("worker.mp4");
        fs::rename(&movie, &worker_copy).unwrap();
        fs::write(&movie, b"other-owners-replacement").unwrap();

        let err = stage.pin(&movie).unwrap_err();
        assert!(
            err.contains("staged MP4 changed") && err.contains("reel.mp4"),
            "{err}"
        );
        let replacement_rev = output_revision(&movie).unwrap().unwrap();
        assert_eq!(
            stage
                .check_pinned(&movie, &replacement_rev, "not owned")
                .unwrap_err(),
            "not owned"
        );

        drop(stage);
        assert_eq!(fs::read(&movie).unwrap(), b"other-owners-replacement");
        assert!(worker_copy.is_file());
        assert_eq!(fs::read_dir(&stage_dir).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn staged_movie_rejects_identical_byte_replacement_by_ownership() {
        let root = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "movie-stage-identical",
        );
        let stage_dir = root.join("stage");
        let mut stage = MovieStage::new(StagingDir::create(stage_dir.clone()).unwrap());
        let movie = stage.folder.file("reel.mp4");
        stage
            .create(&movie)
            .unwrap()
            .write_all(b"verified-mp4-bytes")
            .unwrap();
        let revision = stage.pin(&movie).unwrap();
        let bytes = stage
            .read_pinned(&movie, &revision, "changed during verification")
            .unwrap();
        assert_eq!(bytes, b"verified-mp4-bytes");

        let staged = StagedMovie {
            path: movie.clone(),
            bytes,
            clock: ExportClock::new(1, DEFAULT_RATE).unwrap(),
            stage,
            revision,
        };
        staged.check_contents().unwrap();

        let worker_copy = root.join("worker.mp4");
        fs::rename(&movie, &worker_copy).unwrap();
        fs::write(&movie, b"verified-mp4-bytes").unwrap();

        let publish_err = staged.check_contents().unwrap_err();
        assert!(
            publish_err.contains("changed before publication"),
            "{publish_err}"
        );
        let read_err = staged
            .stage
            .read_pinned(
                &staged.path,
                &staged.revision,
                "changed during verification",
            )
            .unwrap_err();
        assert_eq!(read_err, "changed during verification");

        drop(staged);
        assert_eq!(fs::read(&movie).unwrap(), b"verified-mp4-bytes");
        assert!(worker_copy.is_file());
        assert_eq!(fs::read_dir(&stage_dir).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stage_movie_rejects_same_inode_edits_to_frames_and_audio() {
        let root = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "movie-stage-input-edit",
        );
        let ffmpeg = resolve_studio_ffmpeg().unwrap();
        let clock = ExportClock::new(1, DEFAULT_RATE).unwrap();
        for (label, input_name, phase) in [
            ("wav-before-encode", "pattern.wav", "encoding"),
            ("raw-before-encode", "frames.bgra", "encoding"),
            ("wav-after-encode", "pattern.wav", "checking the movie"),
            ("raw-after-encode", "frames.bgra", "checking the movie"),
        ] {
            let mut app = DesktopStudioApp::new_cpu_preview();
            app.select_studio(StudioId::Media);
            let stage_dir = root.join(label);
            let target = stage_dir.join(input_name);
            let folder = StagingDir::create(stage_dir.clone()).unwrap();
            let err = app
                .stage_movie(folder, &ffmpeg, clock, 0, &|_, summary| {
                    if summary == phase {
                        #[cfg(unix)]
                        let before = {
                            use std::os::unix::fs::MetadataExt;
                            let meta = fs::symlink_metadata(&target).unwrap();
                            (meta.dev(), meta.ino())
                        };
                        // Overwrite in place without unlinking so the inode stays the same.
                        fs::write(&target, b"same-inode-edit").unwrap();
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::MetadataExt;
                            let meta = fs::symlink_metadata(&target).unwrap();
                            assert_eq!((meta.dev(), meta.ino()), before);
                        }
                    }
                    Ok(())
                })
                .err()
                .expect("same-inode input edit must be rejected");
            assert!(
                err.contains("staged MP4 changed") && err.contains(input_name),
                "{label}: {err}"
            );
            assert!(
                !stage_dir.exists(),
                "failed stage should clean up owned files for {label}"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stage_movie_rejects_replaced_reel_after_encoding_and_preserves_replacement() {
        let root = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "movie-stage-replaced-reel",
        );
        let ffmpeg = resolve_studio_ffmpeg().unwrap();
        let clock = ExportClock::new(1, DEFAULT_RATE).unwrap();
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::Media);

        let other = root.join("other.mp4");
        app.export_media_mp4(&other, 2).unwrap();
        let other_bytes = fs::read(&other).unwrap();

        let stage_dir = root.join("stage");
        let movie_path = stage_dir.join("reel.mp4");
        let held = root.join("worker.mp4");
        let folder = StagingDir::create(stage_dir.clone()).unwrap();
        let err = app
            .stage_movie(folder, &ffmpeg, clock, 0, &|_, summary| {
                if summary == "checking the movie" {
                    fs::rename(&movie_path, &held).unwrap();
                    fs::rename(&other, &movie_path).unwrap();
                }
                Ok(())
            })
            .err()
            .expect("replaced reel.mp4 must be rejected");
        assert!(
            err.contains("staged MP4 changed") && err.contains("reel.mp4"),
            "{err}"
        );
        assert_eq!(fs::read(&movie_path).unwrap(), other_bytes);
        assert!(held.is_file());
        assert_eq!(fs::read_dir(&stage_dir).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}
