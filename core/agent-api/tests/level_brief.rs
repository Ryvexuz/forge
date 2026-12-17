use agent_api::{
    PermissionScope, PolicyBudget,
    level_brief::{Edit, MAX_BYTES, Object, plan, plan_with_cost},
};

const COURSE: &str = "Create Alder Path
Start at 2 18
Line 4 crystals from 2 12 to 2 -6
Move crystal-2 to 2 5
Paint hero 0c8e33
Sprint after 2
Play forward for 70 ticks
Play sprint for 150 ticks";

#[test]
fn expands_requested_spacing_and_orders_the_move_after_placement() {
    let p = plan(
        COURSE,
        PermissionScope::SceneMutate,
        &PolicyBudget::default(),
    )
    .unwrap();
    assert_eq!(p.title, "Alder Path");
    assert_eq!(p.hero, [12, 142, 51]);
    assert_eq!(p.sprint_after, 2);
    assert_eq!(p.controls, "70 W\n150 W+\n");
    assert_eq!(
        p.edits,
        [
            Edit::Place(Object::Spawn, "start".into(), [2., 18.]),
            Edit::Place(Object::Crystal, "crystal-1".into(), [2., 12.]),
            Edit::Place(Object::Crystal, "crystal-2".into(), [2., 6.]),
            Edit::Place(Object::Crystal, "crystal-3".into(), [2., 0.]),
            Edit::Place(Object::Crystal, "crystal-4".into(), [2., -6.]),
            Edit::Move("crystal-2".into(), [2., 5.]),
        ]
    );
}

#[test]
fn row_expansion_spends_actual_budget_and_late_denial_returns_no_plan() {
    let mut budget = PolicyBudget {
        max_commands: 11,
        max_entities: 5,
        ..PolicyBudget::default()
    };
    let check = |b: &PolicyBudget| plan(COURSE, PermissionScope::SceneMutate, b);
    assert_eq!(check(&budget).unwrap().edits.len(), 6);
    budget.max_commands = 10;
    assert!(check(&budget).unwrap_err().contains("command budget"));
    budget.max_commands = 11;
    budget.max_entities = 4;
    assert!(check(&budget).unwrap_err().contains("entity budget"));
    budget.max_entities = 5;
    for name in ["create", "paint", "sprint", "move", "play", "place"] {
        budget.denied_commands.insert(name.into());
        assert!(check(&budget).unwrap_err().contains("denied"), "{name}");
        budget.denied_commands.clear();
    }
    for scope in [
        PermissionScope::ReadOnly,
        PermissionScope::Compute,
        PermissionScope::Destructive,
    ] {
        assert!(
            plan(COURSE, scope, &budget)
                .unwrap_err()
                .contains("scene_mutate")
        );
    }
}

#[test]
fn unknown_or_ambiguous_requests_are_refused_in_full() {
    let parse = |s: &str| plan(s, PermissionScope::SceneMutate, &PolicyBudget::default());
    for (old, new) in [
        ("Move crystal-2", "Move absent"),
        ("2 18", "NaN 0"),
        ("2 18", "0 -47"),
        ("Start at", "Start at 0 0\nStart at"),
        ("Line 4", "Line 1"),
        ("Line 4", "Line 5000000"),
        ("Move crystal-2 to", "Place prop start at"),
        ("Move crystal-2 to", "Place dragon Fred at"),
        ("0c8e33", "12zzff"),
        ("Sprint after 2", "Sprint after 5"),
        ("150 ticks", "3531 ticks"),
        ("70 ticks", "0 ticks"),
        ("Alder Path", "../file"),
        ("sprint for", "fly for"),
        ("150 ticks", "150 ticks\nMove start to 0 0"),
        ("150 ticks", "150 ticks\nSave x"),
    ] {
        let text = COURSE.replace(old, new);
        assert!(parse(&text).is_err(), "accepted {text:?}");
    }
    assert!(parse(&"a".repeat(MAX_BYTES + 1)).is_err());
}

#[test]
fn plan_cost_counts_expanded_rows_and_matches_the_minimum_budget() {
    // Create, Start, 4 crystals, Move, Paint, Sprint, 2 x Play = 11 commands.
    let (p, cost) = plan_with_cost(
        COURSE,
        PermissionScope::SceneMutate,
        &PolicyBudget::default(),
    )
    .unwrap();
    assert_eq!(cost, 11);
    assert_eq!(
        p,
        plan(
            COURSE,
            PermissionScope::SceneMutate,
            &PolicyBudget::default()
        )
        .unwrap()
    );
    let exact = PolicyBudget {
        max_commands: cost,
        ..PolicyBudget::default()
    };
    assert_eq!(
        plan_with_cost(COURSE, PermissionScope::SceneMutate, &exact)
            .unwrap()
            .1,
        cost
    );
    let short = PolicyBudget {
        max_commands: cost - 1,
        ..PolicyBudget::default()
    };
    assert!(
        plan_with_cost(COURSE, PermissionScope::SceneMutate, &short)
            .unwrap_err()
            .contains("command budget")
    );
}
