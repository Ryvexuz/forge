//! Audio, video and delivery: one program, so the Studio is linked into it once.

#[path = "../child_test/mod.rs"]
mod child_test;
#[path = "../agent_protocol/client.rs"]
pub mod client;
#[path = "../media_fixture/mod.rs"]
mod media_fixture;
#[path = "../scratch/mod.rs"]
mod scratch;

mod audio_game_bridge;
mod audio_mix;
mod audio_playback_clock;
mod audio_rollback;
mod audio_spectral_bridge;
mod av_clock;
mod av_installed_journey;
mod bound_media_policy;
mod bsproject_audio_take;
mod daw_io;
mod daw_mixdown_bridge;
mod daw_reload_policy;
mod daw_stem_commit;
mod daw_transport;
mod daw_undo;
mod daw_workspace_e2e;
mod edl_export_commit;
mod media_cut;
mod media_delivery_4k;
mod media_delivery_audio;
mod media_delivery_mixed;
mod media_export;
mod media_first_bind;
mod media_import;
mod media_interchange_ranges;
mod media_mograph_bridge;
mod media_workspace_e2e;
mod mixdown_worker;
mod movie_rollback;
mod movie_set_publish;
mod nle_delivery_bridge;
mod preset_export_commit;
mod recording;
mod reel_source_identity;
mod take_transition;
mod timeline_history;
mod user_journey_audio_media_e2e;
