//! What a character does by itself, and whom it sees and hears.

use live_link::level_document::AssetKind;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::Rows;

use super::{Work, degrees, from_zero};

pub(super) fn file(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, name: &str) {
    work.file(
        rows,
        name,
        AssetKind::Mind,
        |parts| parts.mind.as_ref(),
        |parts, asset| parts.mind = asset,
    );
}

pub(super) fn senses(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    work.text(
        rows,
        "Looks out for",
        |parts| {
            let senses = parts.senses.as_ref();
            senses.map_or_else(String::new, |senses| senses.of.join(", "))
        },
        |parts, text| {
            // It has to look out for somebody, so without a tag the old ones stay.
            let tags = text.split(',').map(str::trim).filter(|tag| !tag.is_empty());
            let tags: Vec<String> = tags.map(str::to_owned).collect();
            if let Some(senses) = parts.senses.as_mut().filter(|_| !tags.is_empty()) {
                senses.of = tags;
            }
        },
    );
    let metres = || from_zero(NumberSpec::length());
    work.number(rows, "Sees as far as", metres(), Some(20.0), |c| {
        Some(&mut c.senses.as_mut()?.sight)
    });
    let angle = degrees(1.0, 360.0);
    work.number(rows, "Angle of sight", angle, Some(120.0), |c| {
        Some(&mut c.senses.as_mut()?.angle)
    });
    work.number(rows, "Notices all within", metres(), Some(1.5), |c| {
        Some(&mut c.senses.as_mut()?.near)
    });
    let seconds = || from_zero(NumberSpec::default());
    work.number(rows, "Seconds to notice", seconds(), Some(0.4), |c| {
        Some(&mut c.senses.as_mut()?.notice)
    });
    let hearing = from_zero(NumberSpec::percent());
    work.number(rows, "Hearing", hearing, Some(1.0), |c| {
        Some(&mut c.senses.as_mut()?.hearing)
    });
    work.number(rows, "Seconds to forget", seconds(), Some(8.0), |c| {
        Some(&mut c.senses.as_mut()?.remember)
    });
}
