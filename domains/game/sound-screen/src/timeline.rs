//! A piece of music bar by bar: its layers above each other, where it begins
//! again, and markers.

use game_audio::{MarkerPoint, MixerConfig, SoundData};
use game_runtime::world::{MusicSegmentDef, SoundBank};
use studio_ui::controls::button::Button;
use studio_ui::egui::WidgetInfo;
use studio_ui::{
    Align2, CursorIcon, Icon, Palette, PointerButton, Rect, RichText, Sense, Stroke, Ui, accesskit,
    pos2, theme, vec2,
};

use crate::sounds::Shown;
use crate::strip::{self, Scale, Strip};
use crate::trial::Tune;

/// Bank files count music in frames of the engine that games open.
pub fn rate() -> f64 {
    f64::from(MixerConfig::default().sample_rate)
}

/// Seconds from one beat to the next.
pub fn beat(segment: &MusicSegmentDef) -> f64 {
    60.0 / segment.bpm.max(1e-3) * 4.0 / f64::from(segment.time_sig.denominator.max(1))
}

/// Seconds from one bar to the next.
pub fn bar(segment: &MusicSegmentDef) -> f64 {
    beat(segment) * f64::from(segment.time_sig.numerator.max(1))
}

/// Seconds until the piece begins again. `first` is its first sound.
pub fn length(segment: &MusicSegmentDef, first: Option<&SoundData>) -> f64 {
    let own = segment.length_frames.map(|frames| frames as f64 / rate());
    own.or(first.map(SoundData::duration_secs)).unwrap_or(0.0)
}

const RULER: f32 = 34.0;
/// Lowest and highest picture of a layer.
const LAYER: [f32; 2] = [72.0, 160.0];

#[derive(Default)]
pub struct Timeline {
    strip: Strip,
    /// The piece that shows.
    name: String,
    pub focused: bool,
}

impl Timeline {
    pub fn show(&mut self, ui: &mut Ui, shown: &mut Shown<'_>, name: &str) {
        let Some(segment) = shown.document.now().music.segments.get(name).cloned() else {
            return;
        };
        if self.name != name {
            name.clone_into(&mut self.name);
            self.strip = Strip::default();
        }
        self.toolbar(ui, shown, &segment);
        let (area, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let label = format!("Timeline of {name}");
        response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Canvas, true, &label));
        if response.clicked() {
            response.request_focus();
        }
        self.focused = response.has_focus();

        let layers: Vec<_> = (segment.layers.iter())
            .map(|layer| shown.sound(ui, &layer.sound))
            .collect();
        let longest = layers.iter().flatten().flatten();
        let longest = longest.map(|sound| sound.data.duration_secs());
        let longest = longest.fold(0.0, f64::max);
        let first = match layers.first() {
            Some(Some(Ok(sound))) => Some(sound.data.clone()),
            _ => None,
        };
        let end = length(&segment, first.as_deref());
        let all = longest.max(end).max(bar(&segment));
        let scale = self.strip.update(ui, &response, area, all);

        let p = Palette::of(ui);
        let painter = ui.painter().with_clip_rect(area);
        painter.rect_filled(area, 0.0, p.window);
        let ruler = Rect::from_min_size(area.min, vec2(area.width(), RULER));
        painter.rect_filled(ruler, 0.0, p.bar);

