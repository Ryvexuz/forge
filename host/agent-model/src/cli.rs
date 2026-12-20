//! `forge-model` command line: `eval`, `inspect`, `serve --mcp`.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::str::FromStr;

use agent_api::{JsonValue, PermissionScope};

use crate::export::{ExportFormat, export_to, parse_step_schema};
use crate::inspect::{InspectRequest, inspect};
use crate::kernel::{BrepBackend, KernelTag};
use crate::mcp::{McpServer, ServerConfig};
use crate::session::{EvalOptions, ModelSession, SessionConfig};

pub const USAGE: &str = "\
Usage:
  forge-model eval [--no-strict] [--full] [--brep-backend auto|occt|faceted] [--out DIR] [FILE.fmodel | -]
  forge-model inspect [--what part|history|kernel|features|lint|select|topics] [--part NAME]
                      [--selector SEL] [--topic NAME] [FILE.fmodel]
  forge-model serve --mcp [--grant read_only|scene_mutate[,..]] [--out DIR] [--deny TOOL]... [--brep-backend ..]

eval runs the script as one transaction and prints the spatial diff (JSON). With --out every
part is exported to DIR (brep parts as .step, mesh parts as .stl). serve speaks MCP JSON-RPC on
stdin/stdout; the default grant is read_only.";

#[derive(Debug, Default)]
struct Opts {
    strict: bool,
    full: bool,
    backend: BrepBackend,
    out: Option<PathBuf>,
    file: Option<String>,
    what: Option<String>,
    part: Option<String>,
    topic: Option<String>,
    selector: Option<String>,
    mcp: bool,
    scopes: BTreeSet<PermissionScope>,
    deny: BTreeSet<String>,
}

fn parse_opts(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        strict: true,
        ..Opts::default()
    };
    let mut i = 0;
    let value = |i: usize, flag: &str| -> Result<String, String> {
        args.get(i + 1)
            .cloned()
            .ok_or_else(|| format!("{flag} needs a value"))
    };
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--strict" => o.strict = true,
            "--no-strict" => o.strict = false,
            "--full" => o.full = true,
            "--mcp" => o.mcp = true,
            "--brep-backend" => {
                let v = value(i, a)?;
                o.backend = BrepBackend::parse(&v).ok_or_else(|| {
                    format!("--brep-backend must be auto, occt or faceted, not {v}")
                })?;
                i += 1;
            }
            "--out" => {
                o.out = Some(PathBuf::from(value(i, a)?));
                i += 1;
            }
            "--what" => {
                o.what = Some(value(i, a)?);
                i += 1;
            }
            "--part" => {
                o.part = Some(value(i, a)?);
                i += 1;
            }
            "--topic" => {
                o.topic = Some(value(i, a)?);
                i += 1;
            }
            "--selector" => {
                o.selector = Some(value(i, a)?);
                i += 1;
            }
            "--grant" => {
                for s in value(i, a)?.split(',') {
                    let scope =
                        PermissionScope::from_str(s).map_err(|e| format!("--grant: {e}"))?;
                    o.scopes.insert(scope);
                }
                i += 1;
            }
            "--deny" => {
                o.deny.insert(value(i, a)?);
                i += 1;
            }
            _ if a.starts_with("--") => return Err(format!("unknown flag {a}")),
            _ => {
                if o.file.is_some() {
                    return Err(format!("unexpected argument {a}"));
                }
                o.file = Some(a.to_string());
            }
        }
        i += 1;
    }
    Ok(o)
}

fn read_source(file: Option<&str>) -> Result<String, String> {
    match file {
        None | Some("-") => {
            let mut s = String::new();
            std::io::stdin()
                .read_to_string(&mut s)
                .map_err(|e| format!("reading stdin: {e}"))?;
            Ok(s)
        }
        Some(path) => {
            if !path.ends_with(&format!(".{}", crate::dsl::SCRIPT_EXTENSION)) {
                return Err(format!("{path}: scripts use the .fmodel extension"));
            }
            std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))
        }
    }
}

