//! `layout_roundtrip` (`d4`, `d5`): seeded property test verifying exact layout save/load/rects.

use editor_shell::dock::{DockTree, DropPlacement, SplitDir, RATIO_SCALE};
use editor_shell::layout_file::{self, Layout};

fn lcg(s: u64) -> u64 {
    s.wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407)
}

fn build_random_tree(rng: &mut u64, mode: &str) -> DockTree {
    let kinds = ["viewport", "inspector", "outliner", "log", "timeline"];
    let mut tree = DockTree::new_single(format!("{mode}.viewport"), vec![0x11, 0x22])
        .expect("initial tree");

    *rng = lcg(*rng);
    let target_panels = 6 + ((*rng as usize) % 15); // 6..=20 panels
    for i in 1..target_panels {
        let ids = tree.panel_ids();
        *rng = lcg(*rng);
        let target = ids[(*rng as usize) % ids.len()];
        *rng = lcg(*rng);
        let op = *rng % 10;
        let kind = format!("{mode}.{}", kinds[i % kinds.len()]);
        let state = vec![(i & 0xff) as u8, ((*rng >> 8) & 0xff) as u8, 0xab];
        if op < 3 {
            let _ = tree.add_tab(target, kind, state);
        } else {
            let dir = if (*rng >> 4).is_multiple_of(2) {
                SplitDir::Horizontal
            } else {
                SplitDir::Vertical
            };
            // Keep ratio in balanced range (25%..75%) so depth-6 trees stay >= MIN_PANEL_SIZE at 1280x720.
            let ratio = 16384 + ((*rng >> 16) as u32 % 32768);
            let _ = tree.split(target, dir, ratio, kind, state);
        }
        // Check that rects at 1280x720 remain valid; if a branch got too deep, undo via not splitting deep.
        if tree.rects(1280, 720).is_err() {
            // Fall back to tab addition on root's first panel so panel count grows without shrinking rects.
            let root_id = tree.panel_ids()[0];
            let _ = tree.add_tab(root_id, format!("{mode}.log"), vec![0xcd]);
        }
    }

    // Apply random edits (resize / move / set_active_tab) that keep 1280x720 valid.
    for _ in 0..8 {
        let paths = tree.split_paths();
        if !paths.is_empty() {
            *rng = lcg(*rng);
            let path = &paths[(*rng as usize) % paths.len()];
            if let Ok(old) = tree.split_ratios(path) {
                if old.len() == 2 {
                    *rng = lcg(*rng);
                    let r0 = 20000 + ((*rng as u32) % 25536);
                    let _ = tree.resize(path, vec![r0, RATIO_SCALE - r0]);
                    if tree.rects(1280, 720).is_err() {
                        let _ = tree.resize(path, old);
                    }
                }
            }
        }
        let ids = tree.panel_ids();
        if ids.len() >= 3 {
            *rng = lcg(*rng);
            let a = ids[(*rng as usize) % ids.len()];
            *rng = lcg(*rng);
            let b = ids[(*rng as usize) % ids.len()];
            if a != b {
                let snapshot = tree.clone();
                if tree.move_panel(a, b, DropPlacement::Tab).is_ok()
                    && tree.rects(1280, 720).is_err()
                {
                    tree = snapshot;
                }
            }
        }
    }
    tree
}

fn corrupt_one_state_byte(saved: &str) -> String {
    let mut lines: Vec<String> = saved.lines().map(str::to_string).collect();
    for line in &mut lines {
        if let Some(prefix_idx) = line.find("panel ") {
            let parts: Vec<&str> = line[prefix_idx..].split(' ').collect();
            if parts.len() == 4 && parts[3] != "-" && parts[3].len() >= 2 {
                let indent = &line[..prefix_idx];
                let mut hex: Vec<u8> = parts[3].as_bytes().to_vec();
                hex[0] = if hex[0] == b'0' { b'1' } else { b'0' };
                let new_hex = String::from_utf8(hex).expect("valid ascii hex");
                *line = format!("{indent}panel {} {} {new_hex}", parts[1], parts[2]);
                break;
            }
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut trees: Option<usize> = None;
    let mut seed: Option<u64> = None;
    let mut corrupt = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--trees" => {
                i += 1;
                trees = args.get(i).and_then(|s| s.parse().ok());
            }
            "--seed" => {
                i += 1;
                seed = args.get(i).and_then(|s| s.parse().ok());
            }
            "--corrupt" => {
                corrupt = true;
            }
            other => {
                eprintln!("unknown flag: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let (Some(trees), Some(seed)) = (trees, seed) else {
        eprintln!("usage: layout_roundtrip --trees <N> --seed <S> [--corrupt]");
        std::process::exit(2);
    };
    if trees == 0 {
        eprintln!("--trees must be > 0");
        std::process::exit(2);
    }

    let mut rng = seed ^ 0x243f_6a88_85a3_08d3;
    let mut bytes_identical = 0usize;
    let mut trees_equal = 0usize;
    let mut rects_equal = 0usize;
    let sizes = [(1280, 720), (1920, 1080), (3840, 2160)];

    for _ in 0..trees {
        let layout = Layout {
            active_mode: "model".to_string(),
            perspectives: vec![
                ("model".to_string(), build_random_tree(&mut rng, "model")),
                ("render".to_string(), build_random_tree(&mut rng, "render")),
                ("engine".to_string(), build_random_tree(&mut rng, "engine")),
            ],
        };
        let saved1 = layout_file::save(&layout);
        let to_load = if corrupt {
            corrupt_one_state_byte(&saved1)
        } else {
            saved1.clone()
        };
        let Ok(reloaded) = layout_file::load(&to_load) else {
            continue;
        };
        let saved2 = layout_file::save(&reloaded);
        if saved1 == saved2 {
            bytes_identical += 1;
        }
        if layout == reloaded {
            trees_equal += 1;
        }
        let mut all_rects_ok = true;
        for (mode, orig_tree) in &layout.perspectives {
            let Some(new_tree) = reloaded.perspective(mode) else {
                all_rects_ok = false;
                break;
            };
            for &(w, h) in &sizes {
                if orig_tree.all_panel_rects(w, h, 1) != new_tree.all_panel_rects(w, h, 1) {
                    all_rects_ok = false;
                    break;
                }
            }
        }
        if all_rects_ok {
            rects_equal += 1;
        }
    }

    if bytes_identical == trees && trees_equal == trees && rects_equal == trees {
        println!(
            "layout_roundtrip: ok trees={trees} bytes_identical={bytes_identical} trees_equal={trees_equal} rects_equal={rects_equal}"
        );
    } else {
        println!(
            "layout_roundtrip: FAIL trees={trees} bytes_identical={bytes_identical} trees_equal={trees_equal} rects_equal={rects_equal}"
        );
        std::process::exit(1);
    }
}
