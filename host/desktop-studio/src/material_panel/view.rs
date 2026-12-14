use super::*;
use crate::{
    modes_ui::draw_button,
    viewport::{StudioFramebuffer as Frame, rgb},
};

const PAPER: u32 = rgb(232, 239, 249);
const FAINT: u32 = rgb(166, 189, 212);
const MINT: u32 = rgb(100, 230, 197);
const GOLD: u32 = rgb(255, 198, 107);
const SKY: u32 = rgb(119, 190, 255);
const SURFACE: u32 = rgb(25, 35, 50);

type Control = (UiRect, &'static str, Action);
const fn button(x: i32, y: i32, width: i32, title: &'static str, a: Action) -> Control {
    (UiRect::new(x, y, width, 34), title, a)
}
const TOOLS: &[Control] = &[
    button(264, 72, 86, "NEW", A::New),
    button(360, 72, 86, "COPY LIVE", A::Copy),
    button(456, 72, 86, "UNDO", A::Undo),
    button(552, 72, 86, "REDO", A::Redo),
    button(648, 72, 148, "DISCARD DRAFT", A::Discard),
    button(1110, 72, 138, "BACK TO PAINT", A::Leave),
    button(38, 133, 104, "+ GRADIENT", A::Add("image.gradient")),
    button(152, 133, 104, "+ SOLID", A::Add("image.solid")),
    button(266, 133, 104, "+ BLEND", A::Add("image.blend")),
    button(380, 133, 104, "+ INVERT", A::Add("image.invert")),
    button(494, 133, 104, "+ BLUR", A::Add("image.blur")),
    button(608, 133, 76, "REMOVE", A::Remove),
    button(700, 133, 42, "PREV", A::Page(false)),
    button(817, 133, 42, "NEXT", A::Page(true)),
    button(930, 354, 64, "- 0.05", A::Adjust(-0.05)),
    button(1162, 354, 64, "+ 0.05", A::Adjust(0.05)),
    button(930, 404, 143, "USE AS SOLID", A::Solid),
    button(1083, 404, 143, "USE AS OUTPUT", A::Blend),
    button(930, 455, 296, "ASSIGN TO PAINT", A::Assign),
    button(930, 550, 56, "PREV", A::Slot(false)),
    button(1170, 550, 56, "NEXT", A::Slot(true)),
    button(930, 596, 143, "SAVE GROUP", A::Save),
    button(1083, 596, 143, "INSERT GROUP", A::Insert),
];

fn origin(i: usize) -> (i32, i32) {
    (50 + (i % 4) as i32 * 212, 208 + (i / 4) as i32 * 112)
}
fn mark(x: i32, y: i32) -> UiRect {
    UiRect::new(x + 136, y + 4, 28, 20)
}
fn input(x: i32, y: i32, i: usize) -> UiRect {
    UiRect::new(x + 6, y + 29 + i as i32 * 28, 72, 24)
}
fn output(x: i32, y: i32) -> UiRect {
    UiRect::new(x + 104, y + 42, 60, 24)
}
fn id_label(id: Option<NodeId>) -> String {
    id.map_or_else(|| "--".into(), |n| format!("#{}", n.0))
}

impl Panel {
    fn cards<'a>(
        &self,
        g: &'a Graph,
    ) -> impl Iterator<Item = (NodeId, &'a nodegraph::graph::Node, (i32, i32))> {
        g.nodes()
            .skip(self.page * PAGE)
            .take(PAGE)
            .enumerate()
            .map(|(i, (id, n))| (id, n, origin(i)))
    }
    pub(super) fn hit(&self, g: &Graph, x: i32, y: i32) -> Action {
        if let Some(&(_, _, action)) = TOOLS.iter().find(|(r, ..)| r.contains(x, y)) {
            return action;
        }
        for (id, node, (left, top)) in self.cards(g) {
            if mark(left, top).contains(x, y) {
                return A::Mark(id);
            }
            if output(left, top).contains(x, y) {
                return A::Output(id);
            }
            for i in 0..node.inputs.len() {
                if input(left, top, i).contains(x, y) {
                    return A::Input(id, i);
                }
            }
            if UiRect::new(left, top, 170, 86).contains(x, y) {
                return A::Select(id);
            }
        }
        A::Cancel
    }

    fn draw_nodes(&self, fb: &mut Frame, g: &Graph) {
        // Route around card bodies. Numbered inputs still identify off-page sources.
        for (id, node, (x, y)) in self.cards(g) {
            for (i, port) in node.inputs.iter().enumerate() {
                let Some(edge) = g.source_of(id, &port.name) else {
                    continue;
                };
                let Some((_, _, (sx, sy))) = self.cards(g).find(|(n, ..)| *n == edge.from) else {
                    continue;
                };
                let color = if self.selected == Some(edge.from) {
                    GOLD
                } else if i == 0 {
                    SKY
                } else {
                    MINT
                };
                let (a, b) = (sx + 181, x - 10 - i as i32 * 6);
                let row = sy + 90 + (sx - 50) / 212 * 5;
                let dest = input(x, y, i).y + 12;
                fb.fill_rect(sx + 168, sy + 53, 15, 2, color);
                if x == sx + 212 && y == sy {
                    fb.fill_rect(a, (sy + 53).min(dest), 2, (dest - sy - 53).abs() + 2, color);
                    fb.fill_rect(a, dest, x - a + 2, 2, color);
                    continue;
                }
                fb.fill_rect(a, sy + 53, 2, row - sy - 51, color);
                fb.fill_rect(a.min(b), row, (b - a).abs() + 2, 2, color);
                fb.fill_rect(b, row.min(dest), 2, (row - dest).abs() + 2, color);
                fb.fill_rect(b, dest, x - b + 2, 2, color);
            }
        }
        for (id, node, (x, y)) in self.cards(g) {
            let selected = self.selected == Some(id);
            let marked = self.marked.contains(&id);
            fb.fill_rounded_rect(x, y, 170, 86, 7, SURFACE);
            fb.stroke_rounded_rect(
                x,
                y,
                170,
                86,
                7,
                if selected {
                    GOLD
                } else if marked {
                    MINT
                } else {
                    rgb(61, 84, 109)
                },
            );
            let name = node
                .type_name
                .trim_start_matches("image.")
                .to_ascii_uppercase();
            fb.draw_text(
                x + 9,
                y + 10,
                1,
                &format!("#{}  {name}", id.0),
                if selected { GOLD } else { PAPER },
            );
            draw_button(
                fb,
                mark(x, y),
                if marked { "YES" } else { "+" },
                MINT,
                marked,
            );
            for (i, port) in node.inputs.iter().enumerate() {
                let source = g.source_of(id, &port.name).map(|e| e.from);
                let label = format!("{}  {}", port.name.to_ascii_uppercase(), id_label(source));
                draw_button(
                    fb,
                    input(x, y, i),
                    &label,
                    if i == 0 { SKY } else { MINT },
                    source.is_some() || self.wire.is_some(),
                );
            }
            draw_button(fb, output(x, y), "OUT", GOLD, self.wire == Some(id));
        }
    }
}

