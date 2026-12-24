use super::{A, Editor, LINES, statements};
use crate::{
    modes_ui::{UiRect, draw_button},
    viewport::{StudioFramebuffer, rgb},
};
use matrix_lang::{Dialect, Figure, NotebookDocument, is_command};

pub(crate) const REOPEN: UiRect = UiRect::new(144, 196, 82, 20);
const BUTTONS: [(UiRect, &str, A); 7] = [
    (UiRect::new(496, 76, 72, 32), "PREV", A::Previous),
    (UiRect::new(576, 76, 72, 32), "NEXT", A::Next),
    (UiRect::new(678, 76, 90, 32), "UNDO", A::Undo),
    (UiRect::new(776, 76, 90, 32), "REDO", A::Redo),
    (UiRect::new(896, 76, 108, 32), "RUN ALL", A::Run),
    (UiRect::new(1012, 76, 130, 32), "SAVE COPY", A::SaveCopy),
    (UiRect::new(1150, 76, 98, 32), "FEM", A::Fem),
];
const CODE_X: i32 = 94;
const CODE_Y: i32 = 188;
const STEP: i32 = 236;
const INK: u32 = rgb(224, 235, 247);
const QUIET: u32 = rgb(154, 176, 202);
const AMBER: u32 = rgb(242, 184, 58);
const MINT: u32 = rgb(104, 222, 176);
const PANEL: u32 = rgb(24, 34, 49);

pub(crate) fn hit(x: i32, y: i32) -> Option<A> {
    for (rect, _, action) in BUTTONS {
        if rect.contains(x, y) {
            return Some(action);
        }
    }
    for slot in 0..2 {
        let top = CODE_Y + slot as i32 * STEP;
        // The Matrix Lang renderer insets its sample domain 10px at each side.
        if UiRect::new(834, top - 12, 381, 180).contains(x, y) {
            return Some(A::Inspect {
                slot,
                x: (x - 834) as usize,
            });
        }
        if UiRect::new(44, top, 748, LINES as i32 * 20).contains(x, y) {
            return Some(A::Focus {
                slot,
                row: ((y - top) / 20) as usize,
                col: ((x - CODE_X + 4).max(0) / 8) as usize,
            });
        }
    }
    None
}

fn present_figure(fb: &mut StudioFramebuffer, y: i32, figure: &Figure) {
    let short = |label: &str, axis: &str| {
        let text = if label.is_empty() { axis } else { label };
        text.chars().take(17).collect::<String>()
    };
    let peak = (0..figure.y.len())
        .max_by(|&a, &b| figure.y[a].total_cmp(&figure.y[b]))
        .expect("a figure has samples");
    let label = format!(
        "{} vs {}   {} samples   max {:.3e} at {}",
        short(&figure.y_label, "y"),
        short(&figure.x_label, "x"),
        figure.y.len(),
        figure.y[peak],
        figure.x[peak]
    );
    fb.draw_text(824, y - 29, 1, &label, MINT);
}

/// The label of a cell's value, and its first elements when nothing is plotted.
fn present_value(
    fb: &mut StudioFramebuffer,
    y: i32,
    doc: &NotebookDocument,
    name: Option<&str>,
    plotted: bool,
) {
    let Some(name) = name else {
        fb.draw_text(824, y - 29, 1, "No value assigned", QUIET);
        return;
    };
    let shown = name.chars().take(17).collect::<String>();
    let (label, rows) = if let Some(value) = doc.value(name) {
        let peak = value
            .data
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .expect("nonempty matrix");
        (
            format!(
                "{shown}   {} x {}    peak [{}]  {:.6e}",
                value.rows, value.cols, peak.0, peak.1
            ),
            value
                .data
                .iter()
                .take(7)
                .map(|x| format!("{x:.10e}"))
                .collect::<Vec<_>>(),
        )
    } else {
        let value = doc.complex_value(name).expect("evaluated binding");
        (
            format!("{shown}   {} x {}    complex", value.re.rows, value.re.cols),
            value
                .re
                .data
                .iter()
                .zip(&value.im.data)
                .take(7)
                .map(|(re, im)| format!("{re:.6e} {im:+.6e}i"))
                .collect(),
        )
    };
    fb.draw_text(824, y - 29, 1, &label, MINT);
    if plotted {
        return;
    }
    let order = if doc.value(name).is_some() {
        "ROW-MAJOR VALUES"
    } else {
        "ROW-MAJOR COMPLEX VALUES"
    };
    fb.draw_text(824, y + 4, 1, order, QUIET);
    for (j, x) in rows.iter().enumerate() {
        fb.draw_text(
            824,
            y + 29 + j as i32 * 19,
            1,
            &format!("[{j}]     {x}"),
            INK,
        );
    }
}

