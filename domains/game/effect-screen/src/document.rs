//! Particle effects as files that are open in an editor.

use studio_ui::document::Format;
use vfx::EffectDef;

pub struct EffectFormat;

pub type Document = studio_ui::document::Document<EffectFormat>;

impl Format for EffectFormat {
    type Content = EffectDef;
    type Error = String;

    fn read(text: &str) -> Result<EffectDef, String> {
        EffectDef::from_json(text)
    }

    fn write(effect: &EffectDef) -> Result<String, String> {
        effect.to_json()
    }

    fn check(effect: &EffectDef) -> Result<(), String> {
        effect.check()
    }

    fn words(error: &String) -> String {
        error.clone()
    }

    fn describe() -> String {
        EffectDef::describe()
    }
}
