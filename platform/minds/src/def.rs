//! What a mind is made of, as plain data.

use foundation::vec::Vec3;

use crate::spots::SpotsDef;
use crate::test::{Measure, Test};

/// What somebody remembers under a name, and what tests compare it with.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Number(f64),
    Text(String),
    Point(Vec3),
    Entity(u64),
}

/// A place to go to or look at.
#[derive(Clone, Debug, PartialEq)]
pub enum Goal {
    /// What is under this name: an entity or a point.
    Key(String),
    Point(Vec3),
}

/// The tree of a character.
#[derive(Clone, Debug, PartialEq)]
pub struct MindDef {
    pub root: NodeDef,
}

/// One thing to do, or several in some order.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeDef {
    /// For editors: another number for each node of a mind. It is not in files, where the nodes are
    /// counted in their order from 1.
    pub id: u32,
    /// For people. Empty for one that is called after what it does.
    pub name: String,
    /// It only begins while all of these hold, and stops when one no longer does.
    pub when: Vec<Test>,
    /// Once begun it goes on to its end, whatever becomes of `when`.
    pub keep: bool,
    /// How likely it begins when it could. If it does not, it has failed.
    pub chance: f32,
    /// Seconds from its end until it may begin again.
    pub cooldown: f32,
    /// Seconds after which it is stopped and has failed. 0 is no limit.
    pub limit: f32,
    pub again: Again,
    /// Whether what comes out in the end counts as it is.
    pub counts: Turns,
    /// Done again and again while it goes on.
    pub during: Vec<Service>,
    pub does: Does,
}

impl NodeDef {
    pub fn new(does: Does) -> Self {
        Self {
            id: 0,
            name: String::new(),
            when: Vec::new(),
            keep: false,
            chance: 1.0,
            cooldown: 0.0,
            limit: 0.0,
            again: Again::Once,
            counts: Turns::AsItIs,
            during: Vec::new(),
            does,
        }
    }

    pub fn children(&self) -> &[NodeDef] {
        match &self.does {
            Does::First { children }
            | Does::All { children }
            | Does::Random { children, .. }
            | Does::Best { children, .. }
            | Does::Together { children, .. } => children,
            _ => &[],
        }
    }