impl DesktopStudioApp {
    pub(crate) fn present_material(&mut self) {
        let p = &self.material_panel;
        // Draft evaluation must never change the live graph or paint.
        let preview = self.graph_draft.as_mut().and_then(|doc| {
            let id = p.selected?;
            let Value::Image(image) = doc.evaluate(id, "out").ok()? else {
                return None;
            };
            Some(
                image
                    .pixels
                    .into_iter()
                    .map(|luma| {
                        let v = (luma.clamp(0.0, 1.0) * 255.0).round() as u8;
                        [v, v, v, 255]
                    })
                    .collect::<Vec<_>>(),
            )
        });
        let doc = self
            .graph_draft
            .as_ref()
            .unwrap_or(&self.proc_graph.document);
        let g = doc.graph();
        let fb = &mut self.framebuffer;
        let draft = self.graph_draft.is_some();
        let stage = if draft {
            "DRAFT"
        } else if self.proc_graph.authored {
            "LIVE"
        } else {
            "PRESET"
        };
        fb.fill_rect(0, 52, 1280, 668, rgb(13, 20, 32));
        fb.fill_rounded_rect(18, 118, 864, 538, 10, rgb(17, 26, 40));
        fb.fill_rounded_rect(908, 118, 340, 538, 10, SURFACE);
        fb.draw_text(38, 78, 2, "MATERIAL GRAPH", PAPER);
        fb.draw_text(
            831,
            85,
            1,
            &format!("{stage}  /  {} NODES", g.node_count()),
            if draft { GOLD } else { MINT },
        );
        fb.draw_text(
            759,
            146,
            1,
            &format!("{} / {}", p.page + 1, g.node_count().div_ceil(PAGE).max(1)),
            FAINT,
        );
        for &(r, label, action) in TOOLS {
            let active = match action {
                A::New | A::Copy => !draft,
                A::Insert | A::Add(_) | A::Assign => draft,
                A::Remove => draft && p.selected.is_some(),
                A::Undo => doc.undo_len() > 0,
                A::Redo => doc.redo_len() > 0,
                A::Save => !p.marked.is_empty(),
                _ => false,
            };
            draw_button(
                fb,
                r,
                label,
                if matches!(action, A::Add(_)) {
                    SKY
                } else {
                    MINT
                },
                active,
            );
        }
        if g.node_count() == 0 {
            fb.draw_text(260, 356, 2, "BUILD YOUR FIRST BLEND", PAPER);
            fb.draw_text(
                264,
                397,
                1,
                "ADD A GRADIENT, A SOLID AND A BLEND ABOVE.",
                FAINT,
            );
            fb.draw_text(
                264,
                421,
                1,
                "CONNECT EACH OUT TO A DIFFERENT BLEND INPUT.",
                FAINT,
            );
            fb.draw_text(
                264,
                445,
                1,
                "ASSIGN TO PAINT WHEN BOTH WIRES ARE IN PLACE.",
                MINT,
            );
        }
        p.draw_nodes(fb, g);
        let (solid, blend) = if draft {
            (p.role(g, true), p.role(g, false))
        } else {
            (
                Some(self.proc_graph.solid_node),
                Some(self.proc_graph.blend_node),
            )
        };
        fb.draw_text(930, 138, 1, "PAINT   /   LAST APPLIED", MINT);
        fb.blit_rgba_2x(930, 165, 64, 64, &self.workspace.interactive.paint.pixels);
        if draft {
            fb.draw_text(1098, 138, 1, "DRAFT   /   LUMA", GOLD);
            if let Some(gray) = preview {
                fb.blit_rgba_2x(1098, 165, 64, 64, &gray);
            } else {
                fb.draw_text(
                    1103,
                    222,
                    1,
                    if p.selected.is_some() {
                        "MISSING INPUT"
                    } else {
                        "SELECT A NODE"
                    },
                    FAINT,
                );
            }
            fb.draw_text(
                1052,
                324,
                1,
                &format!("SOLID {}   OUTPUT {}", id_label(solid), id_label(blend)),
                PAPER,
            );
        } else {
            fb.draw_text(1084, 180, 1, "SOLID", FAINT);
            fb.draw_text(1084, 199, 2, &id_label(solid), PAPER);
            fb.draw_text(1084, 240, 1, "OUTPUT BLEND", FAINT);
            fb.draw_text(1084, 259, 2, &id_label(blend), PAPER);
        }
        fb.draw_text(
            930,
            324,
            1,
            &format!("SELECTION    {}", id_label(p.selected)),
            GOLD,
        );
        let param = p.parameter(g).map_or_else(
            || {
                if p.selected.is_none() {
                    "SELECT NODE".into()
                } else {
                    "NO SCALAR".into()
                }
            },
            |(_, k, v)| format!("{}  {v:.2}", k.to_ascii_uppercase()),
        );
        fb.draw_text(1020, 367, 1, &param, PAPER);
        fb.draw_text(
            930,
            518,
            1,
            &format!("GROUPS    /    {} MARKED WITH +", p.marked.len()),
            SKY,
        );
        fb.draw_text(1048, 563, 1, &format!("SLOT {:02}", p.slot + 1), PAPER);
        fb.draw_text(
            38,
            680,
            1,
            &self.mode_status.chars().take(140).collect::<String>(),
            if self.mode_status.starts_with("Cannot") {
                GOLD
            } else {
                MINT
            },
        );
    }
}
