//! Orthographic rendering of the last successful base-grid solution.
use super::{ClipRect, StudioFramebuffer, Vec3, ViewportRenderState, rgb, rotate_x, rotate_y};

fn ramp(x: f32) -> [f32; 3] {
    let stops = [
        [39., 122., 231.],
        [51., 211., 200.],
        [249., 213., 73.],
        [247., 71., 55.],
    ];
    let t = x.clamp(0., 1.) * 3.;
    let i = (t as usize).min(2);
    std::array::from_fn(|k| (stops[i][k] + (stops[i + 1][k] - stops[i][k]) * (t - i as f32)) / 255.)
}

pub(crate) fn stress_color(x: f32) -> u32 {
    let [r, g, b] = ramp(x).map(|v| (v * 255.) as u8);
    rgb(r, g, b)
}

pub(super) fn render(fb: &mut StudioFramebuffer, state: &ViewportRenderState<'_>, clip: ClipRect) {
    let sim = &state.interactive.sim;
    let text = rgb(201, 216, 235);
    let x = clip.x0 + 24;
    let y = clip.y0 + 28;
    let Some(surface) = &sim.surface else {
        fb.draw_text(x, y, 1, "No solid result. Run the Tet10 preview.", text);
        return;
    };
    let span = surface.dims_m.into_iter().fold(0., f64::max);
    let max_component = surface
        .nodes
        .iter()
        .flat_map(|p| p.displacement_m)
        .map(f64::abs)
        .fold(0., f64::max);
    // Use the same scale for all components and loads until the view would overflow.
    let gain = if max_component == 0. {
        1.
    } else {
        (0.18 * span / max_component).min(40.)
    };
    let width = (clip.x1 - clip.x0) as f32;
    let height = (clip.y1 - clip.y0) as f32;
    let scale = 0.75 * width / state.camera_zoom;
    let project = |pos: [f64; 3]| {
        let [a, b, c] = std::array::from_fn(|i| ((pos[i] - 0.5 * surface.dims_m[i]) / span) as f32);
        let p = rotate_x(
            rotate_y(Vec3::new(a, b, c), state.orbit_yaw),
            state.orbit_pitch,
        );
        (
            clip.x0 as f32 + 0.5 * width + p.x * scale,
            clip.y0 as f32 + 0.5 * height - p.y * scale,
            2. + p.z,
        )
    };
    let model = ClipRect {
        y0: clip.y0 + 56,
        y1: clip.y1 - 58,
        ..clip
    };
    fb.clear_depth_rect(model);
    let [l, h, b] = surface.dims_m;
    // Ghost the undeformed edges behind the displaced surface.
    let corners: [_; 8] = std::array::from_fn(|i| {
        project([
            l * (i & 1) as f64,
            h * ((i >> 1) & 1) as f64,
            b * (i >> 2) as f64,
        ])
    });
    for (i, a) in corners.iter().enumerate() {
        for bit in [1, 2, 4] {
            if i & bit == 0 {
                let b = corners[i | bit];
                fb.draw_line_clipped(
                    a.0 as i32,
                    a.1 as i32,
                    b.0 as i32,
                    b.1 as i32,
                    rgb(77, 93, 117),
                    model,
                );
            }
        }
    }
    let vertices: Vec<_> = surface
        .nodes
        .iter()
        .map(|node| {
            let pos = std::array::from_fn(|j| node.position_m[j] + gain * node.displacement_m[j]);
            let ratio = if surface.peak_pa > 0. {
                node.stress_pa / surface.peak_pa
            } else {
                0.
            };
            (project(pos), ramp(ratio as f32))
        })
        .collect();
    for face in &surface.triangles {
        let [(a, ca), (b, cb), (c, cc)] = face.map(|i| vertices[i]);
        fb.fill_triangle_z_clipped(a, b, c, ca, cb, cc, model);
    }
    let label = format!(
        "{}    |    DEFORMATION {gain:.2}x    |    GRAY = UNDEFORMED",
        sim.preset_name()
    );
    fb.draw_text(x, y, 1, &label, text);
    let y = clip.y1 - 38;
    fb.draw_text(x, y, 1, "VON MISES   0", text);
    for i in 0..240 {
        let t = if surface.peak_pa > 0. {
            i as f32 / 239.
        } else {
            0.
        };
        fb.fill_rect(x + 100 + i, y - 2, 1, 12, stress_color(t));
    }
    fb.draw_text(
        x + 354,
        y,
        1,
        &format!(
            "{:.2} MPa    |    INTERPOLATED VERTEX PEAKS",
            surface.peak_pa / 1e6
        ),
        text,
    );
}

pub(super) fn inspector(
    fb: &mut StudioFramebuffer,
    state: &ViewportRenderState<'_>,
    x: i32,
    y: i32,
    w: i32,
    accent: u32,
) {
    fb.draw_text(x + 2, y, 1, "BASE MESH  /  CPU PREVIEW", accent);
    let Some(s) = &state.interactive.sim.surface else {
        return;
    };
    fb.fill_rounded_rect(x, y + 13, w, 192, 6, rgb(26, 32, 44));
    fb.stroke_rounded_rect(x, y + 13, w, 192, 6, rgb(45, 54, 72));
    let mut row = |n, label: &str, color| {
        fb.draw_text(x + 10, y + 24 + n * 16, 1, label, color);
    };
    let text = rgb(201, 216, 235);
    let blue = rgb(112, 212, 245);
    row(
        0,
        &format!("{} TET10   /   {} DOFs", s.tet_count, s.dof_count),
        text,
    );
    let support = match s.load_location {
        "top_midspan_line" => "Pin + roller   /   midspan line",
        "top_midspan_strip" => "Pin + roller   /   middle quarter",
        _ => "Clamped face   /   tip traction",
    };
    row(1, support, text);
    row(3, "VERTICAL REACTIONS", blue);
    let [left, right] = s.reaction_y_n;
    row(4, &format!("Left {left:.2} N    Right {right:.2} N"), text);
    row(6, "VON MISES", blue);
    row(
        7,
        &format!(
            "Peak {:.2} MPa    RMS {:.2} MPa",
            s.peak_pa / 1e6,
            s.rms_pa / 1e6
        ),
        text,
    );
    if let Some(pos) = s.peak_position_m {
        let [a, b, c] = pos.map(|v| v * 1000.);
        row(8, &format!("Peak XYZ ({a:.1}, {b:.1}, {c:.1}) mm"), text);
    }
    row(10, "Peak and safety factor depend on mesh.", accent);
}
