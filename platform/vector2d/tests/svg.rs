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
        (r#"<svg><style>rect{fill:red}</style></svg>"#, "style"),
    ] {
        let err = parse_svg(tag_svg).unwrap_err();
        assert_eq!(err, SvgError::Unsupported(expected_name.to_owned()));
    }
}

fn px_rgba(img: &vector2d::image::Rgba8Image, x: u32, y: u32) -> [u8; 4] {
    let off = ((y * img.width + x) * 4) as usize;
    [
        img.data[off],
        img.data[off + 1],
        img.data[off + 2],
        img.data[off + 3],
    ]
}

#[test]
fn svg_dashed_line_alternates_and_dashoffset_shifts() {
    let svg_base = r##"
    <svg width="80" height="20">
      <line x1="0" y1="10" x2="80" y2="10" stroke="#ff0000" stroke-width="6"
            stroke-dasharray="10 10"/>
    </svg>
    "##;
    let img = render(&parse_svg(svg_base).unwrap(), 80, 20).unwrap();
    // Dash at [0, 10), gap at [10, 20), dash at [20, 30), gap at [30, 40)...
    for x in [5, 25, 45, 65] {
        assert_eq!(px_rgba(&img, x, 10), [255, 0, 0, 255], "expected dash at x={x}");
    }
    for x in [15, 35, 55, 75] {
        assert_eq!(px_rgba(&img, x, 10), [0, 0, 0, 0], "expected gap at x={x}");
    }

    // Positive offset 10 shifts pattern left by 10 -> dashes and gaps swap.
    let svg_pos_off = r##"
    <svg width="80" height="20">
      <line x1="0" y1="10" x2="80" y2="10" stroke="#ff0000" stroke-width="6"
            stroke-dasharray="10 10" stroke-dashoffset="10"/>
    </svg>
    "##;
    let img_pos = render(&parse_svg(svg_pos_off).unwrap(), 80, 20).unwrap();
    for x in [5, 25, 45, 65] {
        assert_eq!(
            px_rgba(&img_pos, x, 10),
            [0, 0, 0, 0],
            "expected shifted gap at x={x}"
        );
    }
    for x in [15, 35, 55, 75] {
        assert_eq!(
            px_rgba(&img_pos, x, 10),
            [255, 0, 0, 255],
            "expected shifted dash at x={x}"
        );
    }

    // Negative offset -5 shifts pattern right by 5 -> [0,5) gap, [5,15) dash, [15,25) gap.
    let svg_neg_off = r##"
    <svg width="80" height="20">
      <line x1="0" y1="10" x2="80" y2="10" stroke="#ff0000" stroke-width="6"
            stroke-dasharray="10 10" stroke-dashoffset="-5"/>
    </svg>
    "##;
    let img_neg = render(&parse_svg(svg_neg_off).unwrap(), 80, 20).unwrap();
    assert_eq!(px_rgba(&img_neg, 2, 10), [0, 0, 0, 0]);
    assert_eq!(px_rgba(&img_neg, 10, 10), [255, 0, 0, 255]);
    assert_eq!(px_rgba(&img_neg, 20, 10), [0, 0, 0, 0]);
    assert_eq!(px_rgba(&img_neg, 30, 10), [255, 0, 0, 255]);

    // stroke-dasharray="none" on child overrides inherited dasharray from <g>.
    let svg_override = r##"
    <svg width="80" height="20">
      <g stroke="#ff0000" stroke-width="6" stroke-dasharray="10 10">
        <line x1="0" y1="10" x2="80" y2="10" stroke-dasharray="none"/>
      </g>
    </svg>
    "##;
    let img_solid = render(&parse_svg(svg_override).unwrap(), 80, 20).unwrap();
    for x in [5, 15, 25, 35, 45, 55, 65, 75] {
        assert_eq!(
            px_rgba(&img_solid, x, 10),
            [255, 0, 0, 255],
            "expected solid override at x={x}"
        );
    }

    // Inherited dasharray and dashoffset via <g>.
    let svg_inherit = r##"
    <svg width="80" height="20">
      <g stroke="#ff0000" stroke-width="6" stroke-dasharray="10 10" stroke-dashoffset="10">
        <line x1="0" y1="10" x2="80" y2="10"/>
      </g>
    </svg>
    "##;
    let img_inherit = render(&parse_svg(svg_inherit).unwrap(), 80, 20).unwrap();
    assert_eq!(img_inherit.data, img_pos.data);
}

