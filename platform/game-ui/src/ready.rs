//! Screens to begin with.

use crate::def::ScreenDef;

macro_rules! ready {
    ($($name:literal $file:literal),+ $(,)?) => {
        /// Names and files of screens that are made for Forge.
        pub const READY_MADE: &[(&str, &str)] = &[$(
            ($name, include_str!(concat!("../examples/screens/", $file, ".bsui")))
        ),+];
    };
}

ready!(
    "Main Menu" "main_menu",
    "Pause Menu" "pause_menu",
    "Settings" "settings",
    "Display" "display",
    "Conversation" "conversation",
);

impl ScreenDef {
    /// One of [`READY_MADE`].
    pub fn ready_made(name: &str) -> Result<Self, String> {
        let found = READY_MADE.iter().find(|(known, _)| *known == name);
        let (_, text) = found.ok_or_else(|| format!("there is no `{name}`"))?;
        Self::from_json(text)
    }
}
