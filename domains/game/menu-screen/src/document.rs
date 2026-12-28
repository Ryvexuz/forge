//! Screens as files that are open in an editor.

use game_ui::ScreenDef;
use studio_ui::document::Format;

use crate::parts::give_ids;

pub struct ScreenFormat;

pub type Document = studio_ui::document::Document<ScreenFormat>;

impl Format for ScreenFormat {
    type Content = ScreenDef;
    type Error = String;

    fn read(text: &str) -> Result<ScreenDef, String> {
        let mut screen = ScreenDef::from_json(text)?;
        give_ids(&mut screen);
        Ok(screen)
    }

    fn write(screen: &ScreenDef) -> Result<String, String> {
        screen.to_json()
    }

    fn check(screen: &ScreenDef) -> Result<(), String> {
        screen.check()
    }

    fn words(error: &String) -> String {
        error.clone()
    }

    fn describe() -> String {
        game_ui::DESCRIPTION.to_owned()
    }
}
