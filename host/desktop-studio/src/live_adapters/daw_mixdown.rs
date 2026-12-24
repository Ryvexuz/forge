//! Adapts the DAW workspace song to the mixdown bridge.
//!
//! [`live_mixdown_spec`] maps every take, MIDI track and aux bus return of an
//! open [`DawWorkspace`] onto one [`StemSource::Pcm`] stem, in the project's own
//! stem order. The audio comes from the project's renderer (trims, placement,
//! built-in synth and CLAP inserts included) with the strip controls left
//! neutral, so pan, mute and constant gains stay visible as stem settings:
//!
//! * a constant gain becomes the stem's `gain_db`;
//! * an automated gain, a gain outside the bridge's dB range (including zero)
//!   and any strip with its own echo send are rendered into the PCM, and the
//!   stem's `gain_db` stays `0.0`;
//! * bus returns are fed by the tracks' real strips, so a muted track also
//!   sends nothing.
//!
//! The project has no solo control, so there is none to map. The master gain
//! has no effect on the delivery because the bridge normalizes the master to
//! `target_lufs`; a silenced master is refused.
//!
//! The song itself is never modified.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use asset_db::AssetDb;
use audio_dsp::plugin::{ClapPluginInstance, PluginIdentity};
use daw::project::{Point, Project};

use crate::daw_mixdown_bridge::{
    DawMixdownError, DawMixdownReport, DawMixdownSpec, MAX_NAME_LEN, MAX_PROGRAM_SECS,
    MAX_STEM_GAIN_DB, MAX_STEMS, MAX_TOTAL_STEM_FRAMES, MIN_PROGRAM_SECS, MIN_STEM_GAIN_DB,
    MasterLimiterSpec, PcmAudio, SUPPORTED_FPS, StemSource, StemSpec, run_daw_mixdown_bridge,
    validate_safe_name,
};
use crate::daw_workspace::{DAW_SAMPLE_RATE, DawWorkspace};

/// Delivery settings the song does not hold itself.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveMixdownOptions {
    /// Path-safe delivery name.
    pub name: String,
    /// Timeline frame rate of the delivery.
    pub fps: u32,
    /// Integrated loudness target of the master in LUFS.
    pub target_lufs: f64,
    /// True-peak ceiling of the master in dBTP.
    pub max_true_peak_dbtp: f64,
    /// Optional master lookahead limiter.
    pub master_limiter: Option<MasterLimiterSpec>,
}

impl LiveMixdownOptions {
    /// 25 fps, -16 LUFS under -1 dBTP, with the bridge demo's master limiter.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            fps: 25,
            target_lufs: -16.0,
            max_true_peak_dbtp: -1.0,
            master_limiter: Some(MasterLimiterSpec {
                ceiling_db: -1.0,
                release_ms: 50.0,
                lookahead_samples: 64,
            }),
        }
    }
}

/// A validated bridge spec built from the open song.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveMixdown {
    pub spec: DawMixdownSpec,
    /// Song track or bus name behind each entry of `spec.stems`.
    pub sources: Vec<String>,
}

fn invalid(msg: impl Into<String>) -> DawMixdownError {
    DawMixdownError::InvalidSpec(msg.into())
}

fn song_err(what: &str, e: impl std::fmt::Display) -> DawMixdownError {
    DawMixdownError::DawSession(format!("{what}: {e}"))
}

/// Builds the mixdown spec for the song currently open in this workspace.
pub fn live_mixdown_spec(
    workspace: &DawWorkspace,
    options: &LiveMixdownOptions,
) -> Result<LiveMixdown, DawMixdownError> {
    MixdownPlan::capture(workspace, options)?.render(workspace.project(), |_, _| Ok(()))
}

/// Capture only the trusted catalog bindings actually used by this song.
/// Loaded CLAP objects never cross threads. As for a DAW bounce, the rendering
/// thread creates, uses and drops its own instances.
#[derive(PartialEq)]
pub(crate) struct InsertBinding {
    path: PathBuf,
    identity: PluginIdentity,
    revision: InsertRevision,
}

/// Recheck the file selected at submission before loading it on the worker.
/// This detects stale queued input. It cannot lock out an external writer.
#[derive(PartialEq)]
struct InsertRevision {
    id: foundation::file_id::FileId,
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    ctime: (i64, i64),
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

fn insert_revision(path: &Path) -> Result<InsertRevision, DawMixdownError> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    let failed = |e| song_err(&format!("inspect CLAP plugin {}", path.display()), e);
    let file = std::fs::File::open(path).map_err(failed)?;
    let meta = file.metadata().map_err(failed)?;
    let id = foundation::file_id::FileId::from_file(&file).map_err(failed)?;
    Ok(InsertRevision {
        id,
        len: meta.len(),
        modified: meta.modified().map_err(failed)?,
        #[cfg(unix)]
        ctime: (meta.ctime(), meta.ctime_nsec()),
        #[cfg(not(unix))]
        created: meta.created().ok(),
    })
}

