//! What boxes and texts can look like, property by property.

use crate::value::{Color, Value, color, write_color};

/// A length. Lengths are in units: a screen is 1080 units high, whatever its pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Size {
    /// As large as the content, or as the parent stretches it.
    #[default]
    Auto,
    Units(f32),
    /// Of the parent, 1 is all of it.
    Share(f32),
}

impl Size {
    fn parse(value: &Value) -> Result<Self, String> {
        let wrong = "needs a number, a share like \"50%\", or \"auto\"";
        match value {
            Value::Number(_) => Ok(Self::Units(value.number()?)),
            Value::Text(text) if text == "auto" => Ok(Self::Auto),
            Value::Text(text) => {
                let share = text.strip_suffix('%').and_then(|n| n.trim().parse().ok());
                let share = share.filter(|v: &f32| v.is_finite()).ok_or(wrong)?;
                Ok(Self::Share(share / 100.0))
            }
            _ => Err(wrong.to_owned()),
        }
    }
}

macro_rules! words {
    ($(#[$doc:meta])* $name:ident { $($(#[$more:meta])* $word:literal => $variant:ident),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub enum $name { $($(#[$more])* $variant),+ }

        impl $name {
            /// How scripts and files write them.
            pub const WORDS: &[&str] = &[$($word),+];

            const fn word(self) -> &'static str {
                match self { $(Self::$variant => $word),+ }
            }

            fn parse(value: &Value) -> Result<Self, String> {
                match value.text()? {
                    $($word => Ok(Self::$variant),)+
                    _ => Err(format!("has to be one of {}", [$($word),+].join(", "))),
                }
            }
        }
    };
}

