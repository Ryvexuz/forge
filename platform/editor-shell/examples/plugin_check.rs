//! `plugin_check` (`d24`, `d26`): runs 7 misbehaving plugins + `good` out of process against one core.

#[path = "common/demo_panels.rs"]
mod demo_panels;

use demo_panels::DemoCore;
use editor_shell::dock::{PanelId, Rect};
use editor_shell::mode::{ModeDescriptor, ModeRegistry};
use editor_shell::plugin::{resolve_plugin_dll, PluginHost, PluginOutcome};
use editor_shell::protocol::{HostCallKind, PanelInputMsg, ProtocolMsg};
use editor_shell::services::CoreAccess;
use std::path::{Path, PathBuf};

fn find_plugin_host_exe() -> Result<PathBuf, String> {
    let exe_name = if cfg!(windows) {
        "plugin_host.exe"
    } else {
        "plugin_host"
    };
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let mut candidates = Vec::new();
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            candidates.push(dir.join(exe_name));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join(exe_name));
            }
        }
    }
    if let Ok(target_dir) = std::env::var("CARGO_TARGET_DIR") {
        candidates.push(PathBuf::from(&target_dir).join(profile).join(exe_name));
        candidates.push(PathBuf::from(&target_dir).join("debug").join(exe_name));
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for anc in manifest_dir.ancestors() {
        candidates.push(anc.join("build").join(profile).join(exe_name));
        candidates.push(anc.join("build").join("debug").join(exe_name));
    }
    for c in &candidates {
        if c.exists() {
            return Ok(c.clone());
        }
    }
    Err(format!(
        "missing '{exe_name}' (searched: {})",
        candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

fn run_single_plugin(
    name: &str,
    host_exe: &Path,
    deadline_ms: u64,
    registry: &mut ModeRegistry,
    core: &mut DemoCore,
) -> Result<(PluginOutcome, usize, usize), String> {
    let dll = resolve_plugin_dll(name, Some(host_exe))?;
    let mut host = PluginHost::spawn(name, host_exe, &dll, deadline_ms)?;
    if !host.is_healthy() {
        return Ok((host.outcome.clone(), 0, 0));
    }
    if host.register_into(registry).is_err() {
        return Ok((host.outcome.clone(), 0, 0));
    }
    let rect = Rect {
        x: 0,
        y: 0,
        w: 320,
        h: 240,
    };
    let _ = host.draw_panel(PanelId(100), rect, core);
    if host.is_healthy() && name == "good" {
        let payload = editor_shell::protocol::encode(&ProtocolMsg::Input(
            PanelInputMsg::MouseButton {
                button: 0,
                down: true,
                x: 10,
                y: 10,
            },
        ))
        .map_err(|e| e.to_string())?;
        let _ = host.call_with_core(
            &ProtocolMsg::HostCall {
                kind: HostCallKind::Input,
                panel_id: 100,
                x: 0,
                y: 0,
                w: 320,
                h: 240,
                payload,
            },
            core,
        );
    }
    Ok((host.outcome.clone(), host.applied_edits, host.rejected_edits.len()))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut deadline_ms: Option<u64> = None;
    let mut expect_refused: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--deadline-ms" => {
                i += 1;
                deadline_ms = args.get(i).and_then(|s| s.parse().ok());
            }
            "--expect-refused" => {
                i += 1;
                expect_refused = args.get(i).cloned();
            }
            other => {
                eprintln!("unknown flag: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let Some(deadline_ms) = deadline_ms else {
        eprintln!("usage: plugin_check --deadline-ms <MS> [--expect-refused <NAME>]");
        std::process::exit(2);
    };
    if deadline_ms == 0 {
        eprintln!("--deadline-ms must be > 0");
        std::process::exit(2);
    }

    let host_exe = match find_plugin_host_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("plugin_check: FAIL {e}");
            std::process::exit(1);
        }
    };

    let mut core = DemoCore::new(1);
    let mut registry = ModeRegistry::new();
    registry
        .register(
            "builtin.model",
            ModeDescriptor {
                id: "model".to_string(),
                name: "Model".to_string(),
                group: "group.model".to_string(),
                panel_kinds: vec!["model.viewport".to_string()],
                tool_ids: vec!["model.select".to_string()],
            },
            None,
        )
        .expect("register builtin model mode");

    let mut bad_contained = 0usize;
    let mut bad_edits_applied = 0usize;
    let mut core_valid = true;

    let bad_specs: [(&str, &str); 7] = [
        ("bad_version", "refused"),
        ("bad_panic", "crashed"),
        ("bad_crash", "crashed"),
        ("bad_hang", "hung"),
        ("bad_bytes", "bad_message"),
        ("bad_edit", "ok"),
        ("bad_hijack", "refused"),
    ];

    for (name, expected_label) in bad_specs {
        let rev_before = core.revision();
        let hash_before = core.content_hash();
        let (outcome, applied, rejected) = match run_single_plugin(name, &host_exe, deadline_ms, &mut registry, &mut core) {
            Ok(res) => res,
            Err(e) => {
                eprintln!("plugin_check: FAIL {e}");
                std::process::exit(1);
            }
        };
        bad_edits_applied += applied;
        if core.validate().is_err() || core.revision() != rev_before || core.content_hash() != hash_before {
            core_valid = false;
        }
        println!("plugin {name}: {} {outcome} (rejected_edits={rejected})", outcome.label());

        let matches_expected = match name {
            "bad_version" => matches!(
                &outcome,
                PluginOutcome::Refused { code, .. } if code == "abi_major_mismatch"
            ),
            "bad_hijack" => matches!(
                &outcome,
                PluginOutcome::Refused { code, .. } if code == "id_owned"
            ),
            "bad_edit" => outcome.label() == expected_label && rejected == 4,
            _ => outcome.label() == expected_label,
        };
        if matches_expected && applied == 0 {
            bad_contained += 1;
        }
        if expect_refused.as_deref() == Some(name)
            && !matches!(outcome, PluginOutcome::Refused { .. })
        {
            println!("plugin_check: FAIL {name} was not refused");
            std::process::exit(1);
        }
    }

    let rev_before_good = core.revision();
    let (good_outcome, good_applied, good_rejected) =
        match run_single_plugin("good", &host_exe, deadline_ms, &mut registry, &mut core) {
            Ok(res) => res,
            Err(e) => {
                eprintln!("plugin_check: FAIL {e}");
                std::process::exit(1);
            }
        };
    println!("plugin good: {} {good_outcome}", good_outcome.label());

    if expect_refused.as_deref() == Some("good")
        && !matches!(good_outcome, PluginOutcome::Refused { .. })
    {
        println!("plugin_check: FAIL good was not refused");
        std::process::exit(1);
    }

    if core.validate().is_err() {
        core_valid = false;
    }

    let good_ok = matches!(good_outcome, PluginOutcome::Ok)
        && good_applied == 1
        && good_rejected == 0
        && core.revision() == rev_before_good + 1;

    if bad_contained == 7 && core_valid && bad_edits_applied == 0 && good_ok {
        println!(
            "plugin_check: ok bad=7 refused_or_contained={bad_contained} core_valid=yes bad_edits_applied={bad_edits_applied} good=ok"
        );
    } else {
        println!(
            "plugin_check: FAIL bad=7 refused_or_contained={bad_contained} core_valid={} bad_edits_applied={bad_edits_applied} good={}",
            if core_valid { "yes" } else { "no" },
            if good_ok { "ok" } else { "fail" }
        );
        std::process::exit(1);
    }
}
