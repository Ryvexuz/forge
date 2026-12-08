use std::fs;
use std::path::PathBuf;

use motion_graphics::{
    hash_frame_rgba8, CubicBezierEase, LayerContent, MoGraphConfig, MotionComp, MotionLayer,
    Transform2D,
};

fn main() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = MoGraphConfig::load_from_crate_dir(&crate_dir).expect("load config");
    let mut comp = MotionComp::new(192, 108, cfg.max_dim, cfg.max_layers, cfg.max_expr_ops, 1.0)
        .expect("comp");
    let ease = CubicBezierEase::EASE_IN_OUT;

    comp.add_layer(MotionLayer {
        id: 0,
        parent: None,
        transform: Transform2D { tx: 96.0, ty: 70.0, ..Transform2D::default() },
        tx_expr: None,
        ty_expr: None,
        content: LayerContent::RectShape {
            width: 120.0,
            height: 6.0,
            trim_start: 0.0,
            trim_end: 1.0,
            rgba: [64, 180, 255, 255],
        },
    })
    .unwrap();
    comp.add_layer(MotionLayer {
        id: 1,
        parent: Some(0),
        transform: Transform2D { tx: -50.0, ty: -22.0, ..Transform2D::default() },
        tx_expr: Some("sin(t * pi) * 6.0".into()),
        ty_expr: None,
        content: LayerContent::TextAnimator {
            text: "BROADSWORD".into(),
            glyph_advance: 11.0,
            glyph_size: 8.0,
            stagger_per_glyph: 0.05,
            anim_duration: 0.35,
            lift_y: -16.0,
            rgba: [255, 255, 255, 255],
        },
    })
    .unwrap();

    let mut seq_hash = 0xcbf2_9ce4_8422_2325_u64;
    for f in 0..30_usize {
        let u = f as f64 / 29.0;
        let eased_t = ease.eval(u).unwrap();
        if let LayerContent::RectShape { ref mut trim_end, .. } = comp.layers[0].content {
            *trim_end = eased_t;
        }
        let pixels = comp.render_frame(eased_t).expect("render frame");
        seq_hash ^= hash_frame_rgba8(&pixels);
        seq_hash = seq_hash.wrapping_mul(0x0100_0000_01b3);
    }

    let out_dir = crate_dir.join("..").join("..").join("..").join("..").join("scratch").join(&cfg.artifact_subdir);
    fs::create_dir_all(&out_dir).expect("mkdir scratch");
    fs::write(
        out_dir.join("sequence_manifest.txt"),
        format!("run_id={}\nframes=30\nseq_hash={seq_hash:016x}\n", cfg.run_id),
    )
    .expect("write manifest");

    println!("mograph_check: ok frames=30 seq_hash={seq_hash:016x}");
}
