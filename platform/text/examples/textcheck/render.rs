use text::draw::render_layout_to_rgba;
use text::font::FontFace;
use text::image::{RgbaImage, diff_images, read_ppm, write_ppm};
use text::layout::{LayoutOptions, StyleSpan, layout_text};
use text::shape::FeatureSetting;

use super::mixed::load_fonts_ordered;
use super::paths::{resolve_dump_dir, resolve_input_path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderCase {
    Ligature,
    Mixed,
    Rich,
}

impl RenderCase {
    fn from_str_arg(s: &str) -> Option<Self> {
        match s {
            "ligature" => Some(RenderCase::Ligature),
            "mixed" => Some(RenderCase::Mixed),
            "rich" => Some(RenderCase::Rich),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            RenderCase::Ligature => "ligature",
            RenderCase::Mixed => "mixed",
            RenderCase::Rich => "rich",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderFault {
    None,
    NoLiga,
    NoBidi,
}

pub fn run(args: &[String]) -> u8 {
    let mut case_arg: Option<String> = None;
    let mut golden_arg: Option<String> = None;
    let mut max_diff_arg: Option<String> = None;
    let mut max_bad_frac_arg: Option<String> = None;
    let mut dump_arg: Option<String> = None;
    let mut fault_arg: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--case" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --case");
                    return 2;
                };
                case_arg = Some(v.clone());
            }
            "--golden" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --golden");
                    return 2;
                };
                golden_arg = Some(v.clone());
            }
            "--max-diff" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --max-diff");
                    return 2;
                };
                max_diff_arg = Some(v.clone());
            }
            "--max-bad-frac" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --max-bad-frac");
                    return 2;
                };
                max_bad_frac_arg = Some(v.clone());
            }
            "--dump" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --dump");
                    return 2;
                };
                dump_arg = Some(v.clone());
            }
            "--inject-fault" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --inject-fault");
                    return 2;
                };
                fault_arg = Some(v.clone());
            }
            other => {
                eprintln!("unknown flag for render: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let (Some(case_s), Some(golden_s), Some(md_s), Some(mbf_s), Some(dump_s)) = (
        case_arg,
        golden_arg,
        max_diff_arg,
        max_bad_frac_arg,
        dump_arg,
    ) else {
        eprintln!(
            "usage: textcheck render --case <ligature|mixed|rich> --golden <file> --max-diff <0-255> --max-bad-frac <fraction> --dump <folder> [--inject-fault <no-liga|no-bidi>]"
        );
        return 2;
    };

    let Some(active_case) = RenderCase::from_str_arg(&case_s) else {
        eprintln!("unknown --case: {case_s}");
        return 2;
    };
    let Ok(max_diff_allowed) = md_s.parse::<u8>() else {
        eprintln!("invalid --max-diff: {md_s}");
        return 2;
    };
    let Ok(max_bad_frac) = mbf_s.parse::<f64>() else {
        eprintln!("invalid --max-bad-frac: {mbf_s}");
        return 2;
    };
    if !max_bad_frac.is_finite() || !(0.0..=1.0).contains(&max_bad_frac) {
        eprintln!("--max-bad-frac must be in [0, 1]");
        return 2;
    }

    let fault = match fault_arg.as_deref() {
        None => RenderFault::None,
        Some("no-liga") => RenderFault::NoLiga,
        Some("no-bidi") => RenderFault::NoBidi,
        Some(other) => {
            eprintln!("unknown --inject-fault: {other}");
            return 2;
        }
    };

    let golden_path = resolve_input_path(&golden_s);
    if !golden_path.is_file() {
        eprintln!("golden file not found: {}", golden_path.display());
        return 2;
    }
    let Ok(golden_img) = read_ppm(&golden_path) else {
        eprintln!("failed to parse golden PPM: {}", golden_path.display());
        return 2;
    };

    let fonts_dir = resolve_input_path("tests/fonts");
    let fonts = match load_fonts_ordered(&fonts_dir) {
        Ok(f) if !f.is_empty() => f,
        Ok(_) => {
            eprintln!("no fonts in {}", fonts_dir.display());
            return 2;
        }
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };

    let dump_dir = resolve_dump_dir(&dump_s);
    let mut active_img: Option<RgbaImage> = None;

    for case in [RenderCase::Ligature, RenderCase::Mixed, RenderCase::Rich] {
        let case_fault = if case == active_case {
            fault
        } else {
            RenderFault::None
        };
        let img = match render_case(case, &fonts, case_fault) {
            Ok(i) => i,
            Err(e) => {
                eprintln!("render error: {e}");
                return 1;
            }
        };
        if let Err(e) = write_ppm(&dump_dir.join(format!("{}.ppm", case.name())), &img) {
            eprintln!("failed to write dump PPM: {e}");
            return 2;
        }
        if case == active_case {
            active_img = Some(img);
        }
    }

    let actual = active_img.expect("active case rendered");
    let diff = diff_images(&actual, &golden_img, max_diff_allowed);
    let bad_frac = (diff.bad_pixels as f64) / (diff.total_pixels.max(1) as f64);
    let passed = diff.max_diff <= max_diff_allowed && bad_frac <= max_bad_frac;

    println!(
        "render case={} w={} h={} bad_pixels={} max_diff={} result={}",
        active_case.name(),
        actual.width,
        actual.height,
        diff.bad_pixels,
        diff.max_diff,
        if passed { "PASS" } else { "FAIL" }
    );

    if passed { 0 } else { 1 }
}

