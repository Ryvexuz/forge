//! The look: contrast, fonts and icons.

use std::path::Path;

use studio_ui::egui::Shape;
use studio_ui::egui::accesskit::Role;
use studio_ui::harness::Harness;
use studio_ui::stamps::Stamps;
use studio_ui::theme::{Theme, contrast};
use studio_ui::{Color32, Icon, Rect, Stroke, Ui, fonts, lines, pos2, vec2};

fn check(theme: Theme, what: &str, ink: Color32, on: Color32, at_least: f32) {
    let ratio = contrast(ink, on);
    assert!(
        ratio >= at_least,
        "{} {what}: {ratio:.2} is below {at_least}",
        theme.name()
    );
}

#[test]
fn the_formula_gives_the_known_ratios() {
    assert!((contrast(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 1e-3);
    assert!((contrast(Color32::WHITE, Color32::WHITE) - 1.0).abs() < 1e-6);
    // The textbook example of a grey that only just passes on white.
    let grey = Color32::from_rgb(0x76, 0x76, 0x76);
    assert!((contrast(grey, Color32::WHITE) - 4.54).abs() < 0.01);
}

#[test]
fn every_text_can_be_read_on_everything_it_appears_on() {
    for theme in Theme::ALL {
        let p = theme.palette();
        for (name, surface) in p.surfaces() {
            check(theme, &format!("text on {name}"), p.text, surface, 4.5);
            check(theme, &format!("weak on {name}"), p.text_weak, surface, 4.5);
        }
        // A button has to be seen as one on the bars and panels it stands on.
        for (name, surface) in [("panel", p.panel), ("bar", p.bar)] {
            check(theme, &format!("button on {name}"), p.button, surface, 1.2);
        }
        for (name, surface) in p.resting_surfaces() {
            for (ink_name, ink) in [
                ("disabled", p.text_disabled),
                ("accent", p.accent),
                ("error", p.error),
                ("warning", p.warning),
                ("success", p.success),
                ("x", p.axis[0]),
                ("y", p.axis[1]),
                ("z", p.axis[2]),
                ("w", p.axis[3]),
            ] {
                check(theme, &format!("{ink_name} on {name}"), ink, surface, 4.5);
            }
        }
        for (name, surface) in [
            ("selection", p.selection),
            ("idle selection", p.selection_idle),
        ] {
            check(theme, name, p.on_selection, surface, 4.5);
            check(theme, name, p.text, surface, 4.5);
        }
        for (name, surface) in [
            ("primary", p.primary),
            ("primary hovered", p.primary_hover),
            ("primary pressed", p.primary_pressed),
        ] {
            check(theme, name, p.on_primary, surface, 4.5);
        }
    }
}

#[test]
fn outlines_that_carry_meaning_stand_out() {
    for theme in Theme::ALL {
        let p = theme.palette();
        for (name, surface) in p.resting_surfaces() {
            check(theme, &format!("focus on {name}"), p.focus, surface, 3.0);
            let outline = p.control_border;
            check(theme, &format!("outline on {name}"), outline, surface, 3.0);
        }
        check(theme, "focus on a button", p.focus, p.button, 3.0);
    }
}

/// egui fades its own disabled widgets instead of using a colour for them.
#[test]
fn faded_text_of_eguis_own_widgets_can_be_read() {
    for theme in Theme::ALL {
        let p = theme.palette();
        let alpha = studio_ui::theme::style(theme).visuals.disabled_alpha;
        let mix = |ink: u8, below: u8| {
            (f32::from(ink) * alpha + f32::from(below) * (1.0 - alpha)).round() as u8
        };
        let faded = Color32::from_rgb(
            mix(p.text.r(), p.panel.r()),
            mix(p.text.g(), p.panel.g()),
            mix(p.text.b(), p.panel.b()),
        );
        check(theme, "faded text", faded, p.panel, 4.5);
    }
}

/// Every character in the string literals of this crate, so a new symbol in a
/// control cannot turn into an empty box unnoticed.
fn characters_in_use() -> Vec<char> {
    // egui itself draws the ellipsis when it shortens a text.
    let mut characters: Vec<char> = (' '..='~').chain(['…']).collect();
    let mut folders = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    let mut files = 0;
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).expect("the source is here") {
            let path = entry.expect("readable").path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            files += 1;
            let source = std::fs::read_to_string(&path).expect("readable");
            for line in source.lines() {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                characters.extend(line.chars().filter(|c| !c.is_ascii()));
            }
        }
    }
    assert!(files > 20, "the source was not found");
    characters.sort_unstable();
    characters.dedup();
    characters
}

#[test]
fn the_bundled_fonts_have_every_character_the_controls_use() {
    let ctx = studio_ui::Context::default();
    ctx.set_fonts(fonts::definitions());
    ctx.run_ui(Default::default(), |_| {})
        .drop_without_applying_deltas();
    let used = characters_in_use();
    assert!(used.contains(&'°') && used.contains(&'…'));
    // Languages the bundled fonts are meant to cover without help.
    let languages = "äöüßéèêçñåøœšžřłğıİțđ ΑΒΓαβγάώ АБВабвщюяёїў €£¥ „“”‚‘’«»–—•×÷±≤≥≠∞µπΩ→←↑↓";
    for family in fonts::families() {
        let font = studio_ui::FontId::new(13.0, family.clone());
        ctx.fonts_mut(|view| {
            for &character in used.iter().chain(&languages.chars().collect::<Vec<_>>()) {
                assert!(
                    view.has_glyph(&font, character),
                    "{family:?} has no {character:?} (U+{:04X})",
                    character as u32
                );
            }
        });
    }
}