impl Editor {
    fn present_header(&self, fb: &mut StudioFramebuffer) {
        fb.fill_rect(0, 52, 1280, 668, rgb(14, 21, 32));
        fb.draw_text(32, 74, 2, "Matrix notebook", INK);
        let rev = self.current();
        let state = if self.output.is_none() {
            "RUN REQUIRED"
        } else if self.dirty() {
            "UNSAVED"
        } else {
            "SAVED"
        };
        fb.draw_text(
            250,
            81,
            1,
            &format!("CELL {} OF {}     {state}", rev.cell + 1, self.cells.len()),
            if self.dirty() { AMBER } else { MINT },
        );
        let file = self.path.file_name().expect("book path").to_string_lossy();
        fb.draw_text(
            32,
            108,
            1,
            &file.chars().take(50).collect::<String>(),
            QUIET,
        );
        for (rect, label, action) in BUTTONS {
            draw_button(fb, rect, label, AMBER, action == A::Run);
        }
    }

    pub(crate) fn present(&self, fb: &mut StudioFramebuffer, status: &str) {
        self.present_header(fb);
        let rev = self.current();
        let first = rev.cell / 2 * 2;
        for i in first..(first + 2).min(self.cells.len()) {
            let y = CODE_Y + (i - first) as i32 * STEP;
            let cell = &self.cells[i];
            let lines = &rev.lines[i];
            let active = i == rev.cell;
            let accent = if active { AMBER } else { QUIET };
            fb.fill_rounded_rect(32, y - 48, 1216, 224, 8, PANEL);
            if active {
                fb.fill_rect(32, y - 39, 3, 206, accent);
            }
            fb.draw_text(
                54,
                y - 29,
                1,
                &format!("{:02}    {}", i + 1, cell.name),
                accent,
            );
            for (r, line) in lines.iter().enumerate() {
                let top = y + r as i32 * 20;
                let selected = active && r == rev.row;
                if selected {
                    fb.fill_rect(48, top, 738, 19, rgb(41, 55, 74));
                }
                fb.draw_text(54, top + 6, 1, &format!("{:02}", r + 1), QUIET);
                // Fixed columns keep mouse hit-testing and caret positions in sync.
                for (col, ch) in line.char_indices() {
                    fb.draw_text(CODE_X + col as i32 * 8, top + 6, 1, &ch.to_string(), INK);
                }
                if selected {
                    fb.fill_rect(CODE_X + rev.col as i32 * 8 - 1, top + 2, 1, 15, AMBER);
                }
            }
            fb.fill_rect(799, y - 33, 1, 193, rgb(55, 72, 92));
            let Some(doc) = &self.output else {
                fb.draw_text(
                    840,
                    y + 49,
                    1,
                    "Outputs cleared. Run All to recompute.",
                    QUIET,
                );
                continue;
            };
            if let Some(figure) = doc.figure(&cell.name) {
                present_figure(fb, y, figure);
            } else {
                // Commands assign nothing, so take the last statement that does.
                let name = cell.plot.clone().or_else(|| {
                    statements(doc.dialect(), lines)
                        .ok()?
                        .iter()
                        .rev()
                        .filter(|s| !(doc.dialect() == Dialect::V2 && is_command(s)))
                        .find_map(|s| s.split_once('=').map(|v| v.0.trim().to_owned()))
                });
                let plotted = doc.plot(&cell.name).is_some();
                present_value(fb, y, doc, name.as_deref(), plotted);
            }
            if let Some(plot) = doc.plot(&cell.name) {
                let stride = fb.width();
                for (row, pixels) in plot.rgba.as_chunks::<{ 400 * 4 }>().0.iter().enumerate() {
                    let start = (y as usize - 12 + row) * stride + 824;
                    for (dst, pixel) in fb.pixels_mut()[start..start + 400]
                        .iter_mut()
                        .zip(pixels.as_chunks::<4>().0)
                    {
                        *dst = rgb(pixel[0], pixel[1], pixel[2]);
                    }
                }
            }
        }
        let message = if status.is_empty() && self.output.is_none() {
            "Run All to check the draft."
        } else {
            status
        };
        for (i, row) in message
            .chars()
            .take(270)
            .collect::<Vec<_>>()
            .chunks(135)
            .enumerate()
        {
            fb.draw_text(
                32,
                620 + i as i32 * 15,
                1,
                &row.iter().collect::<String>(),
                if status.starts_with("Notebook error") {
                    AMBER
                } else {
                    INK
                },
            );
        }
        fb.draw_text(32,666,1,"Click a line to type. Use arrows, Home, End, Enter and Backspace. Assign each variable once. Click a plot to inspect a sample. Plots scale independently.",QUIET);
        fb.draw_text(32,688,1,"Ctrl+Z / Ctrl+Y undo and redo. Ctrl+S saves a new file beside this notebook. Save before exiting Studio. Esc returns to FEM.",QUIET);
    }
}