words!(
    /// Where children go across the direction of their parent.
    Align { #[default] "stretch" => Stretch, "start" => Start, "center" => Center, "end" => End, "baseline" => Baseline }
);
words!(
    /// Where children go along the direction of their parent.
    Justify { #[default] "start" => Start, "center" => Center, "end" => End, "between" => Between, "around" => Around, "evenly" => Evenly }
);
words!(TextAlign { #[default] "start" => Start, "center" => Center, "end" => End });
words!(
    /// How a change goes from one look to the next.
    Ease { "linear" => Linear, "in" => In, #[default] "out" => Out, "in_out" => InOut, "back" => Back, "bounce" => Bounce }
);

impl Ease {
    /// 0 to 1 into 0 to 1. `Back` goes over the end for a moment.
    pub fn at(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        let back = 1.0 - t;
        match self {
            Self::Linear => t,
            Self::In => t * t * t,
            Self::Out => 1.0 - back * back * back,
            Self::InOut if t < 0.5 => 4.0 * t * t * t,
            Self::InOut => 1.0 - 4.0 * back * back * back,
            Self::Back => 1.0 - back * back * (2.7 * back - 1.7),
            Self::Bounce => {
                let (n, d) = (7.5625, 2.75);
                let part = |off: f32, up: f32| n * (t - off / d) * (t - off / d) + up;
                if t < 1.0 / d {
                    part(0.0, 0.0)
                } else if t < 2.0 / d {
                    part(1.5, 0.75)
                } else if t < 2.5 / d {
                    part(2.25, 0.9375)
                } else {
                    part(2.625, 0.984_375)
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    pub color: Color,
    pub offset: [f32; 2],
    pub blur: f32,
}

impl Shadow {
    const NONE: Self = Self {
        color: [0.0; 4],
        offset: [0.0; 2],
        blur: 0.0,
    };

    /// `{ colour, blur }`, or `{ colour, blur, x, y }`.
    fn parse(value: &Value) -> Result<Self, String> {
        let wrong = "needs { colour, blur } or { colour, blur, x, y }";
        let Value::List(list) = value else {
            return Err(wrong.to_owned());
        };
        let offset = match &list[..] {
            [_, _] => [0.0; 2],
            [_, _, x, y] => [x.number()?, y.number()?],
            _ => return Err(wrong.to_owned()),
        };
        Ok(Self {
            color: color(&list[0])?,
            blur: list[1].at_least_zero()?,
            offset,
        })
    }
}

/// A plain colour, or two that run into each other.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fill {
    pub from: Color,
    pub to: Color,
    /// Degrees: 0 runs to the right, 90 down.
    pub angle: f32,
}

impl Fill {
    pub const fn plain(color: Color) -> Self {
        Self {
            from: color,
            to: color,
            angle: 0.0,
        }
    }

    fn parse(value: &Value) -> Result<Self, String> {
        // Three numbers are a colour. Two or three things that start with a colour are a gradient.
        if let Value::List(list) = value
            && matches!(list.first(), Some(Value::Text(_) | Value::List(_)))
        {
            let angle = match &list[..] {
                [_, _] => 90.0,
                [_, _, angle] => angle.number()?,
                _ => return Err("needs a colour, or { from, to, angle }".to_owned()),
            };
            return Ok(Self {
                from: color(&list[0])?,
                to: color(&list[1])?,
                angle,
            });
        }
        color(value).map(Self::plain)
    }
}

/// Everything about how a node looks and how much room it takes.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub width: Size,
    pub height: Size,
    pub min_width: Size,
    pub min_height: Size,
    pub max_width: Size,
    pub max_height: Size,
    /// Width by height.
    pub aspect: Option<f32>,
    pub grow: f32,
    pub shrink: f32,
    /// Left, top, right, bottom.
    pub margin: [f32; 4],
    pub padding: [f32; 4],
    /// Between children, across and down.
    pub gap: [f32; 2],
    pub align: Align,
    pub justify: Justify,
    /// Instead of the parent's `align`.
    pub align_self: Option<Align>,
    /// Children go to another line when there is no room.
    pub wrap: bool,
    /// Out of the flow, this far from the parent's left, top, right and bottom edges.
    pub at: Option<[Option<Size>; 4]>,
    /// What sticks out is cut off.
    pub clip: bool,

    pub background: Fill,
    pub border: f32,
    pub border_color: Color,
    /// Top left, top right, bottom right, bottom left.
    pub radius: [f32; 4],
    pub shadow: Shadow,
    pub opacity: f32,
    /// Moves, sizes and turns the picture. The room it takes stays.
    pub offset: [f32; 2],
    pub scale: f32,
    pub rotate: f32,
    /// Colour of an image, a mark in a box or the full part of a slider.
    pub accent: Color,
    /// Seconds that changes of these take.
    pub transition: f32,
    pub ease: Ease,
    /// Clicks go through to what is behind.
    pub through: bool,

    /// In a language that is read from the right the insides are turned around: the first of a row
    /// is on the right, and so is the start of a text. This and what texts look like go down to the
    /// children.
    pub mirror: bool,
    /// Whether the language is read from the right, and whether the part it is in is turned.
    pub(crate) from_right: bool,
    pub(crate) in_turned: bool,

    pub text: TextStyle,
    pub text_align: TextAlign,
    /// Texts go on in the next line when there is no room.
    pub text_wrap: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    pub color: Color,
    pub size: f32,
    /// 400 is regular, 700 bold.
    pub weight: u16,
    pub italic: bool,
    /// Asset name of a font file. Empty is the built-in one.
    pub font: String,
    pub outline: f32,
    pub outline_color: Color,
    pub shadow: Shadow,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            color: [1.0; 4],
            size: 28.0,
            weight: 400,
            italic: false,
            font: String::new(),
            outline: 0.0,
            outline_color: [0.0, 0.0, 0.0, 1.0],
            shadow: Shadow::NONE,
        }
    }
}

impl Default for Style {
    fn default() -> Self {
        Self {
            width: Size::Auto,
            height: Size::Auto,
            min_width: Size::Auto,
            min_height: Size::Auto,
            max_width: Size::Auto,
            max_height: Size::Auto,
            aspect: None,
            grow: 0.0,
            shrink: 1.0,
            margin: [0.0; 4],
            padding: [0.0; 4],
            gap: [0.0; 2],
            align: Align::Stretch,
            justify: Justify::Start,
            align_self: None,
            wrap: false,
            at: None,
            clip: false,
            background: Fill::plain([0.0; 4]),
            border: 0.0,
            border_color: [1.0; 4],
            radius: [0.0; 4],
            shadow: Shadow::NONE,
            opacity: 1.0,
            offset: [0.0; 2],
            scale: 1.0,
            rotate: 0.0,
            accent: [1.0; 4],
            transition: 0.0,
            ease: Ease::Out,
            through: false,
            mirror: true,
            from_right: false,
            in_turned: false,
            text: TextStyle::default(),
            text_align: TextAlign::Start,
            text_wrap: true,
        }
    }
}

/// One property with its value.
#[derive(Clone, Debug, PartialEq)]
pub enum Prop {
    Width(Size),
    Height(Size),
    MinWidth(Size),
    MinHeight(Size),
    MaxWidth(Size),
    MaxHeight(Size),
    Aspect(f32),
    Grow(f32),
    Shrink(f32),
    Margin([f32; 4]),
    Padding([f32; 4]),
    Gap([f32; 2]),
    Align(Align),
    Justify(Justify),
    AlignSelf(Align),
    Wrap(bool),
    At([Option<Size>; 4]),
    Edge(usize, Size),
    Clip(bool),
    Background(Fill),
    Border(f32),
    BorderColor(Color),
    Radius([f32; 4]),
    Shadow(Shadow),
    Opacity(f32),
    Offset([f32; 2]),
    Scale(f32),
    Rotate(f32),
    Accent(Color),
    Transition(f32),
    Ease(Ease),
    Through(bool),
    Mirror(bool),
    Color(Color),
    TextSize(f32),
    Weight(u16),
    Italic(bool),
    Font(String),
    Outline(f32),
    OutlineColor(Color),
    TextShadow(Shadow),
    TextAlign(TextAlign),
    TextWrap(bool),
}

/// Lengths far beyond any screen, which only a mistake gives.
const FAR: f32 = 1e6;

impl Prop {
    /// Whether it counts for a [`crate::Span`].
    pub const fn is_about_text(&self) -> bool {
        matches!(
            self,
            Self::Color(_)
                | Self::TextSize(_)
                | Self::Weight(_)
                | Self::Italic(_)
                | Self::Font(_)
                | Self::Outline(_)
                | Self::OutlineColor(_)
                | Self::TextShadow(_)
        )
    }

    /// Reads a property as a script writes it. `None` if there is none of that name.
    pub fn parse(name: &str, value: &Value) -> Option<Result<Self, String>> {
        let near = |v: Result<f32, String>| {
            v.and_then(|v| {
                (v.abs() <= FAR)
                    .then_some(v)
                    .ok_or("is too large".to_owned())
            })
        };
        let size = || Size::parse(value);
        let parsed = match name {
            "width" => size().map(Self::Width),
            "height" => size().map(Self::Height),
            "min_width" => size().map(Self::MinWidth),
            "min_height" => size().map(Self::MinHeight),
            "max_width" => size().map(Self::MaxWidth),
            "max_height" => size().map(Self::MaxHeight),
            "aspect" => value.number().and_then(|v| match v > 0.0 {
                true => Ok(Self::Aspect(v)),
                false => Err("has to be above zero".to_owned()),
            }),
            "grow" => value.at_least_zero().map(Self::Grow),
            "shrink" => value.at_least_zero().map(Self::Shrink),
            "margin" => value.sides().map(Self::Margin),
            "padding" => value.sides().map(Self::Padding),
            "gap" => value.pair().map(Self::Gap),
            "align" => Align::parse(value).map(Self::Align),
            "justify" => Justify::parse(value).map(Self::Justify),
            "align_self" => Align::parse(value).map(Self::AlignSelf),
            "wrap" => value.flag().map(Self::Wrap),
            "left" => size().map(|s| Self::Edge(0, s)),
            "top" => size().map(|s| Self::Edge(1, s)),
            "right" => size().map(|s| Self::Edge(2, s)),
            "bottom" => size().map(|s| Self::Edge(3, s)),
            "clip" => value.flag().map(Self::Clip),
            "background" => Fill::parse(value).map(Self::Background),
            "border" => near(value.at_least_zero()).map(Self::Border),
            "border_color" => color(value).map(Self::BorderColor),
            "radius" => value.sides().map(Self::Radius),
            "shadow" => Shadow::parse(value).map(Self::Shadow),
            "opacity" => value.number().map(|v| Self::Opacity(v.clamp(0.0, 1.0))),
            "offset" => value.pair().map(Self::Offset),
            "scale" => near(value.at_least_zero()).map(Self::Scale),
            "rotate" => near(value.number()).map(Self::Rotate),
            "accent" => color(value).map(Self::Accent),
            "transition" => value.at_least_zero().map(Self::Transition),
            "ease" => Ease::parse(value).map(Self::Ease),
            "through" => value.flag().map(Self::Through),
            "mirror" => value.flag().map(Self::Mirror),
            "color" => color(value).map(Self::Color),
            "text_size" => value
                .number()
                .and_then(|v| match (1.0..=1000.0).contains(&v) {
                    true => Ok(Self::TextSize(v)),
                    false => Err("has to be from 1 to 1000".to_owned()),
                }),
            "weight" => value
                .number()
                .and_then(|v| match (100.0..=900.0).contains(&v) {
                    true => Ok(Self::Weight(v as u16)),
                    false => Err("has to be from 100 to 900".to_owned()),
                }),
            "italic" => value.flag().map(Self::Italic),
            "font" => value.text().map(|v| Self::Font(v.to_owned())),
            "outline" => (value.at_least_zero()).map(|v| Self::Outline(v.min(24.0))),
            "outline_color" => color(value).map(Self::OutlineColor),
            "text_shadow" => Shadow::parse(value).map(Self::TextShadow),
            "text_align" => TextAlign::parse(value).map(Self::TextAlign),
            "text_wrap" => value.flag().map(Self::TextWrap),
            _ => return None,
        };
        Some(parsed.map_err(|problem| format!("`{name}` {problem}")))
    }
}

impl Size {
    fn write(self) -> Value {
        match self {
            Self::Auto => Value::Text("auto".to_owned()),
            Self::Units(v) => Value::Number(v),
            Self::Share(v) => Value::Text(format!("{}%", v * 100.0)),
        }
    }
}

impl Shadow {
    fn write(&self) -> Value {
        let [x, y] = self.offset;
        let mut list = vec![write_color(self.color)];
        list.extend([self.blur, x, y].map(Value::Number));
        Value::List(list)
    }
}

impl Fill {
    fn write(&self) -> Value {
        if self.from == self.to {
            return write_color(self.from);
        }
        let [from, to] = [self.from, self.to].map(write_color);
        Value::List(vec![from, to, Value::Number(self.angle)])
    }
}

impl Prop {
    /// Its name and value as [`Self::parse`] reads them. `None` for [`Self::At`], which nobody
    /// writes.
    pub fn write(&self) -> Option<(&'static str, Value)> {
        let word = |word: &str| Value::Text(word.to_owned());
        let list = |list: &[f32]| Value::List(list.iter().copied().map(Value::Number).collect());
        Some(match self {
            Self::Width(v) => ("width", v.write()),
            Self::Height(v) => ("height", v.write()),
            Self::MinWidth(v) => ("min_width", v.write()),
            Self::MinHeight(v) => ("min_height", v.write()),
            Self::MaxWidth(v) => ("max_width", v.write()),
            Self::MaxHeight(v) => ("max_height", v.write()),
            Self::Aspect(v) => ("aspect", Value::Number(*v)),
            Self::Grow(v) => ("grow", Value::Number(*v)),
            Self::Shrink(v) => ("shrink", Value::Number(*v)),
            Self::Margin(v) => ("margin", list(v)),
            Self::Padding(v) => ("padding", list(v)),
            Self::Gap(v) => ("gap", list(v)),
            Self::Align(v) => ("align", word(v.word())),
            Self::Justify(v) => ("justify", word(v.word())),
            Self::AlignSelf(v) => ("align_self", word(v.word())),
            Self::Wrap(v) => ("wrap", Value::Flag(*v)),
            Self::At(_) => return None,
            Self::Edge(edge, v) => (*["left", "top", "right", "bottom"].get(*edge)?, v.write()),
            Self::Clip(v) => ("clip", Value::Flag(*v)),
            Self::Background(v) => ("background", v.write()),
            Self::Border(v) => ("border", Value::Number(*v)),
            Self::BorderColor(v) => ("border_color", write_color(*v)),
            Self::Radius(v) => ("radius", list(v)),
            Self::Shadow(v) => ("shadow", v.write()),
            Self::Opacity(v) => ("opacity", Value::Number(*v)),
            Self::Offset(v) => ("offset", list(v)),
            Self::Scale(v) => ("scale", Value::Number(*v)),
            Self::Rotate(v) => ("rotate", Value::Number(*v)),
            Self::Accent(v) => ("accent", write_color(*v)),
            Self::Transition(v) => ("transition", Value::Number(*v)),
            Self::Ease(v) => ("ease", word(v.word())),
            Self::Through(v) => ("through", Value::Flag(*v)),
            Self::Mirror(v) => ("mirror", Value::Flag(*v)),
            Self::Color(v) => ("color", write_color(*v)),
            Self::TextSize(v) => ("text_size", Value::Number(*v)),
            Self::Weight(v) => ("weight", Value::Number(f32::from(*v))),
            Self::Italic(v) => ("italic", Value::Flag(*v)),
            Self::Font(v) => ("font", word(v)),
            Self::Outline(v) => ("outline", Value::Number(*v)),
            Self::OutlineColor(v) => ("outline_color", write_color(*v)),
            Self::TextShadow(v) => ("text_shadow", v.write()),
            Self::TextAlign(v) => ("text_align", word(v.word())),
            Self::TextWrap(v) => ("text_wrap", Value::Flag(*v)),
        })
    }
}

pub(crate) fn turn_sides<T>([left, top, right, bottom]: [T; 4], turned: bool) -> [T; 4] {
    match turned {
        true => [right, top, left, bottom],
        false => [left, top, right, bottom],
    }
}

impl Style {
    /// The style of a child before its own properties: only what texts look like and
    /// whether it is turned come along.
    pub(crate) fn below(parent: &Self) -> Self {
        Self {
            text: parent.text.clone(),
            mirror: parent.mirror,
            from_right: parent.from_right,
            in_turned: parent.turned(),
            ..Self::default()
        }
    }

    /// Whether what is inside runs from the right to the left.
    pub(crate) fn turned(&self) -> bool {
        self.from_right && self.mirror
    }

    /// Padding as it is on the picture: left, top, right, bottom.
    pub(crate) fn padding_seen(&self) -> [f32; 4] {
        turn_sides(self.padding, self.turned())
    }

    /// Of the corners on the picture, from the top left one clockwise.
    pub(crate) fn radius_seen(&self) -> [f32; 4] {
        let [a, b, c, d] = self.radius;
        if self.turned() {
            [b, a, d, c]
        } else {
            self.radius
        }
    }

    pub(crate) fn apply(&mut self, props: &[Prop]) {
        for prop in props {
            match prop.clone() {
                Prop::Width(v) => self.width = v,
                Prop::Height(v) => self.height = v,
                Prop::MinWidth(v) => self.min_width = v,
                Prop::MinHeight(v) => self.min_height = v,
                Prop::MaxWidth(v) => self.max_width = v,
                Prop::MaxHeight(v) => self.max_height = v,
                Prop::Aspect(v) => self.aspect = Some(v),
                Prop::Grow(v) => self.grow = v,
                Prop::Shrink(v) => self.shrink = v,
                Prop::Margin(v) => self.margin = v,
                Prop::Padding(v) => self.padding = v,
                Prop::Gap(v) => self.gap = v,
                Prop::Align(v) => self.align = v,
                Prop::Justify(v) => self.justify = v,
                Prop::AlignSelf(v) => self.align_self = Some(v),
                Prop::Wrap(v) => self.wrap = v,
                Prop::At(v) => self.at = Some(v),
                Prop::Edge(edge, v) => self.at.get_or_insert([None; 4])[edge] = Some(v),
                Prop::Clip(v) => self.clip = v,
                Prop::Background(v) => self.background = v,
                Prop::Border(v) => self.border = v,
                Prop::BorderColor(v) => self.border_color = v,
                Prop::Radius(v) => self.radius = v,
                Prop::Shadow(v) => self.shadow = v,
                Prop::Opacity(v) => self.opacity = v,
                Prop::Offset(v) => self.offset = v,
                Prop::Scale(v) => self.scale = v,
                Prop::Rotate(v) => self.rotate = v,
                Prop::Accent(v) => self.accent = v,
                Prop::Transition(v) => self.transition = v,
                Prop::Ease(v) => self.ease = v,
                Prop::Through(v) => self.through = v,
                Prop::Mirror(v) => self.mirror = v,
                Prop::Color(v) => self.text.color = v,
                Prop::TextSize(v) => self.text.size = v,
                Prop::Weight(v) => self.text.weight = v,
                Prop::Italic(v) => self.text.italic = v,
                Prop::Font(v) => self.text.font = v,
                Prop::Outline(v) => self.text.outline = v,
                Prop::OutlineColor(v) => self.text.outline_color = v,
                Prop::TextShadow(v) => self.text.shadow = v,
                Prop::TextAlign(v) => self.text_align = v,
                Prop::TextWrap(v) => self.text_wrap = v,
            }
        }
    }

    /// What can change little by little.
    pub(crate) fn look(&self) -> Look {
        Look {
            background: self.background,
            border_color: self.border_color,
            shadow: self.shadow,
            opacity: self.opacity,
            offset: self.offset,
            scale: self.scale,
            rotate: self.rotate,
            accent: self.accent,
            color: self.text.color,
        }
    }
}

/// The part of a style that goes smoothly from one state to the next.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Look {
    pub background: Fill,
    pub border_color: Color,
    pub shadow: Shadow,
    pub opacity: f32,
    pub offset: [f32; 2],
    pub scale: f32,
    pub rotate: f32,
    pub accent: Color,
    pub color: Color,
}

impl Look {
    pub fn between(from: &Self, to: &Self, t: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        fn all<const N: usize>(a: [f32; N], b: [f32; N], t: f32) -> [f32; N] {
            std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
        }
        // A colour that comes out of nothing has its own hue from the start.
        let tint = |a: Color, b: Color| {
            let hue = |c: Color, other: Color| match c[3] > 0.0 {
                true => c,
                false => [other[0], other[1], other[2], 0.0],
            };
            all(hue(a, b), hue(b, a), t).map(|v| v.clamp(0.0, 1.0))
        };
        Self {
            background: Fill {
                from: tint(from.background.from, to.background.from),
                to: tint(from.background.to, to.background.to),
                angle: mix(from.background.angle, to.background.angle),
            },
            border_color: tint(from.border_color, to.border_color),
            shadow: Shadow {
                color: tint(from.shadow.color, to.shadow.color),
                offset: all(from.shadow.offset, to.shadow.offset, t),
                blur: mix(from.shadow.blur, to.shadow.blur).max(0.0),
            },
            opacity: mix(from.opacity, to.opacity).clamp(0.0, 1.0),
            offset: all(from.offset, to.offset, t),
            scale: mix(from.scale, to.scale).max(0.0),
            rotate: mix(from.rotate, to.rotate),
            accent: tint(from.accent, to.accent),
            color: tint(from.color, to.color),
        }
    }
}
