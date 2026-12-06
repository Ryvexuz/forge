use agent_api::{
    AgentCommand, AgentError, AgentSession, CommandKind, PolicyBudget,
};

#[test]
fn brief_builds_playable_level_using_only_public_api() {
    let mut sess = AgentSession::new(PolicyBudget::default());
    let level = sess
        .build_level_from_brief("aluminum obstacle course with 4 platforms and goal")
        .expect("level builds from brief");

    // 1 floor + 4 platforms + spawn + goal = 7 entities
    assert_eq!(level.entities.len(), 7);
    assert!(level.asset_count >= 7);
    assert!(level.goal_pos[0] > level.spawn_pos[0]);
    assert!(level.goal_pos[1] > level.spawn_pos[1]);
}

#[test]
fn policy_sandbox_enforces_budgets_and_destructive_guards() {
    let budget = PolicyBudget {
        max_commands: 4,
        max_entities: 2,
        allow_destructive: false,
        ..Default::default()
    };
    let mut sess = AgentSession::new(budget);
    sess.apply(AgentCommand {
        kind: CommandKind::SpawnBox,
        entity_id: "a".into(),
        pos: [0.0, 0.0, 0.0],
        scale: [1.0, 1.0, 1.0],
        material: None,
    })
    .unwrap();
    sess.apply(AgentCommand {
        kind: CommandKind::SpawnBox,
        entity_id: "b".into(),
        pos: [2.0, 0.0, 0.0],
        scale: [1.0, 1.0, 1.0],
        material: None,
    })
    .unwrap();

    // Entity cap reached
    let over_ent = sess.apply(AgentCommand {
        kind: CommandKind::SpawnBox,
        entity_id: "c".into(),
        pos: [4.0, 0.0, 0.0],
        scale: [1.0, 1.0, 1.0],
        material: None,
    });
    assert!(matches!(over_ent, Err(AgentError::BudgetExceeded(_))));

    // Destructive removal blocked by policy
    let denied = sess.apply(AgentCommand {
        kind: CommandKind::RemoveEntity,
        entity_id: "a".into(),
        pos: [0.0; 3],
        scale: [1.0; 3],
        material: None,
    });
    assert!(matches!(denied, Err(AgentError::PolicyDenied(_))));
}

#[test]
fn undo_and_deterministic_replay_identical() {
    let mut sess_a = AgentSession::new(PolicyBudget::default());
    let lvl_a = sess_a
        .build_level_from_brief("steel bridge with 3 platforms")
        .unwrap();
    let log = sess_a.command_log();

    let mut sess_b = AgentSession::new(PolicyBudget::default());
    sess_b.replay(&log).unwrap();
    let lvl_b = sess_b.snapshot_level("steel bridge with 3 platforms").unwrap();
    assert_eq!(lvl_a, lvl_b);

    assert!(sess_b.undo());
    assert_eq!(sess_b.entity_count(), lvl_a.entities.len() - 1);
}