#[test]
fn svg_odd_length_dasharray_matches_doubled() {
    let svg_odd = r##"
    <svg width="100" height="20">
      <line x1="0" y1="10" x2="100" y2="10" stroke="#00ff00" stroke-width="4"
            stroke-dasharray="12 6 4" stroke-dashoffset="3"/>
    </svg>
    "##;
    let svg_doubled = r##"
    <svg width="100" height="20">
      <line x1="0" y1="10" x2="100" y2="10" stroke="#00ff00" stroke-width="4"
            stroke-dasharray="12 6 4 12 6 4" stroke-dashoffset="3"/>
    </svg>
    "##;
    let img_odd = render(&parse_svg(svg_odd).unwrap(), 100, 20).unwrap();
    let img_doubled = render(&parse_svg(svg_doubled).unwrap(), 100, 20).unwrap();
    assert_eq!(img_odd.data, img_doubled.data);
    // Sanity check it actually painted dashes and left gaps.
    assert!(img_odd.data.as_chunks::<4>().0.contains(&[0, 255, 0, 255]));
    assert!(img_odd.data.as_chunks::<4>().0.contains(&[0, 0, 0, 0]));
}

#[test]
fn svg_gradient_href_and_xlink_href_inheritance_parity() {
    // Child inherits stops from parent via href and overrides x2/y2.
    let svg_href = r##"
    <svg width="64" height="64">
      <defs>
        <linearGradient id="base" x1="0%" y1="0%" x2="100%" y2="0%">
          <stop offset="0" stop-color="#ff0000"/>
          <stop offset="1" stop-color="#0000ff"/>
        </linearGradient>
        <linearGradient id="child_href" href="#base" x1="0%" y1="0%" x2="0%" y2="100%"/>
        <linearGradient id="child_xlink" xlink:href="#base" x1="0%" y1="0%" x2="0%" y2="100%"/>
      </defs>
      <rect x="0" y="0" width="32" height="64" fill="url(#child_href)"/>
      <rect x="32" y="0" width="32" height="64" fill="url(#child_xlink)"/>
    </svg>
    "##;
    let svg_explicit = r##"
    <svg width="64" height="64">
      <defs>
        <linearGradient id="e1" x1="0%" y1="0%" x2="0%" y2="100%">
          <stop offset="0" stop-color="#ff0000"/>
          <stop offset="1" stop-color="#0000ff"/>
        </linearGradient>
        <linearGradient id="e2" x1="0%" y1="0%" x2="0%" y2="100%">
          <stop offset="0" stop-color="#ff0000"/>
          <stop offset="1" stop-color="#0000ff"/>
        </linearGradient>
      </defs>
      <rect x="0" y="0" width="32" height="64" fill="url(#e1)"/>
      <rect x="32" y="0" width="32" height="64" fill="url(#e2)"/>
    </svg>
    "##;
    let img_inherited = render(&parse_svg(svg_href).unwrap(), 64, 64).unwrap();
    let img_explicit = render(&parse_svg(svg_explicit).unwrap(), 64, 64).unwrap();
    assert_eq!(img_inherited.data, img_explicit.data);
    // Verify top is red-dominant and bottom is blue-dominant (actually rendered).
    assert!(px_rgba(&img_inherited, 16, 4)[0] > 200);
    assert!(px_rgba(&img_inherited, 16, 60)[2] > 200);
    assert!(px_rgba(&img_inherited, 48, 4)[0] > 200);
    assert!(px_rgba(&img_inherited, 48, 60)[2] > 200);

    // Child stops override parent stops while inheriting geometry, units, and spreadMethod.
    let svg_override_stops = r##"
    <svg width="64" height="32">
      <defs>
        <linearGradient id="p" x1="0" y1="0" x2="32" y2="0" gradientUnits="userSpaceOnUse" spreadMethod="reflect">
          <stop offset="0" stop-color="#000000"/>
          <stop offset="1" stop-color="#ffffff"/>
        </linearGradient>
        <linearGradient id="c" href="#p">
          <stop offset="0" stop-color="#ff0000"/>
          <stop offset="1" stop-color="#00ff00"/>
        </linearGradient>
      </defs>
      <rect x="0" y="0" width="64" height="32" fill="url(#c)"/>
    </svg>
    "##;
    let svg_override_explicit = r##"
    <svg width="64" height="32">
      <defs>
        <linearGradient id="c" x1="0" y1="0" x2="32" y2="0" gradientUnits="userSpaceOnUse" spreadMethod="reflect">
          <stop offset="0" stop-color="#ff0000"/>
          <stop offset="1" stop-color="#00ff00"/>
        </linearGradient>
      </defs>
      <rect x="0" y="0" width="64" height="32" fill="url(#c)"/>
    </svg>
    "##;
    let img_ov = render(&parse_svg(svg_override_stops).unwrap(), 64, 32).unwrap();
    let img_ov_exp = render(&parse_svg(svg_override_explicit).unwrap(), 64, 32).unwrap();
    assert_eq!(img_ov.data, img_ov_exp.data);
    assert!(px_rgba(&img_ov, 2, 16)[0] > 200);
    assert!(px_rgba(&img_ov, 30, 16)[1] > 200);
}

