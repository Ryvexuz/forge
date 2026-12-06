use vector2d::render::render;
use vector2d::svg::{SvgError, parse_svg};

#[test]
fn svg_subset_parses_and_rejects_unsupported() {
    let svg = r##"
    <svg width="64" height="64" viewBox="0 0 64 64">
      <defs>
        <linearGradient id="lg" x1="0%" y1="0%" x2="100%" y2="0%">
          <stop offset="0" stop-color="#ff0000"/>
          <stop offset="1" stop-color="rgb(0,0,255)"/>
        </linearGradient>
        <clipPath id="cp">
          <rect x="4" y="4" width="56" height="56"/>
        </clipPath>
      </defs>
      <g transform="translate(2, 2)" opacity="0.9">
        <rect x="0" y="0" width="60" height="60" fill="url(#lg)" clip-path="url(#cp)"/>
        <circle cx="30" cy="30" r="12" fill="white" stroke="black" stroke-width="2"/>
        <ellipse cx="30" cy="30" rx="8" ry="4" fill="none" stroke="navy"/>
        <line x1="2" y1="2" x2="20" y2="20" stroke="green" stroke-linecap="round"/>
        <polyline points="5,50 25,40 45,50" fill="none" stroke="orange" stroke-linejoin="bevel"/>
        <polygon points="10,10 20,10 15,20" fill="purple" fill-rule="evenodd"/>
        <path d="M 4 4 L 20 4 Q 24 4 24 8 C 24 12 20 16 16 16 A 4 4 0 0 1 8 12 Z" fill="teal"/>
      </g>
    </svg>
    "##;

    let scene = parse_svg(svg).unwrap();
    assert_eq!(scene.width, 64);
    assert_eq!(scene.height, 64);
    let img = render(&scene, 64, 64).unwrap();
    assert_eq!(img.data.len(), 64 * 64 * 4);

    for (tag_svg, expected_name) in [
        (r#"<svg><text x="0" y="10">hi</text></svg>"#, "text"),
        (r#"<svg><filter id="f"/></svg>"#, "filter"),
        (r#"<svg><mask id="m"/></svg>"#, "mask"),
        (r#"<svg><pattern id="p"/></svg>"#, "pattern"),
        (r#"<svg><image href="a.png"/></svg>"#, "image"),
        (r##"<svg><use href="#x"/></svg>"##, "use"),
        (r#"<svg><style>rect{fill:red}</style></svg>"#, "style"),
        (
            r#"<svg><rect x="0" y="0" width="10" height="10" stroke-dasharray="2 2"/></svg>"#,
            "attribute:stroke-dasharray",
        ),
    ] {
        let err = parse_svg(tag_svg).unwrap_err();
        assert_eq!(err, SvgError::Unsupported(expected_name.to_owned()));
    }
}
