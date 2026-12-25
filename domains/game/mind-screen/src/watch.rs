//! What a character of a running game is at, shown in the tree.

use std::collections::HashMap;

use minds::Shown;
use studio_ui::{Color32, Icon, Palette};

/// Seconds for which it shows what came out of a node.
const FADES: f64 = 2.0;

/// A character whose mind is shown.
#[derive(Clone, Debug, Default)]
pub struct Watch {
    /// Of the character.
    pub name: String,
    /// The nodes of this file, in its order.
    pub nodes: Vec<Shown>,
    /// What it knows, by name.
    pub known: Vec<(String, String)>,
}

/// The same by the ids of the nodes that are open here.
pub struct Watched {
    pub name: String,
    pub known: Vec<(String, String)>,
    /// The file was changed since, and its nodes are others now.
    pub outdated: bool,
    states: HashMap<u32, Shown>,
}

impl Watched {
    /// `order` are the ids of the nodes in the order of the file.
    pub fn new(watch: Watch, order: &[u32]) -> Self {
        let outdated = watch.nodes.len() != order.len();
        let states = order.iter().copied().zip(watch.nodes);
        Self {
            name: watch.name,
            known: watch.known,
            outdated,
            states: states.filter(|_| !outdated).collect(),
        }
    }

    pub fn is_running(&self, id: u32) -> bool {
        self.states.get(&id).is_some_and(|state| state.running)
    }

    pub fn mark(&self, id: u32, p: &Palette) -> Option<(Icon, Color32, &'static str)> {
        let state = self.states.get(&id)?;
        if state.running {
            return Some((Icon::Play, p.accent, "Goes on"));
        }
        if state.ago > FADES {
            return None;
        }
        let part = 1.0 - (state.ago / FADES) as f32 * 0.8;
        let (icon, ink, says) = match state.last? {
            true => (Icon::Check, p.success, "Has succeeded"),
            false => (Icon::Close, p.error, "Has failed"),
        };
        Some((icon, ink.gamma_multiply(part), says))
    }
}
