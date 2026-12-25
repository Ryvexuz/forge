//! Changes of a graph for editors and scripts. Its parts know each other by name, so a new name goes
//! to every place that has the old one, and what is still needed is not removed.

use crate::AnimError;
use crate::graph_def::{GraphDef, MachineDef, MotionDef, SearchDef};

/// Something in a graph that has a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part<'a> {
    Parameter(&'a str),
    Clip(&'a str),
    BlendSpace(&'a str),
    Search(&'a str),
    Machine(&'a str),
    State { machine: &'a str, name: &'a str },
    Layer(&'a str),
}

impl<'a> Part<'a> {
    pub fn name(self) -> &'a str {
        match self {
            Self::Parameter(name)
            | Self::Clip(name)
            | Self::BlendSpace(name)
            | Self::Search(name)
            | Self::Machine(name)
            | Self::State { name, .. }
            | Self::Layer(name) => name,
        }
    }

    fn kind(self) -> &'static str {
        match self {
            Self::Parameter(_) => "parameter",
            Self::Clip(_) => "clip",
            Self::BlendSpace(_) => "blend space",
            Self::Search(_) => "search",
            Self::Machine(_) => "machine",
            Self::State { .. } => "state",
            Self::Layer(_) => "layer",
        }
    }
}

fn refuse<T>(why: impl Into<String>) -> Result<T, AnimError> {
    Err(AnimError::InvalidInput(why.into()))
}

fn swap(place: &mut String, from: &str, to: &str) {
    if place == from {
        to.clone_into(place);
    }
}

impl GraphDef {
    pub fn machine(&self, name: &str) -> Option<&MachineDef> {
        self.machines.iter().find(|machine| machine.name == name)
    }

    pub fn machine_mut(&mut self, name: &str) -> Option<&mut MachineDef> {
        self.machines
            .iter_mut()
            .find(|machine| machine.name == name)
    }

    /// The names of everything of the same kind.
    fn names(&self, like: Part<'_>) -> Vec<&str> {
        match like {
            Part::Parameter(_) => self.parameters.iter().map(|p| p.name.as_str()).collect(),
            Part::Clip(_) => self.clips.iter().map(|c| c.name.as_str()).collect(),
            Part::BlendSpace(_) => self.blend_spaces.iter().map(|s| s.name.as_str()).collect(),
            Part::Search(_) => self.searches.iter().map(|s| s.name.as_str()).collect(),
            Part::Machine(_) => self.machines.iter().map(|m| m.name.as_str()).collect(),
            Part::State { machine, .. } => self
                .machine(machine)
                .into_iter()
                .flat_map(|machine| machine.states.iter().map(|s| s.name.as_str()))
                .collect(),
            Part::Layer(_) => self.layers.iter().map(|l| l.name.as_str()).collect(),
        }
    }

    pub fn has(&self, part: Part<'_>) -> bool {
        self.names(part).contains(&part.name())
    }

    /// The name of `part`, with a number after it if something of its kind has it already.
    pub fn free_name(&self, part: Part<'_>) -> String {
        let (taken, name) = (self.names(part), part.name());
        let numbered = (2..).map(|number| format!("{name} {number}"));
        let mut all = std::iter::once(name.to_owned()).chain(numbered);
        all.find(|name| !taken.contains(&name.as_str()))
            .unwrap_or_default()
    }

    /// Gives a part another name, everywhere.
    pub fn rename(&mut self, part: Part<'_>, to: &str) -> Result<(), AnimError> {
        let from = part.name();
        if !self.has(part) {
            return refuse(format!("there is no {} \"{from}\"", part.kind()));
        }
        if to == from {
            return Ok(());
        }
        if to.trim().is_empty() {
            return refuse(format!("a {} needs a name", part.kind()));
        }
        if self.names(part).contains(&to) {
            return refuse(format!("there is a {} \"{to}\" already", part.kind()));
        }
        if to == "*" && matches!(part, Part::State { .. }) {
            return refuse("\"*\" stands for any state");
        }
        let states = |graph: &mut Self, change: &mut dyn FnMut(&mut MotionDef)| {
            let machines = graph.machines.iter_mut();
            machines
                .flat_map(|machine| &mut machine.states)
                .for_each(|state| change(&mut state.motion));
        };
        match part {
            Part::Parameter(_) => {
                for parameter in &mut self.parameters {
                    swap(&mut parameter.name, from, to);
                }
                for space in &mut self.blend_spaces {
                    space.axes.iter_mut().for_each(|axis| swap(axis, from, to));
                }
                for search in &mut self.searches {
                    let names = search.velocity.iter_mut().chain(&mut search.turn);
                    names.for_each(|name| swap(name, from, to));
                }
                for machine in &mut self.machines {
                    let speeds = machine.states.iter_mut();
                    speeds
                        .filter_map(|state| state.speed_param.as_mut())
                        .for_each(|name| swap(name, from, to));
                    let tests = machine.transitions.iter_mut();
                    tests
                        .flat_map(|transition| &mut transition.when)
                        .for_each(|test| swap(&mut test.param, from, to));
                }
                let weights = self.layers.iter_mut();
                weights
                    .filter_map(|layer| layer.weight_param.as_mut())
                    .for_each(|name| swap(name, from, to));
            }
            Part::Clip(_) => {
                for clip in &mut self.clips {
                    if clip.name == from {
                        // In the file it is still called that.
                        clip.clip.get_or_insert_with(|| from.to_owned());
                        if clip.clip.as_deref() == Some(to) {
                            clip.clip = None;
                        }
                        to.clone_into(&mut clip.name);
                    }
                }
                let samples = self.blend_spaces.iter_mut();
                samples
                    .flat_map(|space| &mut space.samples)
                    .for_each(|sample| swap(&mut sample.clip, from, to));
                let searches = self.searches.iter_mut();
                searches
                    .flat_map(|search| &mut search.clips)
                    .for_each(|clip| swap(clip, from, to));
                for warp in &mut self.warps {
                    swap(&mut warp.clip, from, to);
                }
                states(self, &mut |motion| {
                    if let MotionDef::Clip(name) = motion {
                        swap(name, from, to);
                    }
                });
            }
            Part::BlendSpace(_) => {
                for space in &mut self.blend_spaces {
                    swap(&mut space.name, from, to);
                }
                states(self, &mut |motion| {
                    if let MotionDef::BlendSpace(name) = motion {
                        swap(name, from, to);
                    }
                });
            }
            Part::Search(_) => {
                for search in &mut self.searches {
                    swap(&mut search.name, from, to);
                }
                states(self, &mut |motion| {
                    if let MotionDef::Search(name) = motion {
                        swap(name, from, to);
                    }
                });
            }
            Part::Machine(_) => {
                for machine in &mut self.machines {
                    swap(&mut machine.name, from, to);
                }
                for layer in &mut self.layers {
                    swap(&mut layer.machine, from, to);
                }
                states(self, &mut |motion| {
                    if let MotionDef::Machine(name) = motion {
                        swap(name, from, to);
                    }
                });
            }
            Part::State { machine, .. } => {
                if let Some(machine) = self.machine_mut(machine) {
                    swap(&mut machine.entry, from, to);
                    for state in &mut machine.states {
                        swap(&mut state.name, from, to);
                    }
                    for transition in &mut machine.transitions {
                        swap(&mut transition.to, from, to);
                        if let Some(name) = &mut transition.from {
                            swap(name, from, to);
                        }
                    }
                }
            }
            Part::Layer(_) => {
                for layer in &mut self.layers {
                    swap(&mut layer.name, from, to);
                }
            }
        }
        Ok(())
    }

    /// What cannot do without a part, in words.
    fn needs(&self, part: Part<'_>) -> Option<String> {
        let name = part.name();
        let state = |wanted: &MotionDef| {
            self.machines.iter().find_map(|machine| {
                let state = machine.states.iter().find(|s| s.motion == *wanted)?;
                Some(format!("the state \"{}\"", state.name))
            })
        };
        let space = |uses: &dyn Fn(&crate::graph_def::BlendSpaceDef) -> bool| {
            let space = self.blend_spaces.iter().find(|space| uses(space))?;
            Some(format!("the blend space \"{}\"", space.name))
        };
        let search = |uses: &dyn Fn(&SearchDef) -> bool| {
            let search = self.searches.iter().find(|search| uses(search))?;
            Some(format!("the search \"{}\"", search.name))
        };
        match part {
            Part::Parameter(_) => space(&|space| space.axes.iter().any(|axis| axis == name))
                .or_else(|| search(&|search| search.velocity.iter().any(|axis| axis == name))),
            Part::Clip(_) => state(&MotionDef::Clip(name.to_owned()))
                .or_else(|| space(&|space| space.samples.iter().any(|s| s.clip == name)))
                .or_else(|| search(&|search| search.clips.iter().any(|clip| clip == name))),
            Part::Search(_) => state(&MotionDef::Search(name.to_owned())),
            Part::BlendSpace(_) => state(&MotionDef::BlendSpace(name.to_owned())),
            Part::Machine(_) => {
                let layer = self.layers.iter().find(|layer| layer.machine == name);
                let layer = layer.map(|layer| format!("the layer \"{}\"", layer.name));
                layer.or_else(|| state(&MotionDef::Machine(name.to_owned())))
            }
            Part::State { machine, .. } => (self.machine(machine))
                .filter(|machine| machine.states.len() == 1)
                .map(|machine| format!("the machine \"{}\"", machine.name)),
            Part::Layer(_) => (self.layers.len() == 1).then(|| "the graph".to_owned()),
        }
    }

    /// Takes a part away, and with it the transitions of a state and the conditions and factors
    /// that a parameter is in. Refused as long as something else is made of it.
    pub fn remove(&mut self, part: Part<'_>) -> Result<(), AnimError> {
        let name = part.name();
        if !self.has(part) {
            return refuse(format!("there is no {} \"{name}\"", part.kind()));
        }
        if let Some(user) = self.needs(part) {
            return refuse(format!("{user} needs the {} \"{name}\"", part.kind()));
        }
        match part {
            Part::Parameter(_) => {
                self.parameters.retain(|parameter| parameter.name != name);
                let gone = |place: &mut Option<String>| {
                    place.take_if(|parameter| parameter == name);
                };
                for search in &mut self.searches {
                    gone(&mut search.turn);
                }
                for machine in &mut self.machines {
                    for state in &mut machine.states {
                        gone(&mut state.speed_param);
                    }
                    for transition in &mut machine.transitions {
                        transition.when.retain(|test| test.param != name);
                    }
                }
                for layer in &mut self.layers {
                    gone(&mut layer.weight_param);
                }
            }
            Part::Clip(_) => {
                self.clips.retain(|clip| clip.name != name);
                // It is a mark on the clip and goes with it.
                self.warps.retain(|warp| warp.clip != name);
            }
            Part::BlendSpace(_) => self.blend_spaces.retain(|space| space.name != name),
            Part::Search(_) => self.searches.retain(|search| search.name != name),
            Part::Machine(_) => self.machines.retain(|machine| machine.name != name),
            Part::State { machine, .. } => {
                if let Some(machine) = self.machine_mut(machine) {
                    machine.states.retain(|state| state.name != name);
                    let touches = |place: &str| place == name;
                    machine.transitions.retain(|transition| {
                        !touches(&transition.to) && !transition.from.as_deref().is_some_and(touches)
                    });
                    if machine.entry == name
                        && let Some(first) = machine.states.first()
                    {
                        machine.entry.clone_from(&first.name);
                    }
                }
            }
            Part::Layer(_) => self.layers.retain(|layer| layer.name != name),
        }
        Ok(())
    }
}
