//! Changes to the tree of a mind. Nodes are known by their ids, which stay when others come and go.
//!
//! What a node counts for its parent, a weight or scores, goes along with it.

use std::collections::BTreeSet;

use crate::def::{Does, MindDef, NodeDef, Score};

/// A node on its way to another place.
#[derive(Clone, Debug, PartialEq)]
pub struct Taken {
    pub node: NodeDef,
    /// How likely it was among others, if its parent said so.
    pub weight: Option<f32>,
    pub scores: Vec<Score>,
}

impl From<NodeDef> for Taken {
    fn from(node: NodeDef) -> Self {
        Self {
            node,
            weight: None,
            scores: Vec::new(),
        }
    }
}

impl NodeDef {
    /// Calls `with` for this node and all below, in the order of the file.
    pub fn walk<'a>(&'a self, with: &mut dyn FnMut(&'a NodeDef)) {
        with(self);
        self.children().iter().for_each(|child| child.walk(with));
    }

    pub fn walk_mut(&mut self, with: &mut dyn FnMut(&mut NodeDef)) {
        with(self);
        for child in self.children_mut().into_iter().flatten() {
            child.walk_mut(with);
        }
    }

    /// Whether others can be below it.
    pub fn holds(&self) -> bool {
        matches!(
            self.does,
            Does::First { .. }
                | Does::All { .. }
                | Does::Random { .. }
                | Does::Best { .. }
                | Does::Together { .. }
        )
    }

    fn put(&mut self, at: usize, taken: Taken) {
        match &mut self.does {
            Does::Random { children, weights } if !weights.is_empty() => {
                weights.resize(children.len(), 1.0);
                weights.insert(at, taken.weight.unwrap_or(1.0));
            }
            Does::Random { children, weights } => {
                if let Some(weight) = taken.weight.filter(|weight| *weight != 1.0) {
                    weights.resize(children.len(), 1.0);
                    weights.insert(at, weight);
                }
            }
            Does::Best {
                children, scores, ..
            } => {
                scores.resize(children.len(), Vec::new());
                scores.insert(at, taken.scores);
            }
            _ => {}
        }
        if let Some(children) = self.children_mut() {
            children.insert(at, taken.node);
        }
    }

    fn pull(&mut self, at: usize) -> Option<Taken> {
        let mut taken = match &mut self.does {
            Does::Random { weights, .. } if at < weights.len() => {
                let weight = Some(weights.remove(at));
                (weight, Vec::new())
            }
            Does::Best { scores, .. } if at < scores.len() => (None, scores.remove(at)),
            _ => (None, Vec::new()),
        };
        let children = self.children_mut().filter(|children| at < children.len())?;
        let node = children.remove(at);
        Some(Taken {
            node,
            weight: taken.0.take(),
            scores: taken.1,
        })
    }

    /// Does something else. What is below stays if there can be something, and nothing is lost
    /// otherwise: then it is refused.
    pub fn turn_into(&mut self, mut does: Does) -> Result<(), String> {
        let new = NodeDef::new(does.clone());
        if !new.holds() {
            if !self.children().is_empty() {
                return Err("there is something below it, which would be lost".into());
            }
            self.does = does;
            return Ok(());
        }
        let below = self.children_mut().map(std::mem::take).unwrap_or_default();
        if let Does::Best { scores, .. } = &mut does {
            scores.resize(below.len(), Vec::new());
        }
        self.does = does;
        if let Some(children) = self.children_mut() {
            *children = below;
        }
        Ok(())
    }
}

impl MindDef {
    /// Gives a number of its own to every node that has none, or one that another node has.
    pub fn give_ids(&mut self) {
        let mut next = 0;
        self.root.walk(&mut |node| next = next.max(node.id));
        let mut seen = BTreeSet::from([0]);
        self.root.walk_mut(&mut |node| {
            if !seen.insert(node.id) {
                next += 1;
                node.id = next;
                seen.insert(next);
            }
        });
    }

