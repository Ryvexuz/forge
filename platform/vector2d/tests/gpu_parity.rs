use vector2d::gpu_render::GpuVectorRenderer;
use vector2d::image::diff;
use vector2d::render::render;
use vector2d::svg::parse_svg;

#[test]
fn gpu_renders_match_cpu_reference() {
    let gpu = GpuVectorRenderer::new().expect("hardware GPU adapter required for parity test");
    let svgs = [
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
            <rect x="6" y="8" width="44" height="36" fill="#2060c0" stroke="#f0a020" stroke-width="4"/>
            <circle cx="42" cy="42" r="16" fill="#e03040" opacity="0.7"/>
        </svg>"##,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
            <defs>
                <linearGradient id="g1" x1="0" y1="0" x2="64" y2="64" spreadMethod="reflect">
                    <stop offset="0" stop-color="#ff2020"/>
                    <stop offset="0.5" stop-color="#20ff40"/>
                    <stop offset="1" stop-color="#2040ff"/>
                </linearGradient>
                <radialGradient id="g2" cx="32" cy="32" r="24" fx="24" fy="24">
                    <stop offset="0" stop-color="#ffffff"/>
                    <stop offset="1" stop-color="#102030"/>
                </radialGradient>
                <clipPath id="c1"><circle cx="32" cy="32" r="24"/></clipPath>
            </defs>
            <rect x="0" y="0" width="64" height="64" fill="url(#g1)"/>
            <rect x="4" y="4" width="56" height="56" fill="url(#g2)" clip-path="url(#c1)"/>
        </svg>"##,
    ];

    for (idx, svg) in svgs.iter().enumerate() {
        let scene = parse_svg(svg).unwrap();
        let cpu_img = render(&scene, 64, 64).unwrap();
        let gpu_img = gpu.render(&scene, 64, 64).unwrap();
        let d = diff(&gpu_img, &cpu_img, 2).expect("same dimensions");
        assert!(
            d.bad_fraction() <= 0.001,
            "case {idx} bad_pixels={} max_diff={}",
            d.bad_pixels,
            d.max_diff
        );
    }
}