#[test]
fn code_shows_the_characters_that_were_typed() {
    let ctx = studio_ui::Context::default();
    studio_ui::install(&ctx, Theme::Dark);
    ctx.run_ui(Default::default(), |_| {})
        .drop_without_applying_deltas();
    // Twelve whole pixels a character, so each one is drawn at the same place
    // within a pixel.
    let font = studio_ui::FontId::monospace(20.0);
    let glyphs = |text: &str| {
        let galley =
            ctx.fonts_mut(|view| view.layout_no_wrap(text.into(), font.clone(), Color32::WHITE));
        let row = galley.rows[0].glyphs.iter();
        row.map(|glyph| glyph.uv_rect).collect::<Vec<_>>()
    };
    for text in ["!=", "####", "=>", "->", "==", "<=", "&&", "//", "www"] {
        let one_by_one: Vec<_> = text
            .chars()
            .flat_map(|character| glyphs(&character.to_string()))
            .collect();
        assert_eq!(glyphs(text), one_by_one, "{text} changes its shape");
    }
}

/// Needs a font with Chinese, Japanese and Korean, which Linux desktops and
/// Windows have. Without one the test says so and checks nothing.
#[test]
fn a_system_font_steps_in_for_other_scripts() {
    let ctx = studio_ui::Context::default();
    studio_ui::install(&ctx, Theme::Dark);
    ctx.run_ui(Default::default(), |_| {})
        .drop_without_applying_deltas();
    let found: Vec<bool> = ["日", "本", "か", "한", "语"]
        .iter()
        .map(|text| {
            let character = text.chars().next().unwrap_or(' ');
            ctx.fonts_mut(|view| view.has_glyph(&studio_ui::theme::body(), character))
        })
        .collect();
    if found.iter().all(|found| !found) {
        eprintln!("NOT CHECKED: this machine has no font for Chinese, Japanese and Korean");
        return;
    }
    assert!(found.iter().all(|&found| found), "{found:?}");
}

#[test]
fn every_icon_draws_something_and_stays_in_its_square() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        for &icon in Icon::ALL {
            let harness = Harness::with([40.0, 40.0], scale, Theme::Dark, (), move |ui, ()| {
                ui.painter()
                    .rect_filled(ui.ctx().content_rect(), 0.0, Color32::BLACK);
                let square = Rect::from_min_size(pos2(12.0, 12.0), vec2(16.0, 16.0));
                icon.paint(ui.painter(), square, Color32::WHITE);
            });
            let image = harness.image();
            let mut lit = 0;
            for y in 0..image.height {
                for x in 0..image.width {
                    if image.pixel(x, y).r() < 40 {
                        continue;
                    }
                    lit += 1;
                    // Half a point of soft edge is fine.
                    let inside = |v: usize| {
                        let v = (v as f32 + 0.5) / scale;
                        (11.5..=28.5).contains(&v)
                    };
                    assert!(
                        inside(x) && inside(y),
                        "{} at {scale} reaches {x},{y}",
                        icon.name()
                    );
                }
            }
            assert!(lit >= 8, "{} at {scale} draws {lit} pixels", icon.name());
        }
    }
}

#[test]
fn straight_icon_lines_are_sharp() {
    // A plus is two bars. On whole pixels there is no grey edge along them.
    for scale in [1.0, 1.5, 2.0] {
        let harness = Harness::with([40.0, 40.0], scale, Theme::Dark, (), |ui, ()| {
            ui.painter()
                .rect_filled(ui.ctx().content_rect(), 0.0, Color32::BLACK);
            let square = Rect::from_min_size(pos2(12.3, 12.4), vec2(16.0, 16.0));
            Icon::Plus.paint(ui.painter(), square, Color32::WHITE);
        });
        let image = harness.image();
        // A column that crosses only the level bar, a quarter of the way in.
        let x = (16.0 * scale) as usize;
        let column: Vec<u8> = (0..image.height).map(|y| image.pixel(x, y).r()).collect();
        let grey = column.iter().filter(|&&v| v > 8 && v < 247).count();
        assert_eq!(grey, 0, "at {scale}: {column:?}");
        assert!(column.contains(&255));
    }
}

#[test]
fn the_harness_sees_names_and_roles() {
    let harness = Harness::new([200.0, 100.0], (), |ui, ()| {
        ui.add(studio_ui::controls::button::Button::new("Save"));
    });
    let button = harness.find(Role::Button, "Save");
    assert!(button.enabled);
    assert!(button.rect.width() > 20.0);
}