    pub fn get(&self, id: u32) -> Option<&NodeDef> {
        let mut found = None;
        self.root.walk(&mut |node| {
            if node.id == id {
                found = Some(node);
            }
        });
        found
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut NodeDef> {
        fn go(node: &mut NodeDef, id: u32) -> Option<&mut NodeDef> {
            if node.id == id {
                return Some(node);
            }
            let children = node.children_mut()?;
            children.iter_mut().find_map(|child| go(child, id))
        }
        go(&mut self.root, id)
    }

    /// The node that another one is below, and its place there.
    pub fn parent_of(&self, id: u32) -> Option<(&NodeDef, usize)> {
        let mut found = None;
        self.root.walk(&mut |node| {
            if let Some(at) = node.children().iter().position(|child| child.id == id) {
                found = Some((node, at));
            }
        });
        found
    }

    /// Those of `ids` that are below no other one of them, in the order of the tree. The root is not
    /// among them, for it cannot go.
    pub fn outermost(&self, ids: &[u32]) -> Vec<u32> {
        fn go(node: &NodeDef, ids: &[u32], out: &mut Vec<u32>) {
            for child in node.children() {
                match ids.contains(&child.id) {
                    true => out.push(child.id),
                    false => go(child, ids, out),
                }
            }
        }
        let mut out = Vec::new();
        go(&self.root, ids, &mut out);
        out
    }

    /// Puts nodes below another one, in front of its child number `at`, and gives them new numbers.
    /// Returns those of the first level.
    pub fn insert(&mut self, parent: u32, at: usize, new: Vec<Taken>) -> Result<Vec<u32>, String> {
        let mut next = 0;
        self.root.walk(&mut |node| next = next.max(node.id));
        let into = self.get_mut(parent).ok_or("the node is gone")?;
        if !into.holds() {
            return Err("nothing can be below this".into());
        }
        let mut ids = Vec::new();
        for (place, mut taken) in (at.min(into.children().len())..).zip(new) {
            taken.node.walk_mut(&mut |node| {
                next += 1;
                node.id = next;
            });
            ids.push(taken.node.id);
            into.put(place, taken);
        }
        Ok(ids)
    }

    /// Takes nodes out with all below them.
    pub fn take(&mut self, ids: &[u32]) -> Vec<Taken> {
        let ids = self.outermost(ids);
        let mut out = Vec::new();
        for id in ids {
            let place = self.parent_of(id).map(|(parent, at)| (parent.id, at));
            if let Some((parent, at)) = place {
                out.extend(self.get_mut(parent).and_then(|parent| parent.pull(at)));
            }
        }
        out
    }

    /// The same without taking them.
    pub fn copy(&self, ids: &[u32]) -> Vec<Taken> {
        self.clone().take(ids)
    }

    /// Moves nodes below `parent`, in front of `before` or to the end.
    pub fn move_to(&mut self, ids: &[u32], parent: u32, before: Option<u32>) -> Result<(), String> {
        let ids = self.outermost(ids);
        for id in &ids {
            let mut inside = false;
            if let Some(node) = self.get(*id) {
                node.walk(&mut |node| inside |= node.id == parent);
            }
            if inside {
                return Err("a node cannot go below itself".into());
            }
        }
        if !self.get(parent).is_some_and(NodeDef::holds) {
            return Err("nothing can be below this".into());
        }
        let nodes = self.take(&ids);
        let into = self.get_mut(parent).ok_or("the node is gone")?;
        let at = before.and_then(|before| into.children().iter().position(|c| c.id == before));
        let at = at.unwrap_or(into.children().len());
        for (place, taken) in (at..).zip(nodes) {
            into.put(place, taken);
        }
        Ok(())
    }

    /// Puts nodes beside each other below a new one in their place. Returns its number. The root goes
    /// below the new one, too.
    pub fn wrap(&mut self, ids: &[u32], does: Does) -> Result<u32, String> {
        let new = NodeDef::new(does);
        if !new.holds() {
            return Err("nothing can be below this".into());
        }
        if ids.contains(&self.root.id) {
            let old = std::mem::replace(&mut self.root, new);
            self.root.put(0, old.into());
            self.give_ids();
            return Ok(self.root.id);
        }
        let ids = self.outermost(ids);
        let first = *ids.first().ok_or("nothing is chosen")?;
        let (parent, at) = self.parent_of(first).ok_or("the node is gone")?;
        let (parent, siblings) = (parent.id, parent.children());
        if !(ids.iter()).all(|id| siblings.iter().any(|child| child.id == *id)) {
            return Err("only nodes beside each other can go below a new one".into());
        }
        // While they are still there, so that it gets a number that none of them has.
        let made = self.insert(parent, at, vec![new.into()])?;
        let inside = self.take(&ids);
        let made = *made.first().ok_or("nothing was made")?;
        if let Some(node) = self.get_mut(made) {
            for (place, taken) in inside.into_iter().enumerate() {
                node.put(place, taken);
            }
        }
        Ok(made)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE: &str = r#"{ "format": "mind", "version": 1, "root": { "do": "first", "children": [
        { "do": "random", "name": "R", "weights": [1, 2, 3], "children": [
            { "do": "nothing", "name": "a" }, { "do": "nothing", "name": "b" }, { "do": "nothing", "name": "c" } ] },
        { "do": "best", "name": "B", "scores": [[{ "of": "x" }], []], "children": [
            { "do": "nothing", "name": "d" }, { "do": "nothing", "name": "e" } ] } ] } }"#;

    fn tree() -> MindDef {
        MindDef::from_json(TREE).unwrap()
    }

    fn id(mind: &MindDef, name: &str) -> u32 {
        let mut found = 0;
        mind.root.walk(&mut |node| {
            if node.name == name {
                found = node.id;
            }
        });
        found
    }

    fn names(mind: &MindDef, parent: &str) -> String {
        let parent = mind.get(id(mind, parent)).unwrap();
        parent.children().iter().map(|c| &*c.name).collect()
    }

    #[test]
    fn numbers_come_from_the_order_and_stay() {
        let mut mind = tree();
        assert_eq!(["R", "a", "B", "e"].map(|n| id(&mind, n)), [2, 3, 6, 8]);
        let new = NodeDef::new(Does::Nothing);
        let ids = mind.insert(2, 1, vec![new.into()]).unwrap();
        assert_eq!(ids, [9]);
        assert_eq!(id(&mind, "e"), 8);
        mind.check().unwrap();
    }

    #[test]
    fn weights_and_scores_go_along() {
        let mut mind = tree();
        let [b, d, r, best] = ["b", "d", "R", "B"].map(|n| id(&mind, n));
        mind.move_to(&[b], r, None).unwrap();
        assert_eq!(names(&mind, "R"), "acb");
        let Does::Random { weights, .. } = &mind.get(r).unwrap().does else {
            panic!()
        };
        assert_eq!(weights, &[1.0, 3.0, 2.0]);
        // One that goes to another kind of parent has what is usual there.
        mind.move_to(&[b], best, Some(d)).unwrap();
        assert_eq!(names(&mind, "B"), "bde");
        let Does::Best { scores, .. } = &mind.get(best).unwrap().does else {
            panic!()
        };
        assert_eq!(scores.iter().map(Vec::len).collect::<Vec<_>>(), [0, 1, 0]);
        mind.check().unwrap();
        mind.move_to(&[d], r, None).unwrap();
        mind.check().unwrap();
        let same = MindDef::from_json(&mind.to_json().unwrap()).unwrap();
        assert_eq!(names(&same, "R"), "acd");
    }

    #[test]
    fn nodes_are_put_together_and_turned_into_others() {
        let mut mind = tree();
        let [a, b, e, r] = ["a", "b", "e", "R"].map(|n| id(&mind, n));
        assert!(mind.wrap(&[a, e], Does::usual("all").unwrap()).is_err());
        assert!(mind.move_to(&[r], a, None).is_err());
        assert!(mind.move_to(&[r], r, None).is_err());
        let new = mind.wrap(&[b, a], Does::usual("all").unwrap()).unwrap();
        assert_eq!(mind.get(new).unwrap().children().len(), 2);
        assert_eq!(mind.get(r).unwrap().children().len(), 2);
        mind.check().unwrap();
        let node = mind.get_mut(new).unwrap();
        assert!(node.turn_into(Does::Nothing).is_err());
        node.turn_into(Does::usual("best").unwrap()).unwrap();
        assert_eq!(node.children().len(), 2);
        mind.check().unwrap();
        let root = mind.root.id;
        let new = mind.wrap(&[root], Does::usual("all").unwrap()).unwrap();
        assert_eq!(mind.root.id, new);
        assert_eq!(mind.root.children()[0].id, root);
        let taken = mind.take(&[root, a]);
        assert_eq!(taken.len(), 1);
        assert!(mind.root.children().is_empty());
        mind.check().unwrap();
    }

    #[test]
    fn every_node_keeps_a_number_of_its_own() {
        // Wrapped where the highest numbers are inside of what is wrapped.
        let count = tree().root.children().len();
        for at in 0..count {
            let mut mind = tree();
            let id = mind.root.children()[at].id;
            mind.wrap(&[id], Does::usual("all").unwrap()).unwrap();
            let mut ids = Vec::new();
            mind.root.walk(&mut |node| ids.push(node.id));
            let all = ids.len();
            ids.sort_unstable();
            ids.dedup();
            assert_eq!(ids.len(), all, "child {at}");
        }
    }
}
