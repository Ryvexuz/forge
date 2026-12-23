//! Build timelines with bound footage for live delivery and movie export.

use std::ops::Range;
use std::path::Path;

use asset_db::AssetDb;

use super::{LiveOutput, LiveRun, run_name};
use crate::DesktopStudioApp;
use crate::bridge_jobs::BridgeJobContext;
use crate::iw6_script::{clean, parse_f64};
use crate::live_adapters::media_delivery::{MediaDeliveryOptions, deliver_media_workspace};
use crate::media_delivery::audio_mixdown::MixdownSpec;
use crate::media_delivery::deliver::{DeliveryConfig, DeliveryJob, DeliveryReport};
use crate::media_delivery::manifest_path_for;
use crate::media_delivery::movie_sink::MovieAudioCodec;
use crate::media_workspace::{MediaWorkspace, MediaWorkspaceConfig, workspace_with_footage};
use crate::nle_delivery_bridge;
use crate::verb_registry;

pub(super) fn prepare_media_delivery(
    app: &DesktopStudioApp,
    name: &str,
    target_lufs: Option<&&str>,
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    nle_delivery_bridge::validate_delivery_name(&name).map_err(|e| e.to_string())?;
    let mut options = MediaDeliveryOptions::ebu_r128(&name);
    if let Some(target) = target_lufs {
        options.target_lufs = parse_f64(target, "target_lufs")?;
    }
    let mut workspace = media_timeline_copy(app)?;
    Ok(LiveRun {
        area: "media",
        name,
        bridge: Box::new(move |ctx, dir, db| {
            run_media_delivery(ctx, &mut workspace, &options, dir, db)
        }),
    })
}

/// A copy of the media timeline that a worker can render. It is built from the
/// Media Studio clip list, as opening the project does. An open media workspace
/// adds its format, grade, display transform and title. Clips bound to a file
/// play it.
fn media_timeline_copy(app: &DesktopStudioApp) -> Result<MediaWorkspace, String> {
    let Some(open) = app.media_workspace() else {
        return footage_timeline(app, MediaWorkspaceConfig::LIVE);
    };
    let mut copy = footage_timeline(app, open.config())?;
    copy.set_grade(open.grade())?;
    copy.set_display(open.display().clone())?;
    if let (Some(title), Some(start_sec)) = (open.title_comp(), open.title_start_sec()) {
        copy.set_title(title.clone(), start_sec)?;
    }
    Ok(copy)
}

/// The media clip list as a timeline that plays bound files. Fails when one of
/// them is missing or cannot be decoded.
fn footage_timeline(
    app: &DesktopStudioApp,
    config: MediaWorkspaceConfig,
) -> Result<MediaWorkspace, String> {
    if let Some(problem) = app.media_footage().into_iter().find_map(|f| f.problem) {
        return Err(problem.to_string());
    }
    let media = &app.workspace.interactive.media;
    let bound = app.media_import.bindings(&media.clips);
    workspace_with_footage(media, config, &bound, &app.media_import.access)
}

fn run_media_delivery(
    ctx: &BridgeJobContext<'_>,
    workspace: &mut MediaWorkspace,
    options: &MediaDeliveryOptions,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    ctx.live_step(0.1, "rendering the timeline and mix")?;
    let out = deliver_media_workspace(workspace, options, dir, db).map_err(|e| e.to_string())?;
    ctx.live_step(0.8, "collecting delivery artifacts")?;
    let uri = |role: &str| out.artifact(role).map_or("", |a| a.uri.as_str());
    Ok(LiveOutput {
        reply: format!(
            "manifest={};edl={};events={};frames={};lufs={:.2}",
            uri("manifest"),
            uri("edl"),
            out.events.len(),
            out.program_frames,
            out.loudness.integrated_lufs
        ),
        status: format!(
            "Live delivery {}: {} events, {} frames",
            out.name,
            out.events.len(),
            out.program_frames
        ),
        files: out
            .artifacts
            .into_iter()
            .map(|artifact| (artifact.uri, artifact.path))
            .collect(),
    })
}

impl DesktopStudioApp {
    /// `media_deliver <out> [start end]`, playing the files clips are bound to.
    ///
    /// [`Self::deliver_media_4k`] renders generated content only, so it handles
    /// timelines without bound clips.
    pub(crate) fn deliver_media_movie(&mut self, tokens: &[&str]) -> Result<String, String> {
        if self.media_footage().is_empty() {
            return self.media_deliver_command(tokens);
        }
        let frame = |what: &str, text: &str| {
            text.parse::<u64>()
                .map_err(|_| format!("invalid {what} frame '{text}'"))
        };
        let (out, range) = match tokens {
            [_, out] => (*out, None),
            [_, out, start, end] => (*out, Some(frame("start", start)?..frame("end", end)?)),
            _ => {
                let usage = verb_registry::find("media_deliver").map_or("", |spec| spec.usage);
                return Err(format!("usage: {usage}"));
            }
        };
        let report = self.deliver_footage_movie(Path::new(out), range)?;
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

    /// As [`Self::deliver_media_4k`], from a timeline that plays bound files.
    fn deliver_footage_movie(
        &mut self,
        output: &Path,
        range: Option<Range<u64>>,
    ) -> Result<DeliveryReport, String> {
        let config = MediaWorkspaceConfig::LIVE;
        let timeline = footage_timeline(self, config)?;
        if timeline.frame_count() == 0 {
            return Err("Media timeline is empty".into());
        }
        let mixdown = MixdownSpec::from_media_workspace(&timeline)?;
        let codec = match output.extension() {
            Some(ext) if ext.eq_ignore_ascii_case("mov") => MovieAudioCodec::Pcm16,
            _ => MovieAudioCodec::Aac { bitrate_kbps: 256 },
        };
        let mut delivery = DeliveryConfig::uhd_4k(output, config.fps)
            .with_manifest_path(manifest_path_for(output))
            .with_audio_codec(codec);
        if let Some(range) = range {
            delivery = delivery.with_range(range);
        }
        let report = DeliveryJob::new(delivery)
            .and_then(|job| {
                job.deliver(
                    timeline.edit(),
                    timeline.source().clone(),
                    &mixdown,
                    &mut |_| {},
                )
            })
            .map_err(|e| e.to_string())?;
        self.mode_status = format!(
            "Delivered {} ({} frames)",
            report.output_path.display(),
            report.movie.frames
        );
        Ok(report)
    }

    /// Every media clip with the file it plays, for the `media_footage` verb.
    pub(crate) fn media_footage_report(&self) -> String {
        let footage = self.media_footage();
        let clips = &self.workspace.interactive.media.clips;
        let mut reply = format!("clips={};bound={}", clips.len(), footage.len());
        for clip in clips {
            let kind = if clip.track == 0 { "video" } else { "audio" };
            let content = match footage.iter().find(|f| f.clip_id == clip.id) {
                None => "generated".to_owned(),
                Some(bound) => {
                    let mut text = clean(&bound.footage.path.display().to_string());
                    if let Some(problem) = &bound.problem {
                        text.push_str(&format!(" ({})", clean(&problem.to_string())));
                    }
                    text
                }
            };
            reply.push_str(&format!(
                ";{}:{kind}:{}={content}",
                clip.id,
                clean(&clip.name)
            ));
        }
        reply
    }
}