#[test]
fn svg_radial_gradient_href_inheritance_parity() {
    let svg_href = r##"
    <svg width="64" height="64">
      <defs>
        <radialGradient id="rb" cx="0.5" cy="0.5" r="0.5">
          <stop offset="0" stop-color="#ffffff"/>
          <stop offset="1" stop-color="#0000ff"/>
        </radialGradient>
        <radialGradient id="rc" href="#rb" cx="0.25"/>
      </defs>
      <rect x="0" y="0" width="64" height="64" fill="url(#rc)"/>
    </svg>
    "##;
    let svg_exp = r##"
    <svg width="64" height="64">
      <defs>
        <radialGradient id="rc" cx="0.25" cy="0.5" r="0.5">
          <stop offset="0" stop-color="#ffffff"/>
          <stop offset="1" stop-color="#0000ff"/>
        </radialGradient>
      </defs>
      <rect x="0" y="0" width="64" height="64" fill="url(#rc)"/>
    </svg>
    "##;
    let a = render(&parse_svg(svg_href).unwrap(), 64, 64).unwrap();
    let b = render(&parse_svg(svg_exp).unwrap(), 64, 64).unwrap();
    assert_eq!(a.data, b.data);
    // Near inherited/overridden center (16, 32) is white-ish; far right (60, 32) is blue.
    let center = px_rgba(&a, 16, 32);
    assert!(center[0] > 240 && center[1] > 240 && center[2] == 255);
    assert_eq!(px_rgba(&a, 60, 32), [0, 0, 255, 255]);
}

#[test]
fn svg_clip_path_object_bounding_box_on_offset_shape() {
    let svg = r##"
    <svg width="200" height="120">
      <defs>
        <clipPath id="leftHalf" clipPathUnits="objectBoundingBox">
          <rect x="0" y="0" width="0.5" height="1"/>
        </clipPath>
      </defs>
      <rect x="100" y="50" width="80" height="40" fill="#ff0000" clip-path="url(#leftHalf)"/>
    </svg>
    "##;
    let img = render(&parse_svg(svg).unwrap(), 200, 120).unwrap();
    // Left half [100, 140) x [50, 90) is painted.
    assert_eq!(px_rgba(&img, 110, 70), [255, 0, 0, 255]);
    assert_eq!(px_rgba(&img, 138, 70), [255, 0, 0, 255]);
    // Right half [140, 180) x [50, 90) is masked out.
    assert_eq!(px_rgba(&img, 142, 70), [0, 0, 0, 0]);
    assert_eq!(px_rgba(&img, 170, 70), [0, 0, 0, 0]);
    // Outside shape is unpainted.
    assert_eq!(px_rgba(&img, 50, 70), [0, 0, 0, 0]);

    // Verify viewBox does not double-scale objectBoundingBox clip.
    let svg_vb = r##"
    <svg width="200" height="120" viewBox="0 0 100 60">
      <defs>
        <clipPath id="leftHalf" clipPathUnits="objectBoundingBox">
          <rect x="0" y="0" width="0.5" height="1"/>
        </clipPath>
      </defs>
      <rect x="50" y="25" width="40" height="20" fill="#ff0000" clip-path="url(#leftHalf)"/>
    </svg>
    "##;
    let img_vb = render(&parse_svg(svg_vb).unwrap(), 200, 120).unwrap();
    assert_eq!(img_vb.data, img.data);

    // Degenerate zero-height bbox with objectBoundingBox clip must not panic or NaN.
    let svg_degen = r##"
    <svg width="64" height="64">
      <defs>
        <clipPath id="c" clipPathUnits="objectBoundingBox">
          <rect x="0" y="0" width="0.5" height="1"/>
        </clipPath>
      </defs>
      <line x1="10" y1="20" x2="50" y2="20" stroke="#ff0000" stroke-width="4" clip-path="url(#c)"/>
    </svg>
    "##;
    let img_degen = render(&parse_svg(svg_degen).unwrap(), 64, 64).unwrap();
    assert!(img_degen.data.iter().all(|&b| b == 0));
}