/// The catalog entries and files used by this song, in insert order. Checking
/// them again before publication needs no new CLAP instances or audio buffers.
pub(crate) fn capture_inserts(
    workspace: &DawWorkspace,
) -> Result<Vec<InsertBinding>, DawMixdownError> {
    let mut inserts = Vec::new();
    for (track, id) in workspace.project().inserts() {
        let entry = workspace.catalog().get(id).ok_or_else(|| {
            song_err(
                &format!("track {track:?}"),
                format!("CLAP plugin {id:?} has not been discovered"),
            )
        })?;
        let path = std::path::absolute(&entry.path)
            .map_err(|e| song_err(&format!("locate CLAP plugin {id:?}"), e))?;
        inserts.push(InsertBinding {
            revision: insert_revision(&path)?,
            path,
            identity: entry.identity.clone(),
        });
    }
    Ok(inserts)
}

/// Bounded value settings carried alongside a shared immutable song.
pub(crate) struct MixdownPlan {
    spec: DawMixdownSpec,
    inserts: Vec<InsertBinding>,
}

impl MixdownPlan {
    pub(crate) fn capture(
        workspace: &DawWorkspace,
        options: &LiveMixdownOptions,
    ) -> Result<Self, DawMixdownError> {
        validate_safe_name("mixdown name", &options.name)?;
        let project = workspace.project();
        let stem_count = project.strips().count() + project.aux_buses().len();
        if project.strips().next().is_none() {
            return Err(invalid("the open DAW song has no tracks to mix down"));
        }
        if stem_count > MAX_STEMS {
            return Err(invalid(format!(
                "the open DAW song has {stem_count} tracks and buses; the mixdown bridge takes at most {MAX_STEMS}"
            )));
        }
        let spec = DawMixdownSpec {
            name: options.name.clone(),
            sample_rate: DAW_SAMPLE_RATE,
            fps: options.fps,
            program_frames: program_frames(project, options.fps)?,
            bpm: workspace.bpm(),
            aux_delay_ms: 0.0,
            aux_feedback: 0.0,
            target_lufs: options.target_lufs,
            max_true_peak_dbtp: options.max_true_peak_dbtp,
            master_limiter: options.master_limiter,
            stems: Vec::new(),
        };
        let samples_per_frame = spec.validate_program_settings()?;
        // Include padding to the next whole video frame. Enforce the existing
        // delivery budget before allocating even the first floating-point stem.
        let samples = spec.program_frames * samples_per_frame * stem_count as u64;
        if samples > MAX_TOTAL_STEM_FRAMES {
            return Err(invalid(format!(
                "total stem sample frames {samples} exceeds cap {MAX_TOTAL_STEM_FRAMES}"
            )));
        }
        if workspace.master_mute() || workspace.master_gain() == 0.0 {
            return Err(invalid(
                "the open DAW song's master is muted or at zero gain",
            ));
        }
        if project.strips().all(|(_, strip)| strip.mute)
            && project.aux_buses().iter().all(|bus| bus.mute)
        {
            return Err(invalid("every track in the open DAW song is muted"));
        }
        Ok(Self {
            spec,
            inserts: capture_inserts(workspace)?,
        })
    }

