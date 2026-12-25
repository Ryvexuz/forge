//! What things are called for people.

use minds::{Again, Does, NodeDef, Test, Turns};
use studio_ui::Icon;

/// The word in files, the name, and what it does.
type Kind = (&'static str, &'static str, &'static str);

/// The kinds of nodes as menus show them, in groups.
pub const GROUPS: [(&str, &[Kind]); 3] = [
    (
        "Goes Through Others",
        &[
            (
                "first",
                "First That Can",
                "The first below it that can. One further up takes over",
            ),
            (
                "all",
                "One After the Other",
                "All below it in order, until one fails",
            ),
            ("random", "One by Chance", "Any of those below it"),
            (
                "best",
                "The Best One",
                "The one below it with the highest score",
            ),
            ("together", "Together", "All below it at the same time"),
            ("mind", "Another Mind", "The tree of another file"),
        ],
    ),
    (
        "Does Something",
        &[
            ("go", "Go", "Walks to something, or away from it"),
            ("face", "Turn", "Turns to something"),
            ("wait", "Wait", "Some seconds"),
            ("play", "Play a Clip", "An animation of the figure"),
            (
                "animate",
                "Animate",
                "Sets something of the animation graph",
            ),
            ("sound", "Play a Sound", "Where the character is"),
            ("task", "Task of the Script", "A function of the script"),
        ],
    ),
    (
        "Knows Something",
        &[
            (
                "find",
                "Find a Place",
                "Such as cover, or somewhere to wander to",
            ),
            (
                "set",
                "Remember",
                "Puts something under a name, or forgets it",
            ),
            ("tell", "Tell", "An event for scripts"),
            ("nothing", "Nothing", "Succeeds at once"),
        ],
    ),
];

pub fn icon(does: &Does) -> Icon {
    icon_of(does.word())
}

pub fn icon_of(word: &str) -> Icon {
    match word {
        "first" => Icon::Select,
        "all" => Icon::SortDown,
        "random" => Icon::More,
        "best" => Icon::Curve,
        "together" => Icon::Copy,
        "mind" => Icon::Link,
        "wait" => Icon::Pause,
        "go" => Icon::Move,
        "face" => Icon::Rotate,
        "animate" => Icon::Keyframe,
        "play" => Icon::Play,
        "sound" => Icon::Sound,
        "set" => Icon::Save,
        "tell" => Icon::Info,
        "task" => Icon::Script,
        "find" => Icon::Search,
        _ => Icon::Minus,
    }
}

/// What a node like this has below it at first, so that it can be seen at once.
pub fn new_node(word: &str) -> Option<NodeDef> {
    let mut does = Does::usual(word)?;
    match &mut does {
        Does::Go { to, .. } | Does::Face { to, .. } => {
            *to = minds::Goal::Key("target".into());
        }
        Does::Find { key, .. } => "spot".clone_into(key),
        Does::Set { key, .. } => "ready".clone_into(key),
        Does::Tell { event, .. } => "done".clone_into(event),
        Does::Task { task, .. } => "work".clone_into(task),
        Does::Play { clip, .. } => "clip".clone_into(clip),
        Does::Animate { name, .. } => "attack".clone_into(name),
        Does::Sound { sound } => "sound".clone_into(sound),
        Does::Mind { file } => "other.bsmind".clone_into(file),
        _ => {}
    }
    Some(NodeDef::new(does))
}

/// What a row says besides its name: when it goes on, and how.
pub fn tail(node: &NodeDef) -> String {
    let mut out = Vec::new();
    if !node.when.is_empty() {
        let tests: Vec<String> = node.when.iter().map(Test::to_string).collect();
        out.push(format!("if {}", tests.join(", ")));
    }
    match node.again {
        Again::Once => {}
        Again::Times(times) => out.push(format!("× {times}")),
        Again::Always => out.push("again and again".into()),
        Again::UntilItFails => out.push("until it fails".into()),
        Again::UntilItSucceeds => out.push("until it succeeds".into()),
    }
    if node.chance < 1.0 {
        out.push(format!("{:.0} %", node.chance * 100.0));
    }
    if node.cooldown > 0.0 {
        out.push(format!("rests {} s", node.cooldown));
    }
    if node.limit > 0.0 {
        out.push(format!("{} s at most", node.limit));
    }
    match node.counts {
        Turns::AsItIs => {}
        Turns::Inverted => out.push("inverted".into()),
        Turns::Success => out.push("succeeds".into()),
        Turns::Failure => out.push("fails".into()),
    }
    if !node.during.is_empty() {
        let tasks: Vec<&str> = node.during.iter().map(|one| &*one.task).collect();
        out.push(format!("with {}", tasks.join(", ")));
    }
    out.join(" · ")
}
