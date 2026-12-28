//! Sound banks as files that are open in an editor.

use game_runtime::world::SoundBank;
use studio_ui::document::Format;

pub struct BankFormat;

pub type Document = studio_ui::document::Document<BankFormat>;

impl Format for BankFormat {
    type Content = SoundBank;
    type Error = String;

    fn read(text: &str) -> Result<SoundBank, String> {
        SoundBank::read(text)
    }

    fn write(bank: &SoundBank) -> Result<String, String> {
        bank.to_json()
    }

    fn check(bank: &SoundBank) -> Result<(), String> {
        bank.check()
    }

    fn words(error: &String) -> String {
        error.clone()
    }

    fn describe() -> String {
        game_runtime::world::BANK_DESCRIPTION.to_owned()
    }
}
