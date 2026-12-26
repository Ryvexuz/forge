//! The list from which nodes are added. Typing a few letters is enough.

use materials::{GROUPS, KINDS, Kind, MaterialDef, OUTPUT, ParameterKind, Wire};
use studio_ui::controls::search::{Entry, SearchList};
use studio_ui::egui::{Popup, PopupAnchor, PopupCloseBehavior, PopupKind};
use studio_ui::{Icon, Id, Pos2, Ui};

/// The end of a wire that something new is connected to.
#[derive(Clone, Debug, PartialEq)]
pub enum Link {
    /// The wire comes from this output.
    From(Wire),
    /// It goes to this input of a node.
    To(u32, String),
}

pub struct Finder {
    /// On the screen.
    at: Pos2,
    /// On the canvas.
    pub place: Pos2,
    pub link: Option<Link>,
    query: String,
    focused: bool,
    /// Where one types.
    field: Option<Id>,
}

/// What somebody picked.
#[derive(Clone, Debug)]
pub enum Pick {
    Kind(&'static Kind),
    /// One that is there.
    Parameter(String),
    NewParameter,
}

pub enum Found {
    Open,
    Closed,
    Picked(Pick),
}

impl Finder {
    pub fn new(at: Pos2, place: Pos2, link: Option<Link>) -> Self {
        Self {
            at,
            place,
            link,
            query: String::new(),
            focused: false,
            field: None,
        }
    }

    /// Whether one types here.
    pub fn has(&self, id: Id) -> bool {
        self.field == Some(id)
    }

    pub fn show(&mut self, ui: &Ui, def: &MaterialDef) -> Found {
        let mut picks = Vec::new();
        let mut entries = Vec::new();
        // Whatever takes the wire comes from it.
        let gives = matches!(self.link, Some(Link::From(_)));
        for group in GROUPS {
            let kinds = KINDS.iter().filter(|kind| {
                let own = matches!(kind.word, OUTPUT | "parameter");
                kind.group == group && !own && !(gives && kind.inputs.is_empty())
            });
            for kind in kinds {
                picks.push(Pick::Kind(kind));
                entries.push(Entry {
                    text: kind.title,
                    detail: kind.also,
                    right: group.to_owned(),
                    icon: None,
                    enabled: true,
                });
            }
        }
        if !gives {
            for parameter in &def.parameters {
                if matches!(parameter.kind, ParameterKind::Picture(_)) {
                    continue;
                }
                picks.push(Pick::Parameter(parameter.name.clone()));
                entries.push(Entry {
                    text: &parameter.name,
                    detail: "parameter",
                    right: "Parameters".to_owned(),
                    icon: Some(Icon::Settings),
                    enabled: true,
                });
            }
            picks.push(Pick::NewParameter);
            entries.push(Entry {
                text: "New Parameter",
                detail: "property variable exposed",
                right: "Parameters".to_owned(),
                icon: Some(Icon::Plus),
                enabled: true,
            });
        }
        let id = ui.scope_id().with("find a node");
        let mut open = true;
        let mut picked = None;
        let anchor = PopupAnchor::Position(self.at);
        Popup::new(id, ui.ctx().clone(), anchor, ui.layer_id())
            .kind(PopupKind::Popup)
            .accessible_name("Add Node")
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .open_bool(&mut open)
            .width(360.0)
            .show(|ui| {
                ui.set_width(360.0);
                let field = id.with("field");
                self.field = Some(field);
                if !ui.is_sizing_pass() && !self.focused {
                    self.focused = true;
                    ui.memory_mut(|memory| memory.request_focus(field));
                }
                let list = SearchList {
                    name: "Find a node",
                    hint: "Find a node",
                    rows: 14,
                };
                picked = list
                    .show(ui, field, &mut self.query, &entries, |_| 0)
                    .picked;
            });
        match picked.and_then(|at| picks.into_iter().nth(at)) {
            Some(pick) => Found::Picked(pick),
            None if open => Found::Open,
            None => Found::Closed,
        }
    }
}