pub fn render_case(
    case: RenderCase,
    fonts: &[FontFace],
    fault: RenderFault,
) -> Result<RgbaImage, String> {
    let mut features = Vec::new();
    if fault == RenderFault::NoLiga {
        features.push(FeatureSetting::new(*b"liga", false));
    }
    let disable_bidi = fault == RenderFault::NoBidi;

    let bg = [250, 250, 248, 255];
    match case {
        RenderCase::Ligature => {
            let text = "fi ffi fl office waffle fish";
            let opts = LayoutOptions {
                max_width: 600.0,
                default_font_size_px: 36.0,
                default_color: [18, 22, 30, 255],
                features,
                disable_bidi,
                ..LayoutOptions::default()
            };
            let laid = layout_text(text, &[], fonts, &opts).map_err(|e| e.to_string())?;
            Ok(render_layout_to_rgba(&laid, fonts, 16, bg))
        }
        RenderCase::Mixed => {
            let mixed_path = resolve_input_path("tests/fixtures/mixed_paragraph.txt");
            let raw = std::fs::read_to_string(&mixed_path).map_err(|e| e.to_string())?;
            let text = raw.trim();
            let opts = LayoutOptions {
                max_width: 640.0,
                default_font_size_px: 28.0,
                default_color: [20, 20, 25, 255],
                features,
                disable_bidi,
                ..LayoutOptions::default()
            };
            let laid = layout_text(text, &[], fonts, &opts).map_err(|e| e.to_string())?;
            Ok(render_layout_to_rgba(&laid, fonts, 16, bg))
        }
        RenderCase::Rich => {
            let text = "Small Bold Large Accent";
            let spans = vec![
                StyleSpan {
                    byte_start: 0,
                    byte_end: 6, // "Small "
                    font_id: Some(0),
                    font_size_px: 20.0,
                    weight: 400,
                    italic: false,
                    color: [35, 35, 40, 255],
                },
                StyleSpan {
                    byte_start: 6,
                    byte_end: 11, // "Bold "
                    font_id: Some(1),
                    font_size_px: 30.0,
                    weight: 700,
                    italic: false,
                    color: [180, 30, 30, 255],
                },
                StyleSpan {
                    byte_start: 11,
                    byte_end: 17, // "Large "
                    font_id: Some(0),
                    font_size_px: 44.0,
                    weight: 400,
                    italic: false,
                    color: [20, 95, 175, 255],
                },
                StyleSpan {
                    byte_start: 17,
                    byte_end: text.len(), // "Accent"
                    font_id: Some(1),
                    font_size_px: 34.0,
                    weight: 700,
                    italic: false,
                    color: [25, 130, 65, 255],
                },
            ];
            let opts = LayoutOptions {
                max_width: 800.0,
                default_font_size_px: 28.0,
                default_color: [20, 20, 20, 255],
                features,
                disable_bidi,
                ..LayoutOptions::default()
            };
            let laid = layout_text(text, &spans, fonts, &opts).map_err(|e| e.to_string())?;
            Ok(render_layout_to_rgba(&laid, fonts, 16, bg))
        }
    }
}
