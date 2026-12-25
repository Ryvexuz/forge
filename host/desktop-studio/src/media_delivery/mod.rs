//! Finished-video delivery for the Media studio: multi-track audio mixdown
//! ([`audio_mixdown`]), bounded-memory UHD streaming render ([`render_4k`]), the staged LGPL
//! ffmpeg H.264 movie sink ([`movie_sink`]) and the orchestrator that combines them with
//! SHA-256 and `ffprobe` A/V verification ([`deliver`]).
//!
//! The `media_deliver <out.mp4|out.mov> [start_frame end_frame]` script verb delivers the
//! current Media edit through [`DesktopStudioApp::deliver_media_4k`].

pub mod audio_mixdown;
pub mod deliver;
pub mod movie_sink;
pub mod render_4k;

use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::DesktopStudioApp;
use crate::media_workspace::{MediaWorkspaceConfig, workspace_from_studio};
use audio_mixdown::MixdownSpec;
use deliver::{DeliveryConfig, DeliveryJob, DeliveryReport};
use movie_sink::MovieAudioCodec;

/// Manifest written beside a delivered movie: `<stem>.manifest.json`.
#[must_use]
pub fn manifest_path_for(movie: &Path) -> PathBuf {
    let stem = movie
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "delivery".to_owned());
    movie.with_file_name(format!("{stem}.manifest.json"))
}

impl DesktopStudioApp {
    /// Delivers the current Media edit as a UHD 3840x2160 H.264 movie with the mixed audio of
    /// every audio clip (AAC in `.mp4`, PCM16 in `.mov`), then verifies it with `ffprobe` and
    /// writes `<stem>.manifest.json` beside it. `range` limits the delivered video frames.
    /// The movie and manifest appear only after verification passes.
    pub fn deliver_media_4k(
        &mut self,
        output: &Path,
        range: Option<Range<u64>>,
    ) -> Result<DeliveryReport, String> {
        let output = &self.named_path(output);
        let config = MediaWorkspaceConfig::LIVE;
        let ws = workspace_from_studio(&self.workspace.interactive.media, config)?;
        if ws.frame_count() == 0 {
            return Err("Media timeline is empty".into());
        }
        let mixdown = MixdownSpec::from_media_workspace(&ws)?;
        let codec = match output.extension().and_then(|e| e.to_str()) {
            Some(ext) if ext.eq_ignore_ascii_case("mov") => MovieAudioCodec::Pcm16,
            _ => MovieAudioCodec::Aac { bitrate_kbps: 256 },
        };
        let mut delivery = DeliveryConfig::uhd_4k(output, config.fps)
            .with_manifest_path(manifest_path_for(output))
            .with_audio_codec(codec);
        if let Some(range) = range {
            delivery = delivery.with_range(range);
        }
        let job = DeliveryJob::new(delivery)
            .map_err(|e| e.to_string())?
            .with_export_sources(self.export_sources());
        let mut percent = 0.0f32;
        let report = job
            .deliver(ws.edit(), ws.source().clone(), &mixdown, &mut |p| {
                percent = p.overall_percent;
            })
            .map_err(|e| e.to_string())?;
        self.mode_status = format!(
            "Delivered {} ({} frames, {:.0}%)",
            report.output_path.display(),
            report.movie.frames,
            percent
        );
        Ok(report)
    }

    /// `media_deliver <out> [start end]` script verb.
    pub(crate) fn media_deliver_command(&mut self, tokens: &[&str]) -> Result<String, String> {
        let (out, range) = match tokens {
            ["media_deliver", out] => (*out, None),
            ["media_deliver", out, start, end] => {
                let start: u64 = start
                    .parse()
                    .map_err(|_| format!("invalid start frame '{start}'"))?;
                let end: u64 = end
                    .parse()
                    .map_err(|_| format!("invalid end frame '{end}'"))?;
                (*out, Some(start..end))
            }
            _ => {
                return Err("usage: media_deliver <out.mp4|out.mov> [start_frame end_frame]".into());
            }
        };
        let report = self.deliver_media_4k(Path::new(out), range)?;
        let m = &report.manifest;
        Ok(format!(
            "frames={};size={}x{};video={};audio={};samples={};av_equal={};sha256={};manifest={}",
            m.frame_count,
            m.width,
            m.height,
            m.video_codec,
            m.audio_codec,
            m.audio_sample_count,
            m.av_duration_equal,
            m.sha256_hex,
            report
                .manifest_path
                .as_deref()
                .map_or_else(String::new, |p| p.display().to_string()),
        ))
    }
}
