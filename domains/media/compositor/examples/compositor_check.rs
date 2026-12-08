use std::fs;
use std::path::PathBuf;

use compositor::{
    decode_png, encode_png, fnv1a64, track_patch_ncc, ChromaKeyParams, ColorWheelsGrade, CompGraph,
    CompOp, CompositorConfig, ImageRgba, TrackBox,
};

fn main() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = CompositorConfig::load_from_crate_dir(&crate_dir).expect("load config");
    let (w, h) = (64, 64);

    let mut plate_px = Vec::with_capacity(w * h);
    let mut ref_bg_px = Vec::with_capacity(w * h);
    let mut moved_bg_px = Vec::with_capacity(w * h);
    let pat = |x: f64, y: f64| -> f32 {
        let dx = x - 24.0;
        let dy = y - 24.0;
        ((-((dx * dx + dy * dy) / 20.0)).exp() * (0.6 + 0.4 * (0.8 * dx).cos() * (0.8 * dy).sin()) + 0.15) as f32
    };
    for y in 0..h {
        for x in 0..w {
            let fg_box = (24..40).contains(&x) && (20..44).contains(&y);
            plate_px.push(if fg_box { [0.75, 0.25, 0.2, 1.0] } else { [0.05, 0.85, 0.12, 1.0] });
            let l0 = pat(x as f64, y as f64).clamp(0.0, 1.0);
            let l1 = pat(x as f64 - 4.0, y as f64 - 3.0).clamp(0.0, 1.0);
            ref_bg_px.push([l0 * 0.4, l0 * 0.5, l0 * 0.9, 1.0]);
            moved_bg_px.push([l1 * 0.4, l1 * 0.5, l1 * 0.9, 1.0]);
        }
    }

    let bg0 = ImageRgba::from_pixels(w, h, cfg.max_dim, ref_bg_px).unwrap();
    let bg1 = ImageRgba::from_pixels(w, h, cfg.max_dim, moved_bg_px).unwrap();
    let plate = ImageRgba::from_pixels(w, h, cfg.max_dim, plate_px).unwrap();
    let track = track_patch_ncc(&bg0, &bg1, TrackBox { x0: 16, y0: 16, width: 17, height: 17 }, 8)
        .expect("track target");

    let mut graph = CompGraph::new(cfg.max_nodes);
    let n_bg = graph.add_node(CompOp::Source(bg1)).unwrap();
    let n_fg = graph.add_node(CompOp::Source(plate)).unwrap();
    let n_key = graph.add_node(CompOp::ChromaKey { input: n_fg, params: ChromaKeyParams::default() }).unwrap();
    let n_grade = graph.add_node(CompOp::ColorGrade {
        input: n_key,
        grade: ColorWheelsGrade { saturation: 1.08, ..ColorWheelsGrade::default() },
    }).unwrap();
    let n_comp = graph.add_node(CompOp::TransformOver {
        bg: n_bg,
        fg: n_grade,
        dx: track.dx,
        dy: track.dy,
    }).unwrap();

    let out = graph.eval(n_comp).expect("eval comp");
    let png = encode_png(&out);
    let (pw, ph, _) = decode_png(&png).expect("decode png");
    let out_dir = crate_dir.join("..").join("..").join("..").join("..").join("scratch").join(&cfg.artifact_subdir);
    fs::create_dir_all(&out_dir).expect("mkdir scratch");
    fs::write(out_dir.join("comp_out.png"), &png).expect("write png");

    println!(
        "compositor_check: ok dim={}x{} track=({:.3},{:.3}) png_hash={:016x}",
        pw, ph, track.dx, track.dy, fnv1a64(&png)
    );
}
