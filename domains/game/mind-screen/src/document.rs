//! Minds as files that are open in an editor.

use minds::MindDef;
use studio_ui::document::Format;

pub struct MindFormat;

pub type Document = studio_ui::document::Document<MindFormat>;

impl Format for MindFormat {
    type Content = MindDef;
    type Error = String;

    fn read(text: &str) -> Result<MindDef, String> {
        MindDef::from_json(text)
    }

    fn write(mind: &MindDef) -> Result<String, String> {
        mind.to_json()
    }

    fn check(mind: &MindDef) -> Result<(), String> {
        mind.check()
    }

    fn words(error: &String) -> String {
        error.clone()
    }

    fn describe() -> String {
        MindDef::describe()
    }
}