        let each = (area.height() - RULER) / segment.layers.len().max(1) as f32 - 4.0;
        let each = each.clamp(LAYER[0], LAYER[1]);
        for (index, (layer, sound)) in segment.layers.iter().zip(&layers).enumerate() {
            let top = ruler.bottom() + 4.0 + index as f32 * (each + 4.0);
            let size = vec2(area.width(), each);
            let row = Rect::from_min_size(pos2(area.left(), top), size);
            painter.rect_filled(row, 0.0, p.field);
            let row = scale.within(row);
            let clipped = painter.with_clip_rect(row.area.intersect(area));
            let text = match sound {
                None => format!("{}: reading the file…", layer.name),
                Some(Err(error)) => format!("{}: {error}", layer.name),
                Some(Ok(sound)) => {
                    (self.strip).wave(&clipped, index, row, sound, f64::MAX, p.accent);
                    layer.name.clone()
                }
            };
            let at = row.area.left_top() + vec2(6.0, 4.0);
            clipped.text(at, Align2::LEFT_TOP, text, theme::small(), p.text);
        }
        grid(ui, area, scale, &segment);
        // What comes after the end is not heard.
        let after = scale.x(end).max(area.left());
        if after < area.right() {
            let rest = Rect::from_min_max(pos2(after, ruler.bottom()), area.max);
            painter.rect_filled(rest, 0.0, p.window.gamma_multiply(0.7));
        }
        self.end(ui, shown, &segment, scale, end);
        self.markers(ui, shown, &segment, scale.within(ruler), end);
        if response.double_clicked_by(PointerButton::Primary)
            && let Some(at) = response.interact_pointer_pos()
        {
            add_marker(shown, &segment, snapped(ui, &segment, scale.time(at.x)));
        }
        if let Some((playing, passed)) = shown.trial.position()
            && playing == name
        {
            strip::upright(&painter, scale, passed, Stroke::new(1.5, p.success));
        }
    }

    fn toolbar(&self, ui: &mut Ui, shown: &mut Shown<'_>, segment: &MusicSegmentDef) {
        ui.add_space(theme::space::XS);
        ui.horizontal(|ui| {
            ui.add_space(theme::space::S);
            ui.label(RichText::new(&segment.id).font(theme::heading()));
            let marker = Button::new("Add Marker").icon(Icon::Flag);
            if ui.add(marker).clicked() {
                let at = shown.trial.position();
                let at = at.filter(|(name, _)| *name == segment.id);
                let at = at.map_or(0.0, |(_, passed)| passed);
                add_marker(shown, segment, snapped(ui, segment, at));
            }
            // From what plays to this, as the transitions say.
            let other = shown.trial.position().map(|(name, _)| name.to_owned());
            if let Some(other) = other.filter(|name| *name != segment.id) {
                let next = shown.trial.next();
                let next = next.filter(|(name, _)| *name == segment.id);
                match next {
                    Some((_, left)) => {
                        ui.label(format!("begins in {left:.1} s"));
                    }
                    None => {
                        let text = format!("Go Here From {other}");
                        if ui.add(Button::new(&text).icon(Icon::SkipForward)).clicked() {
                            shown.trial.play(Tune::Music(segment.id.clone()));
                        }
                    }
                }
            }
        });
        ui.add_space(theme::space::XS);
    }

    fn end(
        &self,
        ui: &Ui,
        shown: &mut Shown<'_>,
        segment: &MusicSegmentDef,
        scale: Scale,
        end: f64,
    ) {
        let p = Palette::of(ui);
        let id = ui.scope_id().with("end of music");
        let response = ui.interact(strip::grip(scale, end), id, Sense::drag());
        let label = "Begins again";
        response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Splitter, true, label));
        let on = response.hovered() || response.dragged();
        let line = Stroke::new(if on { 3.0 } else { 1.5 }, p.warning);
        strip::upright(&ui.painter().with_clip_rect(scale.area), scale, end, line);
        if on {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }
        let edit = strip::dragged(ui, &response);
        let at = response.interact_pointer_pos();
        let to = at.map_or(end, |at| snapped(ui, segment, scale.time(at.x)));
        let frames = ((to * rate()).round() as u64).max(1);
        shown.document.apply("Length", edit, |bank| {
            change(bank, &segment.id, |segment| {
                segment.length_frames = Some(frames);
            });
            Ok(())
        });
    }

    fn markers(
        &self,
        ui: &Ui,
        shown: &mut Shown<'_>,
        segment: &MusicSegmentDef,
        scale: Scale,
        end: f64,
    ) {
        let p = Palette::of(ui);
        let painter = ui.painter().with_clip_rect(scale.area);
        for (index, marker) in segment.markers.iter().enumerate() {
            let seconds = marker.frame as f64 / rate();
            let id = ui.scope_id().with(("marker", index));
            let x = scale.x(seconds);
            let flag = Rect::from_min_size(pos2(x, scale.area.top() + 1.0), vec2(26.0, 14.0));
            let response = ui.interact(flag, id, Sense::click_and_drag());
            let label = format!("Marker {}", marker.id);
            response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Button, true, &label));
            let on = response.hovered() || response.dragged();
            let ink = if on { p.accent } else { p.warning };
            painter.rect_filled(flag, 2.0, ink);
            let text = marker.id.to_string();
            let middle = Align2::CENTER_CENTER;
            painter.text(flag.center(), middle, text, theme::small(), p.window);
            strip::upright(&painter, scale, seconds, Stroke::new(1.0, ink));
            let edit = strip::dragged(ui, &response);
            let at = response.interact_pointer_pos();
            let to = at.map_or(seconds, |at| snapped(ui, segment, scale.time(at.x)));
            let frame = (to.clamp(0.0, end) * rate()).round() as u64;
            shown.document.apply("Move Marker", edit, |bank| {
                change(bank, &segment.id, |segment| {
                    if let Some(marker) = segment.markers.get_mut(index) {
                        marker.frame = frame;
                    }
                });
                Ok(())
            });
        }
    }
}

