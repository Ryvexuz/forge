//! Changing the names and the parts of a graph.

use animation_core::graph::AnimGraph;
use animation_core::graph_def::{GraphDef, MotionDef};
use animation_core::graph_edit::Part;

use crate::data::everything;
use crate::support::skeleton;

const JAB: Part<'_> = Part::State {
    machine: "main",
    name: "strike",
};

fn compiles(def: &GraphDef) -> Result<(), String> {
    let (_, clips) = everything();
    let done = AnimGraph::compile(def, &skeleton(), &clips);
    done.map(|_| ()).map_err(|e| e.to_string())
}

#[test]
fn a_new_name_goes_everywhere() {
    let (old, _) = everything();
    let mut def = old.clone();
    for (part, to) in [
        (Part::Parameter("speed"), "how fast"),
        (Part::Parameter("breath"), "air"),
        (Part::Parameter("jab"), "hit it"),
        (Part::BlendSpace("gait"), "on foot"),
        (Part::Machine("ground"), "floor"),
        (Part::Machine("main"), "body"),
        (Part::Layer("arms"), "upper"),
    ] {
        def.rename(part, to).unwrap();
        assert!(!def.has(part));
        compiles(&def).unwrap_or_else(|error| panic!("{part:?}: {error}"));
    }
    let strike = Part::State {
        machine: "body",
        name: "strike",
    };
    def.rename(strike, "punch").unwrap();
    compiles(&def).unwrap();
    let json = def.to_json().unwrap();
    for gone in [
        "\"gait\"",
        "\"machine\": \"ground\"",
        "\"main\"",
        "\"strike\"",
    ] {
        assert!(!json.contains(gone), "{gone}: {json}");
    }

    // Clips stay what they are in the file.
    def.rename(Part::Clip("idle"), "rest").unwrap();
    let clip = def.clips.iter().find(|clip| clip.name == "rest").unwrap();
    assert_eq!(clip.clip.as_deref(), Some("idle"));
    assert!(def.machines.iter().any(|machine| {
        let mut states = machine.states.iter();
        states.any(|state| state.motion == MotionDef::Clip("rest".into()))
    }));
    def.rename(Part::Clip("rest"), "idle").unwrap();
    assert!(def.clips.iter().all(|clip| clip.clip.is_none()));
}

#[test]
fn names_stay_their_own() {
    let (mut def, _) = everything();
    let before = def.clone();
    for (part, to, words) in [
        (Part::Parameter("speed"), "breath", "already"),
        (Part::Parameter("sped"), "b", "no parameter \"sped\""),
        (Part::Machine("main"), " ", "needs a name"),
        (JAB, "*", "any state"),
        (JAB, "ground", "already"),
    ] {
        let error = def.rename(part, to).unwrap_err().to_string();
        assert!(error.contains(words), "{error}");
    }
    assert_eq!(def, before);
    assert_eq!(def.free_name(Part::Clip("idle")), "idle 2");
    assert_eq!(def.free_name(Part::Clip("new")), "new");
}

#[test]
fn what_is_needed_stays_and_the_rest_goes_with_its_ends() {
    let (mut def, _) = everything();
    let before = def.clone();
    for (part, user) in [
        (Part::Parameter("speed"), "the blend space \"gait\" needs"),
        (Part::Clip("jab"), "the state \"strike\" needs"),
        (Part::BlendSpace("gait"), "the state \"move\" needs"),
        (Part::Machine("arms"), "the layer \"arms\" needs"),
        (Part::Machine("ground"), "the state \"ground\" needs"),
    ] {
        let error = def.remove(part).unwrap_err().to_string();
        assert!(error.contains(user), "{error}");
    }
    assert_eq!(def, before);

    def.remove(Part::Parameter("breath")).unwrap();
    def.remove(Part::Parameter("armed")).unwrap();
    compiles(&def).unwrap();
    assert!(def.layers.iter().all(|layer| layer.weight_param.is_none()));
    // The entry goes on to another state, and no transition hangs in the air.
    let ground = Part::State {
        machine: "main",
        name: "ground",
    };
    def.remove(ground).unwrap();
    assert_eq!(def.machines[0].entry, "strike");
    assert_eq!(
        def.machines[0].transitions.len(),
        1,
        "from any state to itself"
    );
    let error = def.remove(JAB).unwrap_err().to_string();
    assert!(error.contains("the machine \"main\" needs"), "{error}");
    def.remove(Part::Layer("arms")).unwrap();
    assert!(def.remove(Part::Layer("base")).is_err());
}