fn print_json(v: &JsonValue) {
    let text = agent_api::to_json_pretty(v).unwrap_or_else(|_| "null".into());
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}");
}

/// Runs the CLI; returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    let Some(cmd) = args.first() else {
        eprintln!("{USAGE}");
        return 2;
    };
    if matches!(cmd.as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return 0;
    }
    let opts = match parse_opts(&args[1..]) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("forge-model: {e}\n\n{USAGE}");
            return 2;
        }
    };
    let config = SessionConfig {
        brep_backend: opts.backend,
        ..SessionConfig::default()
    };
    match cmd.as_str() {
        "eval" => cmd_eval(&opts, config),
        "inspect" => cmd_inspect(&opts, config),
        "serve" => cmd_serve(opts, config),
        other => {
            eprintln!("forge-model: unknown command {other}\n\n{USAGE}");
            2
        }
    }
}

fn cmd_eval(opts: &Opts, config: SessionConfig) -> i32 {
    let src = match read_source(opts.file.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("forge-model: {e}");
            return 2;
        }
    };
    let mut session = ModelSession::new(config);
    let eo = EvalOptions {
        strict: opts.strict,
        full: opts.full,
        expected_rev: None,
    };
    let mut diff = match session.eval(&src, &eo) {
        Ok(d) => d,
        Err(e) => {
            print_json(&e.to_json(true));
            return 1;
        }
    };
    if let Some(root) = &opts.out {
        let schema =
            parse_step_schema(None).unwrap_or(brep_kernel::occt_native::StepWriteSchema::Ap214Is);
        let mut records = Vec::new();
        let mut failed = false;
        for name in session.part_names() {
            let Some(part) = session.part(&name) else {
                continue;
            };
            let format = match part.body.kernel() {
                KernelTag::Brep => ExportFormat::Step,
                KernelTag::Mesh => ExportFormat::Stl,
            };
            match export_to(&session, root, &name, format, None, schema) {
                Ok(r) => records.push(r.to_json()),
                Err(e) => {
                    failed = true;
                    records.push(e.to_json(false));
                }
            }
        }
        if let JsonValue::Object(m) = &mut diff {
            m.insert("exports".into(), JsonValue::Array(records));
        }
        print_json(&diff);
        return i32::from(failed);
    }
    print_json(&diff);
    0
}

fn cmd_inspect(opts: &Opts, config: SessionConfig) -> i32 {
    let mut session = ModelSession::new(config);
    if let Some(file) = &opts.file {
        let src = match read_source(Some(file)) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("forge-model: {e}");
                return 2;
            }
        };
        if let Err(e) = session.eval(&src, &EvalOptions::default()) {
            print_json(&e.to_json(true));
            return 1;
        }
    }
    let req = InspectRequest {
        what: opts.what.clone(),
        part: opts.part.clone(),
        topic: opts.topic.clone(),
        selector: opts.selector.clone(),
        full: opts.full,
    };
    match inspect(&session, &req) {
        Ok(v) => {
            print_json(&v);
            0
        }
        Err(e) => {
            print_json(&e.to_json(false));
            1
        }
    }
}

fn cmd_serve(opts: Opts, config: SessionConfig) -> i32 {
    if !opts.mcp {
        eprintln!("forge-model: serve needs --mcp\n\n{USAGE}");
        return 2;
    }
    if let Some(out) = &opts.out
        && !out.is_dir()
    {
        eprintln!("forge-model: --out {} is not a directory", out.display());
        return 2;
    }
    let mut scopes = opts.scopes;
    scopes.insert(PermissionScope::ReadOnly);
    let cfg = ServerConfig {
        scopes,
        deny: opts.deny,
        out_root: opts.out,
    };
    let mut server = McpServer::new(ModelSession::new(config), cfg);
    match server.serve(std::io::stdin().lock(), std::io::stdout().lock()) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("forge-model: stdio error: {e}");
            1
        }
    }
}
