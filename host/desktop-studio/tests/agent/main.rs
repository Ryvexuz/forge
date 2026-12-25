//! Agent, MCP and script access: one program, so the Studio is linked into it once.

#[path = "../child_test/mod.rs"]
mod child_test;
#[path = "../agent_protocol/client.rs"]
pub mod client;
#[path = "../scratch/mod.rs"]
mod scratch;
#[path = "../../src/script_lexer.rs"]
mod script_lexer_source;
#[path = "../../src/verb_registry.rs"]
mod verb_registry_source;
#[path = "../workspace_bin/mod.rs"]
mod workspace_bin;

mod agent_journey_e2e;
mod agent_journey_studios_e2e;
mod agent_mcp;
mod agent_open_part_step;
mod agent_readiness;
mod agent_reference_scope;
mod agent_save_target;
mod agent_studio_tools;
mod agent_surface_matrix;
mod agent_workflow_effects;
mod authoring_verbs_e2e;
mod capability_transport;
mod checkpoint_documents;
mod crash_agent;
mod model_agent;
mod palette_package;
mod path_requests;
mod recipe_dataflow;
mod script_dispatch_registry;
mod script_lexer;
mod script_ui_sim_parity;
mod verb_registry;
mod workflow_cached_evidence;
mod workflow_file_sets;
