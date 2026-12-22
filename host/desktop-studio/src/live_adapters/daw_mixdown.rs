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

// The studio's script wiring that calls this adapter lands separately.
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use asset_db::AssetDb;
use audio_dsp::plugin::ClapPluginInstance;
use daw::project::{Point, Project, StemRender, Strip};

use crate::daw_mixdown_bridge::{
    DawMixdownError, DawMixdownReport, DawMixdownSpec, MAX_NAME_LEN, MAX_PROGRAM_SECS,
    MAX_STEM_GAIN_DB, MAX_STEMS, MIN_PROGRAM_SECS, MIN_STEM_GAIN_DB, MasterLimiterSpec, PcmAudio,
    SUPPORTED_FPS, StemSource, StemSpec, run_daw_mixdown_bridge, validate_safe_name,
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

/// Builds the mixdown spec for the song currently open in `workspace`.
pub fn live_mixdown_spec(
    workspace: &DawWorkspace,
    options: &LiveMixdownOptions,
) -> Result<LiveMixdown, DawMixdownError> {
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
    let program_frames = program_frames(project, options.fps)?;

    // Work on copies: neutral strips expose the audio ahead of the mapped controls.
    let bytes = project
        .save()
        .map_err(|e| song_err("copy the open song", e))?;
    let mut dry = load_copy(&bytes)?;
    let strips: Vec<(String, Strip)> = project
        .strips()
        .map(|(name, strip)| (name.to_string(), strip.clone()))
        .collect();
    let mut controls = Vec::with_capacity(stem_count);
    for (name, strip) in &strips {
        let gain_db = if strip.send.is_empty() {
            constant_gain(&strip.gain).and_then(bridge_gain_db)
        } else {
            // The echo tap is pre-fader, so one gain cannot stand for both paths.
            None
        };
        let mut neutral = strip.clone();
        neutral.pan = 0.0;
        neutral.mute = false;
        if gain_db.is_some() {
            neutral.gain.clear();
        }
        dry.set_strip(name, neutral)
            .map_err(|e| song_err(&format!("track {name:?}"), e))?;
        controls.push((name.clone(), strip.pan, gain_db.unwrap_or(0.0), strip.mute));
    }
    let render = render(workspace, &dry)?;
    refuse_silent_master(&render)?;
    let mut audio = render.tracks;

    if !project.aux_buses().is_empty() {
        let mut wet = load_copy(&bytes)?;
        for bus in project.aux_buses() {
            let gain_db = bridge_gain_db(bus.gain);
            let mut neutral = bus.clone();
            neutral.mute = false;
            if gain_db.is_some() {
                neutral.gain = 1.0;
            }
            wet.set_aux_bus(&bus.name, neutral)
                .map_err(|e| song_err(&format!("aux bus {:?}", bus.name), e))?;
            controls.push((bus.name.clone(), 0.0, gain_db.unwrap_or(0.0), bus.mute));
        }
        audio.extend(self::render(workspace, &wet)?.buses);
    }

    if audio.len() != controls.len()
        || audio
            .iter()
            .zip(&controls)
            .any(|((rendered, _), (name, ..))| rendered != name)
    {
        return Err(song_err("render", "stems do not match the song's tracks"));
    }
    if controls.iter().all(|&(_, _, _, mute)| mute) {
        return Err(invalid("every track in the open DAW song is muted"));
    }

    let mut used = BTreeSet::new();
    let mut sources = Vec::with_capacity(stem_count);
    let mut stems = Vec::with_capacity(stem_count);
    for ((source, pan, gain_db, mute), (_, samples)) in controls.into_iter().zip(audio) {
        let frames: Arc<[[f32; 2]]> = samples.iter().map(|f| f.map(|v| v as f32)).collect();
        stems.push(StemSpec {
            name: stem_name(&source, &mut used),
            source: StemSource::Pcm(PcmAudio {
                sample_rate: DAW_SAMPLE_RATE,
                frames,
            }),
            start_frame: 0,
            duration_frames: program_frames,
            pan,
            gain_db,
            fade_in_frames: 0,
            fade_out_frames: 0,
            eq_bands: Vec::new(),
            compressor: None,
            aux_send_gain: 0.0,
            mute,
        });
        sources.push(source);
    }

    let spec = DawMixdownSpec {
        name: options.name.clone(),
        sample_rate: DAW_SAMPLE_RATE,
        fps: options.fps,
        program_frames,
        bpm: workspace.bpm(),
        aux_delay_ms: 0.0,
        aux_feedback: 0.0,
        target_lufs: options.target_lufs,
        max_true_peak_dbtp: options.max_true_peak_dbtp,
        master_limiter: options.master_limiter,
        stems,
    };
    spec.validate()?;
    Ok(LiveMixdown { spec, sources })
}

/// Mixes the open song down through [`run_daw_mixdown_bridge`].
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

fn load_copy(bytes: &[u8]) -> Result<Project, DawMixdownError> {
    Project::load(bytes).map_err(|e| song_err("copy the open song", e))
}

/// Renders `project` with fresh instances of the workspace's CLAP plugins.
fn render(workspace: &DawWorkspace, project: &Project) -> Result<StemRender, DawMixdownError> {
    let mut plugins = Vec::new();
    for (track, id) in project.inserts() {
        let entry = workspace.catalog().get(id).ok_or_else(|| {
            song_err(
                &format!("track {track:?}"),
                format!("CLAP plugin {id:?} has not been discovered"),
            )
        })?;
        plugins.push(
            ClapPluginInstance::load(&entry.path)
                .map_err(|e| song_err(&format!("load CLAP plugin {id:?}"), e))?,
        );
    }
    project
        .render_bus_stems(plugins)
        .map_err(|e| song_err("render the open song", e))
}

/// The project does not expose its master strip, but a muted or zeroed master
/// is the only way audible stems render to digital silence.
fn refuse_silent_master(render: &StemRender) -> Result<(), DawMixdownError> {
    if render.master.iter().flatten().any(|&v| v != 0.0) {
        return Ok(());
    }
    let audible = (0..render.master.len()).any(|i| {
        let mut sum = [0.0_f64; 2];
        for (_, stem) in render.tracks.iter().chain(&render.buses) {
            sum[0] += stem[i][0];
            sum[1] += stem[i][1];
        }
        sum != [0.0; 2]
    });
    if audible {
        return Err(invalid(
            "the open DAW song's master is muted or at zero gain",
        ));
    }
    Ok(())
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