#[test]
fn svg_clip_path_object_bounding_box_transform_order() {
    // clipPath transform="translate(10, 0)" is in the referencing element's user space
    // (outside bbox_matrix), while the child rect's transform="translate(0.25, 0)" is in
    // objectBoundingBox space (inside bbox_matrix).
    // Shape bbox: [40, 120] x [20, 60] (bw=80, bh=40).
    // Child rect [0, 0.5] x [0, 1] -> childT -> [0.25, 0.75] x [0, 1]
    //   -> bbox -> [60, 100] x [20, 60]
    //   -> clipT -> [70, 110] x [20, 60].
    let svg = r##"
    <svg width="160" height="80">
      <defs>
        <clipPath id="shifted" clipPathUnits="objectBoundingBox" transform="translate(10, 0)">
          <rect x="0" y="0" width="0.5" height="1" transform="translate(0.25, 0)"/>
        </clipPath>
      </defs>
      <rect x="40" y="20" width="80" height="40" fill="#ff0000" clip-path="url(#shifted)"/>
    </svg>
    "##;
    let img = render(&parse_svg(svg).unwrap(), 160, 80).unwrap();
    // Outside shifted clip [40, 70) and (110, 120] must be transparent.
    assert_eq!(px_rgba(&img, 55, 40), [0, 0, 0, 0]);
    assert_eq!(px_rgba(&img, 65, 40), [0, 0, 0, 0]);
    assert_eq!(px_rgba(&img, 115, 40), [0, 0, 0, 0]);
    // Inside shifted clip [70, 110) must be solid red.
    assert_eq!(px_rgba(&img, 75, 40), [255, 0, 0, 255]);
    assert_eq!(px_rgba(&img, 105, 40), [255, 0, 0, 255]);
}

#[test]
fn svg_use_href_xlink_transform_and_style_inheritance_parity() {
    let svg_use = r##"
    <svg width="100" height="60">
      <defs>
        <g id="glyph">
          <rect x="0" y="0" width="12" height="12"/>
          <circle cx="20" cy="6" r="5" fill="#0000ff"/>
        </g>
      </defs>
      <use href="#glyph" x="10" y="10" fill="#ff0000"/>
      <use xlink:href="#glyph" x="5" y="15" transform="scale(2)" fill="#00ff00"/>
    </svg>
    "##;
    let svg_explicit = r##"
    <svg width="100" height="60">
      <g transform="translate(10, 10)" fill="#ff0000">
        <rect x="0" y="0" width="12" height="12"/>
        <circle cx="20" cy="6" r="5" fill="#0000ff"/>
      </g>
      <g transform="scale(2) translate(5, 15)" fill="#00ff00">
        <rect x="0" y="0" width="12" height="12"/>
        <circle cx="20" cy="6" r="5" fill="#0000ff"/>
      </g>
    </svg>
    "##;
    let img_use = render(&parse_svg(svg_use).unwrap(), 100, 60).unwrap();
    let img_exp = render(&parse_svg(svg_explicit).unwrap(), 100, 60).unwrap();
    assert_eq!(img_use.data, img_exp.data);
    // Verify expected colors actually landed where transformed.
    assert_eq!(px_rgba(&img_use, 15, 15), [255, 0, 0, 255]);
    assert_eq!(px_rgba(&img_use, 30, 16), [0, 0, 255, 255]);
    assert_eq!(px_rgba(&img_use, 20, 40), [0, 255, 0, 255]);
}