/// Changes a piece of music.
pub fn change(bank: &mut SoundBank, name: &str, change: impl FnOnce(&mut MusicSegmentDef)) {
    if let Some(segment) = bank.music.segments.get_mut(name) {
        change(segment);
    }
}

/// On a beat. With Alt it is exactly there.
fn snapped(ui: &Ui, segment: &MusicSegmentDef, seconds: f64) -> f64 {
    let seconds = seconds.max(0.0);
    if ui.input(|input| input.modifiers.alt) {
        return seconds;
    }
    let beat = beat(segment);
    (seconds / beat).round() * beat
}

pub fn add_marker(shown: &mut Shown<'_>, segment: &MusicSegmentDef, seconds: f64) {
    let last = segment.markers.iter().map(|marker| marker.id).max();
    let marker = MarkerPoint {
        id: last.map_or(1, |id| id.saturating_add(1)),
        frame: (seconds * rate()).round() as u64,
    };
    shown.document.edit("Add Marker", |bank| {
        change(bank, &segment.id, |segment| segment.markers.push(marker));
        Ok(())
    });
}

/// Lines at bars, and at beats if there is room, with the number of the bar.
fn grid(ui: &Ui, area: Rect, scale: Scale, segment: &MusicSegmentDef) {
    let p = Palette::of(ui);
    let painter = ui.painter().with_clip_rect(area);
    let (beat, bar) = (beat(segment), bar(segment));
    let [from, to] = scale.shows();
    // Far away only some of the bars show.
    let mut every = 1.0;
    while bar * every * scale.second < 38.0 {
        every *= 2.0;
    }
    if beat * scale.second > 9.0 {
        let mut index = (from / beat).floor().max(0.0);
        while index * beat <= to {
            let stroke = Stroke::new(1.0, p.border.gamma_multiply(0.6));
            strip::upright(&painter, scale, index * beat, stroke);
            index += 1.0;
        }
    }
    let mut index = (from / (bar * every)).floor().max(0.0) * every;
    while index * bar <= to {
        strip::upright(&painter, scale, index * bar, Stroke::new(1.0, p.border));
        let at = pos2(scale.x(index * bar) + 4.0, area.top() + RULER - 3.0);
        let text = format!("{}", index + 1.0);
        painter.text(at, Align2::LEFT_BOTTOM, text, theme::small(), p.text_weak);
        index += every;
    }
}
