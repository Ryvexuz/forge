//! What a screen is made of, as a game describes it.

use crate::style::{Align, Fill, Justify, Prop, Size};
use crate::value::Color;

/// How a picture fits into its box.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Fit {
    /// All of it, with the box showing at two sides.
    #[default]
    Contain,
    /// The whole box, with two sides of the picture cut off.
    Cover,
    /// Pulled into the shape of the box.
    Fill,
    /// Corners keep their shape, and only what is between them is pulled. In pixels of the
    /// picture from the left, top, right and bottom.
    Slices([f32; 4]),
}

/// A piece of text with a look of its own.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub text: String,
    /// Only those about text count.
    pub props: Vec<Prop>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Kind {
    /// Children side by side.
    Row,
    /// Children below each other.
    #[default]
    Column,
    /// Children over each other, the last one in front.
    Stack,
    /// Children in this many equal columns.
    Grid(u16),
    /// A column, or with `across` a row, that moves when it has no room.
    Scroll {
        across: bool,
    },
    Text(Vec<Span>),
    Image {
        asset: String,
        fit: Fit,
        /// Left, top, width and height of the part to show, as shares.
        part: [f32; 4],
    },
    Toggle {
        on: bool,
    },
    Slider {
        value: f32,
        min: f32,
        max: f32,
        /// Zero goes smoothly.
        step: f32,
    },
    /// Text the player types.
    Field {
        text: String,
        hint: String,
        /// Most characters.
        limit: usize,
        /// Shows dots.
        secret: bool,
    },
}

/// What a node is doing. Later ones win over earlier ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The pointer is over it.
    Hover,
    /// Keys and gamepad go to it.
    Focused,
    Pressed,
    /// A switch that is on.
    Checked,
    Disabled,
}