    pub fn children_mut(&mut self) -> Option<&mut Vec<NodeDef>> {
        match &mut self.does {
            Does::First { children }
            | Does::All { children }
            | Does::Random { children, .. }
            | Does::Best { children, .. }
            | Does::Together { children, .. } => Some(children),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Again {
    Once,
    /// Until it fails, which then has failed, or it has succeeded so often.
    Times(u32),
    /// Until it fails, and then it has succeeded.
    UntilItFails,
    /// Until it succeeds.
    UntilItSucceeds,
    /// For ever, whatever comes out.
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turns {
    AsItIs,
    /// Success is failure and the other way round.
    Inverted,
    /// Whatever comes out is a success.
    Success,
    Failure,
}

/// A task that is done now and then beside what goes on.
#[derive(Clone, Debug, PartialEq)]
pub struct Service {
    /// Seconds. It is also done at the beginning.
    pub every: f32,
    pub task: String,
}

/// When several at the same time are over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Join {
    /// When all have succeeded, or one has failed.
    All,
    /// When one has succeeded, or all have failed.
    Any,
    /// When the first of them is over, with what came out of it.
    Main,
}

/// How a number becomes a score.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Straight,
    /// Slow at first.
    Late,
    /// Fast at first.
    Early,
    /// Slow at both ends.
    Soft,
}

/// How good something is, from 0 to 1: 0 where the measure is `from`, and 1 where it is `to`, which
/// may be the smaller one. Several are multiplied.
#[derive(Clone, Debug, PartialEq)]
pub struct Score {
    pub of: Measure,
    pub from: f32,
    pub to: f32,
    pub shape: Shape,
}

impl Score {
    pub fn at(&self, value: f64) -> f64 {
        let (from, to) = (f64::from(self.from), f64::from(self.to));
        let x = ((value - from) / (to - from)).clamp(0.0, 1.0);
        match self.shape {
            Shape::Straight => x,
            Shape::Late => x * x,
            Shape::Early => 1.0 - (1.0 - x) * (1.0 - x),
            Shape::Soft => x * x * (3.0 - 2.0 * x),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Does {
    /// The first of its children that can. While it goes on, one further up takes over as soon as
    /// it could begin.
    First {
        children: Vec<NodeDef>,
    },
    /// One after the other, until one fails.
    All {
        children: Vec<NodeDef>,
    },
    /// One of its children by chance. If it fails, one of the others.
    Random {
        children: Vec<NodeDef>,
        /// How likely each is, next to the others. 1 where there is none.
        weights: Vec<f32>,
    },
    /// The child with the highest score. One that goes on is only left for one that is better by
    /// `loyal`.
    Best {
        children: Vec<NodeDef>,
        scores: Vec<Vec<Score>>,
        loyal: f32,
    },
    /// All at the same time.
    Together {
        children: Vec<NodeDef>,
        until: Join,
    },
    /// The tree of another file.
    Mind {
        file: String,
    },

    /// Some seconds, up to `spread` more or less.
    Wait {
        seconds: f32,
        spread: f32,
    },
    /// Walks until it is within `near` metres. What moves is followed.
    Go {
        to: Goal,
        near: f32,
        /// Metres per second, or as fast as it usually is.
        speed: Option<f32>,
        /// With 0 it goes there. Otherwise it goes away until it is so far off.
        away: f32,
    },
    /// Turns until it is within `within` degrees.
    Face {
        to: Goal,
        within: f32,
        /// Degrees per second.
        speed: f32,
    },
    /// Sets something of the animation graph.
    Animate {
        name: String,
        value: Option<Value>,
    },
    /// Plays a clip, and is over with it.
    Play {
        clip: String,
        blend: f32,
    },
    Sound {
        sound: String,
    },
    /// Remembers something. Without a value it forgets it.
    Set {
        key: String,
        value: Option<Value>,
    },
    /// Tells the scripts of this character, or those of the one under a name.
    Tell {
        event: String,
        value: Option<Value>,
        to: Option<String>,
    },
    /// A function of its script. It goes on for as long as that waits, and has failed if it
    /// returns `false`.
    Task {
        task: String,
        with: Option<Value>,
    },
    /// Looks for a good place and remembers it. It has failed if there is none.
    Find {
        key: String,
        spots: SpotsDef,
    },
    /// Nothing, and succeeds.
    Nothing,
}

impl Does {
    /// The word for it in files.
    pub const fn word(&self) -> &'static str {
        match self {
            Self::First { .. } => "first",
            Self::All { .. } => "all",
            Self::Random { .. } => "random",
            Self::Best { .. } => "best",
            Self::Together { .. } => "together",
            Self::Mind { .. } => "mind",
            Self::Wait { .. } => "wait",
            Self::Go { .. } => "go",
            Self::Face { .. } => "face",
            Self::Animate { .. } => "animate",
            Self::Play { .. } => "play",
            Self::Sound { .. } => "sound",
            Self::Set { .. } => "set",
            Self::Tell { .. } => "tell",
            Self::Task { .. } => "task",
            Self::Find { .. } => "find",
            Self::Nothing => "nothing",
        }
    }

    pub const WORDS: [&'static str; 17] = [
        "first", "all", "random", "best", "together", "mind", "wait", "go", "face", "animate",
        "play", "sound", "set", "tell", "task", "find", "nothing",
    ];

    /// One of [`Self::WORDS`] with its usual values.
    pub fn usual(word: &str) -> Option<Self> {
        let children = Vec::new;
        let text = String::new;
        Some(match word {
            "first" => Self::First {
                children: children(),
            },
            "all" => Self::All {
                children: children(),
            },
            "random" => Self::Random {
                children: children(),
                weights: Vec::new(),
            },
            "best" => Self::Best {
                children: children(),
                scores: Vec::new(),
                loyal: 0.1,
            },
            "together" => Self::Together {
                children: children(),
                until: Join::All,
            },
            "mind" => Self::Mind { file: text() },
            "wait" => Self::Wait {
                seconds: 1.0,
                spread: 0.0,
            },
            "go" => Self::Go {
                to: Goal::Key(text()),
                near: 0.5,
                speed: None,
                away: 0.0,
            },
            "face" => Self::Face {
                to: Goal::Key(text()),
                within: 5.0,
                speed: 360.0,
            },
            "animate" => Self::Animate {
                name: text(),
                value: None,
            },
            "play" => Self::Play {
                clip: text(),
                blend: 0.15,
            },
            "sound" => Self::Sound { sound: text() },
            "set" => Self::Set {
                key: text(),
                value: None,
            },
            "tell" => Self::Tell {
                event: text(),
                value: None,
                to: None,
            },
            "task" => Self::Task {
                task: text(),
                with: None,
            },
            "find" => Self::Find {
                key: text(),
                spots: SpotsDef::default(),
            },
            "nothing" => Self::Nothing,
            _ => return None,
        })
    }
}