#[test]
fn svg_rejects_cycles_depth_overflow_and_invalid_dasharrays() {
    // Gradient href self-cycle.
    let grad_self = r##"
    <svg width="16" height="16">
      <defs>
        <linearGradient id="a" href="#a"/>
      </defs>
      <rect x="0" y="0" width="16" height="16" fill="url(#a)"/>
    </svg>
    "##;
    assert!(matches!(parse_svg(grad_self), Err(SvgError::InvalidValue(_))));

    // Gradient href mutual cycle (even unreferenced).
    let grad_mutual = r##"
    <svg width="16" height="16">
      <defs>
        <linearGradient id="a" href="#b"/>
        <linearGradient id="b" xlink:href="#a"/>
      </defs>
    </svg>
    "##;
    assert!(matches!(parse_svg(grad_mutual), Err(SvgError::InvalidValue(_))));

    // <use> self-cycle.
    let use_self = r##"
    <svg width="16" height="16">
      <use id="u" href="#u"/>
    </svg>
    "##;
    assert!(matches!(parse_svg(use_self), Err(SvgError::InvalidValue(_))));

    // <use> mutual cycle via <g>.
    let use_mutual = r##"
    <svg width="16" height="16">
      <defs>
        <g id="a"><use href="#b"/></g>
        <g id="b"><use xlink:href="#a"/></g>
      </defs>
      <use href="#a"/>
    </svg>
    "##;
    assert!(matches!(parse_svg(use_mutual), Err(SvgError::InvalidValue(_))));

    // <use> depth limit exceeded (chain > 32).
    let mut deep_defs = String::new();
    for i in 0..40 {
        deep_defs.push_str(&format!(
            r##"<g id="d{i}"><use href="#d{}"/></g>"##,
            i + 1
        ));
    }
    deep_defs.push_str(r#"<rect id="d40" x="0" y="0" width="4" height="4"/>"#);
    let use_deep = format!(
        r##"<svg width="16" height="16"><defs>{deep_defs}</defs><use href="#d0"/></svg>"##
    );
    assert!(matches!(parse_svg(&use_deep), Err(SvgError::InvalidValue(_))));

    // <use> exponential fan-out ("billion laughs": 10^5) exceeds expansion budget.
    let mut fanout_defs = String::from(r#"<rect id="g0" x="0" y="0" width="4" height="4"/>"#);
    for level in 1..=5 {
        let uses = format!(r##"<use href="#g{}"/>"##, level - 1).repeat(10);
        fanout_defs.push_str(&format!(r#"<g id="g{level}">{uses}</g>"#));
    }
    let use_fanout = format!(
        r##"<svg width="16" height="16"><defs>{fanout_defs}</defs><use href="#g5"/></svg>"##
    );
    assert!(matches!(
        parse_svg(&use_fanout),
        Err(SvgError::InvalidValue(_))
    ));

    // Invalid stroke-dasharray values: zero-sum, negative, NaN, inf.
    for bad in ["0", "0 0", "0,0,0", "-5 5", "5 -2", "NaN 5", "inf 5", "NaN% 5"] {
        let svg = format!(
            r#"<svg width="32" height="32"><line x1="0" y1="10" x2="30" y2="10" stroke="red" stroke-dasharray="{bad}"/></svg>"#
        );
        assert!(
            matches!(parse_svg(&svg), Err(SvgError::InvalidValue(_))),
            "expected InvalidValue for stroke-dasharray=\"{bad}\""
        );
    }

    // Invalid non-finite stroke-dashoffset.
    for bad in ["NaN", "inf", "NaN%"] {
        let svg = format!(
            r#"<svg width="32" height="32"><line x1="0" y1="10" x2="30" y2="10" stroke="red" stroke-dasharray="4 4" stroke-dashoffset="{bad}"/></svg>"#
        );
        assert!(
            matches!(parse_svg(&svg), Err(SvgError::InvalidValue(_))),
            "expected InvalidValue for stroke-dashoffset=\"{bad}\""
        );
    }
}