impl State {
    pub const ALL: [(&'static str, Self); 5] = [
        ("hover", Self::Hover),
        ("focused", Self::Focused),
        ("pressed", Self::Pressed),
        ("checked", Self::Checked),
        ("disabled_style", Self::Disabled),
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// A click, or the accept button.
    Press,
    /// A control has another value.
    Change,
    /// Enter in a text field.
    Submit,
    /// The pointer or the focus came to it.
    Enter,
    /// The back button, anywhere in the screen.
    Back,
}

impl When {
    pub const ALL: [(&'static str, Self); 5] = [
        ("on_press", Self::Press),
        ("on_change", Self::Change),
        ("on_submit", Self::Submit),
        ("on_enter", Self::Enter),
        ("on_back", Self::Back),
    ];
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    /// Tells nodes with the same parent apart, so that one keeps its state when others come and
    /// go. Without a key its place counts.
    pub key: Option<String>,
    pub kind: Kind,
    pub props: Vec<Prop>,
    pub states: Vec<(State, Vec<Prop>)>,
    /// It appears like this and goes to its own look in the time of `transition`.
    pub enter: Vec<Prop>,
    /// It goes to this before it disappears.
    pub leave: Vec<Prop>,
    pub disabled: bool,
    /// Gets the focus when the screen opens.
    pub focus: bool,
    /// Numbers that come back in [`crate::Event::handler`].
    pub handlers: Vec<(When, u64)>,
    pub children: Vec<Node>,
}

pub(crate) const ACCENT: Color = [0.98, 0.72, 0.2, 1.0];
const PANEL: Color = [0.13, 0.15, 0.19, 0.95];
const RAISED: Color = [0.2, 0.23, 0.29, 0.98];

impl Node {
    /// Whether both are the same but for who hears of them and what is in them.
    pub(crate) fn looks_like(&self, other: &Self) -> bool {
        let Self {
            key,
            kind,
            props,
            states,
            enter,
            leave,
            disabled,
            focus: _,
            handlers: _,
            children: _,
        } = other;
        self.key == *key
            && self.kind == *kind
            && self.props == *props
            && self.states == *states
            && self.enter == *enter
            && self.leave == *leave
            && self.disabled == *disabled
    }

    pub fn new(kind: Kind) -> Self {
        let props = match kind {
            Kind::Toggle { .. } => vec![
                Prop::Width(Size::Units(56.0)),
                Prop::Height(Size::Units(32.0)),
                Prop::Shrink(0.0),
                Prop::AlignSelf(Align::Center),
                Prop::Radius([16.0; 4]),
                Prop::Background(Fill::plain(RAISED)),
                Prop::Accent(ACCENT),
                Prop::Transition(0.12),
            ],
            Kind::Slider { .. } => vec![
                Prop::Width(Size::Units(260.0)),
                Prop::Height(Size::Units(28.0)),
                Prop::AlignSelf(Align::Center),
                Prop::Background(Fill::plain(RAISED)),
                Prop::Accent(ACCENT),
                Prop::Transition(0.12),
            ],
            Kind::Field { .. } => vec![
                Prop::MinWidth(Size::Units(220.0)),
                Prop::Padding([14.0, 10.0, 14.0, 10.0]),
                Prop::Radius([8.0; 4]),
                Prop::Background(Fill::plain(PANEL)),
                Prop::Border(2.0),
                Prop::BorderColor(RAISED),
                Prop::Accent(ACCENT),
                Prop::Transition(0.12),
            ],
            _ => Vec::new(),
        };
        Self {
            kind,
            props,
            ..Self::default()
        }
    }

    pub fn text(text: impl Into<String>) -> Self {
        Self::new(Kind::Text(vec![Span {
            text: text.into(),
            props: Vec::new(),
        }]))
    }

    /// A box to press, with a plain look that properties can change.
    pub fn button(children: Vec<Self>) -> Self {
        Self {
            kind: Kind::Row,
            props: vec![
                Prop::Padding([24.0, 12.0, 24.0, 12.0]),
                Prop::Gap([12.0; 2]),
                Prop::Align(Align::Center),
                Prop::Justify(Justify::Center),
                Prop::Radius([8.0; 4]),
                Prop::Background(Fill::plain(PANEL)),
                Prop::Accent(ACCENT),
                Prop::Transition(0.12),
            ],
            states: vec![
                (State::Hover, vec![Prop::Background(Fill::plain(RAISED))]),
                (State::Focused, vec![Prop::Background(Fill::plain(RAISED))]),
                (State::Pressed, vec![Prop::Scale(0.97)]),
                (State::Disabled, vec![Prop::Opacity(0.45)]),
            ],
            children,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with(mut self, props: impl IntoIterator<Item = Prop>) -> Self {
        self.props.extend(props);
        self
    }

    #[must_use]
    pub fn key(mut self, key: &str) -> Self {
        self.key = Some(key.to_owned());
        self
    }

    #[must_use]
    pub fn on(mut self, when: When, handler: u64) -> Self {
        self.handlers.push((when, handler));
        self
    }

    #[must_use]
    pub fn holding(mut self, children: impl IntoIterator<Item = Self>) -> Self {
        self.children.extend(children);
        self
    }

    /// The pictures and fonts it asks for, with everything in it.
    pub fn assets(&self, picture: &mut dyn FnMut(&str), font: &mut dyn FnMut(&str)) {
        if let Kind::Image { asset, .. } = &self.kind
            && !asset.is_empty()
        {
            picture(asset);
        }
        let mut spans: &[Span] = &[];
        if let Kind::Text(all) = &self.kind {
            spans = all;
        }
        let props = [&self.props, &self.enter, &self.leave].into_iter();
        let props = (props.chain(self.states.iter().map(|(_, props)| props)))
            .chain(spans.iter().map(|span| &span.props));
        for prop in props.flatten() {
            if let Prop::Font(name) = prop
                && !name.is_empty()
            {
                font(name);
            }
        }
        for child in &self.children {
            child.assets(picture, font);
        }
    }

    /// Whether the player can do something with it.
    pub(crate) fn reacts(&self) -> bool {
        let control = matches!(
            self.kind,
            Kind::Toggle { .. } | Kind::Slider { .. } | Kind::Field { .. }
        );
        control || self.handler(When::Press).is_some()
    }

    pub(crate) fn handler(&self, when: When) -> Option<u64> {
        let found = self.handlers.iter().rev().find(|(w, _)| *w == when);
        found.map(|(_, handler)| *handler)
    }
}
