//! Adapts the media timeline to the NLE delivery bridge.
//!
//! [`deliver_media_workspace`] hands the open [`MediaWorkspace`] edit to
//! [`run_live_nle_delivery`]: the EDL comes from its timeline, the poster from
//! [`MediaWorkspace::render_frame`] (grade, display transform and title
//! included) and the WAV from [`MediaWorkspace::mixer`].
//!
//! The workspace stores no clip or reel names, so both are derived from ids:
//! clips are `clip_<id>` and reels are the asset id as eight hex digits, which
//! always fits a CMX 3600 reel and never maps two assets to one reel.

use std::path::Path;

use asset_db::AssetDb;
use nle::FrameSource;

use crate::media_workspace::MediaWorkspace;
use crate::nle_delivery_bridge::{
    LiveDeliveryInput, NleDeliveryError, NleDeliveryReport, RenderedFrame, run_live_nle_delivery,
};

/// Delivery settings the workspace itself does not hold.
#[allow(dead_code)] // Called once the delivery verb is wired.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaDeliveryOptions {
    /// Delivery name; used for the output directory, file names and EDL title.
    pub name: String,
    /// Integrated-loudness target in LUFS.
    pub target_lufs: f64,
    /// True-peak ceiling in dBTP.
    pub max_true_peak_dbtp: f64,
}

#[allow(dead_code)] // Called once the delivery verb is wired.
impl MediaDeliveryOptions {
    /// EBU R 128 programme loudness: -23 LUFS under a -1 dBTP ceiling.
    pub fn ebu_r128(name: &str) -> Self {
        Self {
            name: name.to_string(),
            target_lufs: -23.0,
            max_true_peak_dbtp: -1.0,
        }
    }
}

/// CMX 3600 reel name of a workspace asset.
#[allow(dead_code)] // Called once the delivery verb is wired.
pub fn reel_name(asset_id: u32) -> String {
    format!("{asset_id:08X}")
}

/// Delivers the workspace's current edit into `<out_dir>/<name>/` and `db`.
/// The edit is unchanged; nothing is written or registered on error.
#[allow(dead_code)] // Called once the delivery verb is wired.
pub fn deliver_media_workspace<S: FrameSource + Clone + Send + 'static>(
    workspace: &mut MediaWorkspace<S>,
    options: &MediaDeliveryOptions,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<NleDeliveryReport, NleDeliveryError> {
    let config = workspace.config();
    let timeline = workspace.edit().clone();
    let clips = &timeline.state().clips;
    let clip_names = clips.keys().map(|&id| (id, format!("clip_{id}"))).collect();
    let reels = clips
        .values()
        .map(|c| (c.asset_id, reel_name(c.asset_id)))
        .collect();
    let input = LiveDeliveryInput {
        name: options.name.clone(),
        width: config.width,
        height: config.height,
        target_lufs: options.target_lufs,
        max_true_peak_dbtp: options.max_true_peak_dbtp,
        mixer: workspace.mixer().map_err(NleDeliveryError::Audio)?,
        clip_names,
        reels,
        timeline,
    };
    run_live_nle_delivery(
        input,
        |index| {
            let frame = workspace.render_frame(index)?;
            Ok(RenderedFrame {
                index: frame.index,
                width: frame.width,
                height: frame.height,
                rgba: frame.rgba,
            })
        },
        out_dir,
        db,
    )
}