#[test]
fn many_lines_at_once_look_like_each_by_itself() {
    // Level and upright ones, thin and thick ones, and some that leave the picture.
    let line_of = |i: u16| {
        let at = |n: u16| f32::from(i * n % 331) / 2.0 - 20.0;
        let from = pos2(at(7), at(13));
        let to = match i % 4 {
            0 => pos2(from.x, at(29)),
            1 => pos2(at(31), from.y),
            _ => pos2(at(17), at(23)),
        };
        let color = Color32::from_rgb((i % 256) as u8, 90, 200);
        ([from, to], Stroke::new(0.5 + f32::from(i % 3), color))
    };
    let items: Vec<u16> = (0..700).collect();
    for scale in [1.0, 1.5, 2.0] {
        let draw = |at_once: bool| {
            let items = items.clone();
            Harness::with([120.0, 120.0], scale, Theme::Dark, (), move |ui, ()| {
                let inside = Rect::from_min_size(pos2(5.0, 5.0), vec2(100.0, 110.0));
                let painter = ui.painter().with_clip_rect(inside);
                if at_once {
                    lines::paint(&painter, &items, |&i, line| {
                        let (ends, stroke) = line_of(i);
                        line(ends, stroke);
                    });
                } else {
                    for &i in &items {
                        let (ends, stroke) = line_of(i);
                        painter.line_segment(ends, stroke);
                    }
                }
            })
        };
        let (each, all) = (draw(false), draw(true));
        assert!(each.image().pixels == all.image().pixels, "at {scale}");
    }
}

#[test]
fn stamps_look_like_what_they_were_drawn_from() {
    type Sign = (Icon, Color32);
    fn shapes((icon, ink): Sign, scale: f32, place: Rect, add: &mut dyn FnMut(Shape)) {
        let back = Color32::from_rgb(20, 30, 40).gamma_multiply(0.75);
        add(Shape::rect_filled(place, 4.0, back));
        icon.shapes(scale, place.shrink(4.0), ink, add);
    }
    const SIDE: f32 = 24.0;
    // They lie over each other and between the pixels, and the second half comes later.
    let signs = |count: u16| -> Vec<(Sign, _)> {
        let sign = |i: u16| {
            let icon = Icon::ALL[usize::from(i) % Icon::ALL.len()];
            let ink = Color32::from_rgb(250, (i % 200) as u8 / 100 * 90, 200);
            let at = |n: u16| f32::from(i * n % 997) / 7.0;
            ((icon, ink), pos2(at(37), at(101)))
        };
        (0..count).map(sign).collect()
    };
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let draw = |stamped: bool| {
            let mut stamps = Stamps::new(SIDE);
            let app = move |ui: &mut Ui, count: &mut u16| {
                let painter = ui.painter();
                if stamped {
                    stamps.paint(painter, &signs(*count), shapes);
                    return;
                }
                for (sign, at) in signs(*count) {
                    let place = Rect::from_center_size(at, vec2(SIDE, SIDE));
                    shapes(sign, scale, place, &mut |shape| {
                        painter.add(shape);
                    });
                }
            };
            let mut h = Harness::with([140.0, 140.0], scale, Theme::Dark, 30, app);
            h.state = 300;
            h.settle();
            h
        };
        let (each, all) = (draw(false), draw(true));
        let pixels = each.image().pixels.iter().zip(&all.image().pixels);
        // Colors in the picture of the stamps are rounded once more.
        let differs = |(a, b): &(&Color32, &Color32)| {
            let (a, b) = (a.to_array(), b.to_array());
            a.iter().zip(b).any(|(a, b)| a.abs_diff(b) > 3)
        };
        let different = pixels.filter(differs).count();
        // Between whole scales some slanting lines go right through the middle of pixels. Whether
        // they are in depends on where an icon is, and a stamp is the same everywhere.
        let most = if scale.fract() == 0.0 {
            0
        } else {
            all.image().pixels.len() / 200
        };
        assert!(different <= most, "at {scale}: {different} pixels");
    }
}

#[test]
fn icons_look_like_the_shapes_they_are_made_of() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let draw = |kept: bool| {
            let app = move |ui: &mut Ui, moved: &mut f32| {
                let painter = ui.painter();
                for (i, icon) in Icon::ALL.iter().enumerate() {
                    let at = pos2((i % 8) as f32 * 20.3 + 12.0, (i / 8) as f32 * 20.7 + 12.0);
                    let place = Rect::from_center_size(at + vec2(*moved, 0.0), vec2(16.0, 16.0));
                    let ink = Color32::from_rgb(250, 90 + i as u8, 200);
                    if kept {
                        icon.paint(painter, place, ink);
                        continue;
                    }
                    icon.shapes(scale, place, ink, &mut |shape| {
                        painter.add(shape);
                    });
                }
            };
            let mut h = Harness::with([180.0, 180.0], scale, Theme::Dark, 0.0, app);
            let mut images = vec![h.image().pixels.clone()];
            // Elsewhere, and back where they were.
            for moved in [0.4, 0.4, 3.0, 3.0, 3.0, 0.0, 0.0] {
                h.state = moved;
                h.frame();
                images.push(h.image().pixels.clone());
            }
            images
        };
        assert!(draw(true) == draw(false), "at {scale}");
    }
}
