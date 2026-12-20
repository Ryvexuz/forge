//! Game-layer racing logic (`domains/game/crash-race`): tracks, pure-pursuit AI,
//! speed profiles, menus, save persistence, settings, deterministic lockstep net codec,
//! and interactive game shell. Zero physics dependencies (ADR 0005).

pub mod ai;
pub mod ai_params;
pub mod elo_rating;
pub mod ghost_delta;
pub mod knockout_bracket;
pub mod lap_timer;
pub mod menu;
pub mod net;
pub mod race;
pub mod race_points;
pub mod save;
pub mod sectors;
pub mod settings;
pub mod shell;
pub mod speed_profile;
pub mod standings;
pub mod start_grid;
pub mod track;
pub mod vec3;
