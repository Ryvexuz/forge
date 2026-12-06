use agent_api::{AgentSession, PolicyBudget};

fn main() {
    let mut sess = AgentSession::new(PolicyBudget::default());
    let level = sess
        .build_level_from_brief("steel test course with 3 elevated platforms")
        .expect("level builds cleanly");
    println!(
        "agent_api_check: ok entities={} assets={} goal=({:.1},{:.1})",
        level.entities.len(),
        level.asset_count,
        level.goal_pos[0],
        level.goal_pos[1]
    );
}
