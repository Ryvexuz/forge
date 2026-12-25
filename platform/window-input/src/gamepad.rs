//! What is written on the buttons of a gamepad, for menus and hints on the screen.
//!
//! Buttons are told apart by where they are: `South` is the lower one of the four on the right. What
//! is written there depends on who made the gamepad. On a Nintendo one A and B, and X and Y, are the
//! other way round than on an Xbox one.

use crate::events::{GamepadAxis, GamepadButton};

/// Gamepads whose buttons have different names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GamepadModel {
    Xbox360,
    /// Xbox One and later.
    #[default]
    Xbox,
    PlayStation3,
    PlayStation4,
    PlayStation5,
    /// The Switch Pro Controller, and two Joy-Cons as one gamepad.
    Switch,
    /// One Joy-Con alone, held on its side. Its letters are turned as well, so they are not used.
    JoyCon,
    GameCube,
    /// The controller of the Steam Deck and its relatives.
    Steam,
    /// It works, but nobody knows what is written on it.
    Other,
}

/// Who made it, as far as players and pictures of buttons are concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GamepadBrand {
    Xbox,
    PlayStation,
    Nintendo,
    Other,
}

impl GamepadBrand {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Xbox => "xbox",
            Self::PlayStation => "playstation",
            Self::Nintendo => "nintendo",
            Self::Other => "other",
        }
    }
}

/// What is on one of the four buttons on the right.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GamepadFace {
    A,
    B,
    X,
    Y,
    Cross,
    Circle,
    Square,
    Triangle,
}

impl GamepadFace {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::X => "X",
            Self::Y => "Y",
            Self::Cross => "Cross",
            Self::Circle => "Circle",
            Self::Square => "Square",
            Self::Triangle => "Triangle",
        }
    }
}

/// The lower, right, left and upper button. `None` if it is not known what is on them.
pub type GamepadFaces = Option<[GamepadFace; 4]>;

/// Which gamepad it is, for the names of its buttons. Usually that of an Xbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GamepadKind {
    pub model: GamepadModel,
    pub faces: GamepadFaces,
}

impl Default for GamepadKind {
    fn default() -> Self {
        GamepadModel::default().into()
    }
}

/// With what such a gamepad usually has on its buttons.
impl From<GamepadModel> for GamepadKind {
    fn from(model: GamepadModel) -> Self {
        use GamepadFace::*;
        use GamepadModel::*;
        let faces = match model {
            Xbox360 | Xbox | Steam => Some([A, B, X, Y]),
            PlayStation3 | PlayStation4 | PlayStation5 => Some([Cross, Circle, Square, Triangle]),
            Switch => Some([B, A, Y, X]),
            GameCube => Some([A, X, B, Y]),
            JoyCon | Other => None,
        };
        Self { model, faces }
    }
}

impl GamepadKind {
    pub const fn brand(self) -> GamepadBrand {
        use GamepadModel::*;
        match self.model {
            Xbox360 | Xbox => GamepadBrand::Xbox,
            PlayStation3 | PlayStation4 | PlayStation5 => GamepadBrand::PlayStation,
            Switch | JoyCon | GameCube => GamepadBrand::Nintendo,
            Steam | Other => GamepadBrand::Other,
        }
    }