    pub(crate) fn render(
        self,
        project: &Project,
        mut progress: impl FnMut(f32, &'static str) -> Result<(), String>,
    ) -> Result<LiveMixdown, DawMixdownError> {
        let Self { mut spec, inserts } = self;
        let mut plugins = Vec::with_capacity(inserts.len());
        for binding in inserts {
            progress(0.02, "loading DAW inserts").map_err(DawMixdownError::DawSession)?;
            let id = &binding.identity.id;
            if insert_revision(&binding.path)? != binding.revision {
                return Err(song_err(
                    "render",
                    format!("CLAP plugin {id:?} changed while queued"),
                ));
            }
            let plugin = ClapPluginInstance::load(&binding.path)
                .map_err(|e| song_err(&format!("load CLAP plugin {id:?}"), e))?;
            if plugin.identity() != &binding.identity {
                return Err(song_err(
                    "render",
                    format!("discovered CLAP plugin {id:?} changed"),
                ));
            }
            plugins.push(plugin);
        }

        let stem_count = project.strips().count() + project.aux_buses().len();
        let mut controls = Vec::with_capacity(stem_count);
        for (name, strip) in project.strips() {
            let gain_db = if strip.send.is_empty() {
                constant_gain(&strip.gain).and_then(bridge_gain_db)
            } else {
                // A single fader cannot represent the direct and pre-fader echo paths.
                None
            };
            controls.push((name, strip.pan, gain_db, strip.mute));
        }
        for bus in project.aux_buses() {
            controls.push((bus.name.as_str(), 0., bridge_gain_db(bus.gain), bus.mute));
        }
        let external_gain: Vec<_> = controls.iter().map(|(_, _, g, _)| g.is_some()).collect();
        let audio = project
            .render_mixdown_stems(
                plugins,
                &external_gain,
                |done, total| {
                    progress(
                        0.04 + 0.32 * done as f32 / total as f32,
                        "rendering DAW tracks and aux returns",
                    )
                },
                |name, samples| {
                    let frames: Arc<[[f32; 2]]> =
                        samples.into_iter().map(|f| f.map(|v| v as f32)).collect();
                    (name.to_owned(), frames)
                },
            )
            .map_err(|e| song_err("render the open song", e))?;
        if audio.len() != controls.len()
            || audio
                .iter()
                .zip(&controls)
                .any(|((name, _), (source, ..))| name != *source)
        {
            return Err(song_err("render", "stems do not match the song's tracks"));
        }

        let mut used = BTreeSet::new();
        let mut sources = Vec::with_capacity(stem_count);
        spec.stems.reserve(stem_count);
        for ((source, pan, gain_db, mute), (_, frames)) in controls.into_iter().zip(audio) {
            spec.stems.push(StemSpec {
                name: stem_name(source, &mut used),
                source: StemSource::Pcm(PcmAudio {
                    sample_rate: DAW_SAMPLE_RATE,
                    frames,
                }),
                start_frame: 0,
                duration_frames: spec.program_frames,
                pan,
                gain_db: gain_db.unwrap_or(0.),
                fade_in_frames: 0,
                fade_out_frames: 0,
                eq_bands: Vec::new(),
                compressor: None,
                aux_send_gain: 0.0,
                mute,
            });
            sources.push(source.to_owned());
        }
        progress(0.38, "checking DAW delivery settings").map_err(DawMixdownError::DawSession)?;
        spec.validate()?;
        Ok(LiveMixdown { spec, sources })
    }
}

/// Mixes the open song down through [`run_daw_mixdown_bridge`].
#[allow(dead_code)]
pub fn run_live_daw_mixdown(
    workspace: &DawWorkspace,
    options: &LiveMixdownOptions,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<DawMixdownReport, DawMixdownError> {
    let live = live_mixdown_spec(workspace, options)?;
    run_daw_mixdown_bridge(&live.spec, out_dir, db)
}

/// Song length in video frames, rounded up so no audio is cut.
fn program_frames(project: &Project, fps: u32) -> Result<u64, DawMixdownError> {
    if !SUPPORTED_FPS.contains(&fps) {
        return Err(invalid(format!(
            "fps {fps} unsupported (expected one of {SUPPORTED_FPS:?})"
        )));
    }
    let samples = project
        .duration()
        .to_samples(i64::from(DAW_SAMPLE_RATE))
        .ok()
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| invalid("the open DAW song has an invalid duration"))?;
    let rate = u64::from(DAW_SAMPLE_RATE);
    if !(MIN_PROGRAM_SECS * rate..=MAX_PROGRAM_SECS * rate).contains(&samples) {
        return Err(invalid(format!(
            "the open DAW song lasts {:.3} s; the mixdown bridge takes {MIN_PROGRAM_SECS}..={MAX_PROGRAM_SECS} s",
            samples as f64 / rate as f64
        )));
    }
    Ok(samples.div_ceil(rate / u64::from(fps)))
}

/// The lane's single value, or `None` when the gain moves over time.
fn constant_gain(points: &[Point]) -> Option<f64> {
    let Some(first) = points.first() else {
        return Some(1.0);
    };
    points
        .iter()
        .all(|p| p.value == first.value)
        .then_some(first.value)
}

/// A linear gain in dB, or `None` when the bridge's stem gain cannot hold it.
fn bridge_gain_db(gain: f64) -> Option<f64> {
    let db = 20.0 * gain.log10();
    (MIN_STEM_GAIN_DB..=MAX_STEM_GAIN_DB)
        .contains(&db)
        .then_some(db)
}

/// Path-safe stem name for a free-form track name. Names that would collide,
/// also on case-insensitive filesystems, get a numeric suffix in track order.
fn stem_name(track: &str, used: &mut BTreeSet<String>) -> String {
    let mut base: String = track
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(MAX_NAME_LEN)
        .collect();
    if validate_safe_name("stem name", &base).is_err() {
        base.insert_str(0, "track_");
        base.truncate(MAX_NAME_LEN);
    }
    let mut name = base.clone();
    let mut n = 2;
    while !used.insert(name.to_ascii_lowercase()) {
        let suffix = format!("_{n}");
        name = format!(
            "{}{suffix}",
            &base[..base.len().min(MAX_NAME_LEN - suffix.len())]
        );
        n += 1;
    }
    name
}
