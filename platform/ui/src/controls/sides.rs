//! What an editor has beside its picture: the parts of the document on the left and the properties
//! of what is chosen on the right. Where there is little room, both are in one column on the left,
//! so that the picture in the middle stays usable.

use std::ops::RangeInclusive;

use egui::{Frame, Margin, Panel, Ui};

use crate::theme::Palette;

/// Below this width both are in one column.
pub const NARROW: f32 = 1000.0;
/// The column at first, and how much it can be changed.
const COLUMN: f32 = 290.0;
const COLUMNS: RangeInclusive<f32> = 240.0..=420.0;
/// The least height for each of them in the column.
const LEAST: f32 = 120.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// First in every frame.
    Parts,
    Properties,
}

pub struct Sides<'a> {
    name: &'a str,
    parts: (f32, RangeInclusive<f32>),
    properties: (f32, RangeInclusive<f32>),
}

impl<'a> Sides<'a> {
    /// `name` is of the editor. Sizes that people set are remembered by it.
    pub fn new(name: &'a str) -> Self {
        Self {
            name,
            parts: (236.0, 180.0..=420.0),
            properties: (300.0, 230.0..=600.0),
        }
    }

    /// The width of the parts at first, and how much it can be changed.
    #[must_use]
    pub fn parts(self, width: f32, widths: RangeInclusive<f32>) -> Self {
        let parts = (width, widths);
        Self { parts, ..self }
    }

    #[must_use]
    pub fn properties(self, width: f32, widths: RangeInclusive<f32>) -> Self {
        let properties = (width, widths);
        Self { properties, ..self }
    }

    /// Shows both with `content`. The rest of `ui` is for the picture.
    pub fn show(self, ui: &mut Ui, mut content: impl FnMut(&mut Ui, Side)) {
        let fill = Palette::of(ui).panel;
        let frame = || Frame::new().fill(fill).inner_margin(Margin::same(4));
        let id = |what: &str| format!("{} {what}", self.name);
        if ui.available_width() < NARROW {
            Panel::left(id("side"))
                .frame(frame())
                .default_size(COLUMN)
                .size_range(COLUMNS)
                .show(ui, |ui| {
                    let height = ui.available_height();
                    Panel::top(id("parts above"))
                        .frame(Frame::new())
                        .resizable(true)
                        .default_size(height * 0.45)
                        .size_range(LEAST..=(height - LEAST).max(LEAST + 1.0))
                        .show(ui, |ui| content(ui, Side::Parts));
                    content(ui, Side::Properties);
                });
            return;
        }
        let (width, widths) = self.parts.clone();
        Panel::left(id("parts"))
            .frame(frame())
            .default_size(width)
            .size_range(widths)
            .show(ui, |ui| content(ui, Side::Parts));
        let (width, widths) = self.properties.clone();
        Panel::right(id("inspector"))
            .frame(frame())
            .default_size(width)
            .size_range(widths)
            .show(ui, |ui| content(ui, Side::Properties));
    }
}