    /// The name of a button for players to read, such as `A`, `Cross` or `ZR`. Where nobody knows
    /// what is written on it, the name says where it is.
    pub fn button(self, button: GamepadButton) -> &'static str {
        use GamepadModel::*;
        let face = |at: usize, place| self.faces.map_or(place, |faces| faces[at].as_str());
        match button {
            GamepadButton::South => face(0, "Bottom button"),
            GamepadButton::East => face(1, "Right button"),
            GamepadButton::West => face(2, "Left button"),
            GamepadButton::North => face(3, "Top button"),
            GamepadButton::Back => match self.model {
                Xbox360 => "Back",
                Xbox | Steam => "View",
                PlayStation4 => "Share",
                PlayStation5 => "Create",
                Switch => "-",
                PlayStation3 | JoyCon | GameCube | Other => "Select",
            },
            GamepadButton::Guide => match self.model {
                PlayStation3 | PlayStation4 | PlayStation5 => "PS",
                Steam => "Steam",
                Switch | JoyCon | GameCube => "Home",
                Xbox360 | Xbox | Other => "Guide",
            },
            GamepadButton::Start => match self.model {
                Xbox | Steam => "Menu",
                PlayStation4 | PlayStation5 => "Options",
                Switch => "+",
                Xbox360 | PlayStation3 | JoyCon | GameCube | Other => "Start",
            },
            GamepadButton::LeftStick => match self.model {
                Xbox360 | Xbox => "LS",
                PlayStation3 | PlayStation4 | PlayStation5 | Steam => "L3",
                Switch | JoyCon | GameCube | Other => "Left stick button",
            },
            GamepadButton::RightStick => match self.model {
                Xbox360 | Xbox => "RS",
                PlayStation3 | PlayStation4 | PlayStation5 | Steam => "R3",
                Switch | JoyCon | GameCube | Other => "Right stick button",
            },
            GamepadButton::LeftShoulder => match self.model {
                Xbox360 | Xbox => "LB",
                PlayStation3 | PlayStation4 | PlayStation5 | Steam => "L1",
                Switch => "L",
                JoyCon | GameCube | Other => "Left shoulder",
            },
            GamepadButton::RightShoulder => match self.model {
                Xbox360 | Xbox => "RB",
                PlayStation3 | PlayStation4 | PlayStation5 | Steam => "R1",
                Switch => "R",
                GameCube => "Z",
                JoyCon | Other => "Right shoulder",
            },
            GamepadButton::DPadUp => "D-pad up",
            GamepadButton::DPadDown => "D-pad down",
            GamepadButton::DPadLeft => "D-pad left",
            GamepadButton::DPadRight => "D-pad right",
        }
    }

    /// The same for a stick or trigger. Both ways of a stick have one name.
    pub const fn axis(self, axis: GamepadAxis) -> &'static str {
        use GamepadModel::*;
        match axis {
            GamepadAxis::LeftX | GamepadAxis::LeftY => "Left stick",
            GamepadAxis::RightX | GamepadAxis::RightY => "Right stick",
            GamepadAxis::LeftTrigger => match self.model {
                Xbox360 | Xbox => "LT",
                PlayStation3 | PlayStation4 | PlayStation5 | Steam => "L2",
                Switch => "ZL",
                GameCube => "L",
                JoyCon | Other => "Left trigger",
            },
            GamepadAxis::RightTrigger => match self.model {
                Xbox360 | Xbox => "RT",
                PlayStation3 | PlayStation4 | PlayStation5 | Steam => "R2",
                Switch => "ZR",
                GameCube => "R",
                JoyCon | Other => "Right trigger",
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use GamepadButton::*;

    /// The four on the right, back, start, a shoulder, a stick and a trigger.
    fn names(model: GamepadModel) -> Vec<&'static str> {
        let kind = GamepadKind::from(model);
        let buttons = [
            South,
            East,
            West,
            North,
            Back,
            Start,
            LeftShoulder,
            LeftStick,
        ];
        let mut names: Vec<_> = buttons.into_iter().map(|b| kind.button(b)).collect();
        names.push(kind.axis(GamepadAxis::RightTrigger));
        names
    }

    #[test]
    fn every_maker_has_other_names_for_the_same_places() {
        let expected = [
            (GamepadModel::Xbox, "A B X Y View Menu LB LS RT"),
            (GamepadModel::Xbox360, "A B X Y Back Start LB LS RT"),
            (
                GamepadModel::PlayStation3,
                "Cross Circle Square Triangle Select Start L1 L3 R2",
            ),
            (
                GamepadModel::PlayStation4,
                "Cross Circle Square Triangle Share Options L1 L3 R2",
            ),
            (
                GamepadModel::PlayStation5,
                "Cross Circle Square Triangle Create Options L1 L3 R2",
            ),
            // The lower button of an Xbox is A, and that of a Switch is B.
            (GamepadModel::Switch, "B A Y X - + L Left stick button ZR"),
            (GamepadModel::Steam, "A B X Y View Menu L1 L3 R2"),
        ];
        for (model, line) in expected {
            assert_eq!(names(model).join(" "), line, "{model:?}");
        }
        assert_eq!(names(GamepadModel::GameCube)[..4], ["A", "X", "B", "Y"]);
    }

    #[test]
    fn an_unknown_one_is_named_by_places() {
        for model in [GamepadModel::Other, GamepadModel::JoyCon] {
            assert_eq!(
                names(model),
                [
                    "Bottom button",
                    "Right button",
                    "Left button",
                    "Top button",
                    "Select",
                    "Start",
                    "Left shoulder",
                    "Left stick button",
                    "Right trigger",
                ]
            );
        }
        assert_eq!(GamepadKind::default().brand().as_str(), "xbox");
        let one = GamepadKind::from(GamepadModel::JoyCon);
        assert_eq!(one.brand(), GamepadBrand::Nintendo);
    }
}
