use std::collections::BTreeMap;

use game_editor::{SceneEditor, ScriptGraph, ScriptOp, VfxEmitter};
use game_runtime::NavGrid;

fn main() {
    let mut ed = SceneEditor::new();
    let player = ed.create_node("habit_player", None, [0.0, 3.0, 0.0], 70.0);
    let before = ed.authored_digest();
    let mut pie = ed.start_pie(NavGrid::new(8, 8, 1.0));
    pie.step_frames(30, 1.0 / 60.0);

    let mut g = ScriptGraph::default();
    let p = g.add_node(ScriptOp::Param("score".into()));
    let bonus = g.add_node(ScriptOp::Const(15.0));
    let out = g.add_node(ScriptOp::Add(p, bonus));
    let mut params = BTreeMap::new();
    params.insert("score".into(), 25.0);
    let score = g.eval(out, &params).unwrap();

    let mut fx = VfxEmitter::new([0.0; 3], 30.0, 1.0, [0.0, 2.0, 0.0]);
    fx.step(0.1);
    println!(
        "game_editor_check: ok player_id={} authored_preserved={} script_score={:.1} particles={}",
        player,
        ed.authored_digest() == before,
        score,
        fx.particles.len()
    );
}
