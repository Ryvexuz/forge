//! `forge-model` command line: `eval`, `inspect`, `export`, `serve --mcp`.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::str::FromStr;

use agent_api::{JsonValue, PermissionScope};

use crate::export::{
    ExportFormat, ExportOptions, export_to, export_to_with, parse_step_schema,
    validate_destinations,
};
use crate::inspect::{InspectRequest, inspect};
use crate::kernel::{BrepBackend, KernelTag};
use crate::mcp::{McpServer, ServerConfig};
use crate::session::{EvalOptions, ModelSession, SessionConfig};

pub const USAGE: &str = "\
Usage:
  forge-model eval [--no-strict] [--full] [--check-interference] [--brep-backend auto|occt|faceted]
                   [--out DIR] [--render] [FILE.fmodel | -]
  forge-model inspect [--what part|history|kernel|features|lint|select|contacts|print|uv|topics]
                      [--part NAME] [--selector SEL] [--topic NAME] [--near-gap MM]
                      [--overhang-deg DEG] [--min-wall MM] [--build-volume X,Y,Z]
                      [--seam-angle DEG] [--margin UV] [--full] [FILE.fmodel]
  forge-model export --out DIR --format step|stl|dxf|png|3mf|obj|usda|usdz [--part NAME|'*'] [--name STEM]
                     [--views front,top,right,iso] [--step-schema ap214|ap203|ap242]
                     [--seam-angle DEG] [--margin UV] [FILE.fmodel | -]
  forge-model serve --mcp [--grant read_only|scene_mutate[,..]] [--out DIR] [--deny TOOL]... [--brep-backend ..]
                    [--asset-gen-config PATH]

eval runs the script as one transaction and prints the spatial diff (JSON). With --out every
part is exported to DIR (brep parts as .step, mesh parts as .stl); --render also writes the 4-view
preview DIR/preview.png. export evaluates the script and writes one part (default: every part)
in the given format (3mf/obj/usda/usdz with --part '*': every part in one assembly file; obj
and usd carry LSCM UVs). inspect --what print checks printability (watertight, overhangs, thin walls, bed contact,
build volume); inspect --what uv reports the UV unwrap (charts, seams, distortion, overlap). serve speaks MCP JSON-RPC on stdin/stdout; the default grant is read_only. Asset-gen provider config precedence: --asset-gen-config PATH > FORGE_ASSET_GEN_CONFIG > offline default (FORGE_ASSET_GEN_PROVIDER overrides the active provider).";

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
    asset_gen_config: Option<PathBuf>,
    scopes: BTreeSet<PermissionScope>,
    deny: BTreeSet<String>,
    render: bool,
    check_interference: bool,
    near_gap: Option<f64>,
    overhang_deg: Option<f64>,
    min_wall: Option<f64>,
    build_volume: Option<[f64; 3]>,
    seam_angle: Option<f64>,
    margin: Option<f64>,
    format: Option<String>,
    name: Option<String>,
    views: Option<Vec<String>>,
    step_schema: Option<String>,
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
            "--render" => o.render = true,
            "--check-interference" => o.check_interference = true,
            "--near-gap" => {
                let v = value(i, a)?;
                o.near_gap = Some(
                    v.parse::<f64>()
                        .ok()
                        .filter(|x| x.is_finite())
                        .ok_or_else(|| format!("--near-gap expects a number, not {v}"))?,
                );
                i += 1;
            }
            "--overhang-deg" | "--min-wall" | "--seam-angle" | "--margin" => {
                let v = value(i, a)?;
                let x = v
                    .parse::<f64>()
                    .ok()
                    .filter(|x| x.is_finite())
                    .ok_or_else(|| format!("{a} expects a number, not {v}"))?;
                match a {
                    "--overhang-deg" => o.overhang_deg = Some(x),
                    "--min-wall" => o.min_wall = Some(x),
                    "--seam-angle" => o.seam_angle = Some(x),
                    _ => o.margin = Some(x),
                }
                i += 1;
            }
            "--build-volume" => {
                let v = value(i, a)?;
                let xs: Vec<f64> = v
                    .split(',')
                    .map(|p| p.trim().parse::<f64>().ok().filter(|x| x.is_finite()))
                    .collect::<Option<_>>()
                    .ok_or_else(|| format!("--build-volume expects X,Y,Z in mm, not {v}"))?;
                let [x, y, z] = xs[..] else {
                    return Err(format!("--build-volume expects X,Y,Z in mm, not {v}"));
                };
                o.build_volume = Some([x, y, z]);
                i += 1;
            }
            "--format" => {
                o.format = Some(value(i, a)?);
                i += 1;
            }
            "--name" => {
                o.name = Some(value(i, a)?);
                i += 1;
            }
            "--views" => {
                o.views = Some(value(i, a)?.split(',').map(str::to_string).collect());
                i += 1;
            }
            "--step-schema" => {
                o.step_schema = Some(value(i, a)?);
                i += 1;
            }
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
            "--asset-gen-config" => {
                o.asset_gen_config = Some(PathBuf::from(value(i, a)?));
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
        "export" => cmd_export(&opts, config),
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
    if opts.render && opts.out.is_none() {
        eprintln!("forge-model: --render needs --out DIR");
        return 2;
    }
    let eo = EvalOptions {
        strict: opts.strict,
        full: opts.full,
        expected_rev: None,
        check_interference: opts.check_interference,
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
        let targets: Vec<_> = session
            .part_names()
            .into_iter()
            .filter_map(|name| {
                let format = match session.part(&name)?.body.kernel() {
                    KernelTag::Brep => ExportFormat::Step,
                    KernelTag::Mesh => ExportFormat::Stl,
                };
                Some((name, format))
            })
            .collect();
        if let Err(e) = validate_destinations(
            &session,
            targets
                .iter()
                .map(|(part, format)| (part.as_str(), *format, None)),
            opts.render.then_some(&diff),
        ) {
            print_json(&e.to_json(true));
            return 1;
        }
        let mut records = Vec::new();
        let mut failed = false;
        for (name, format) in targets {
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
        if opts.render {
            let rec = crate::export::preview_to(
                &session,
                root,
                crate::mcp::PREVIEW_STEM,
                &crate::preview::PreviewOptions::default(),
            );
            if let JsonValue::Object(m) = &mut diff {
                match rec {
                    Ok(r) => {
                        m.insert(
                            "preview_path".into(),
                            JsonValue::String(r.path.display().to_string()),
                        );
                        m.insert("preview_sha256".into(), JsonValue::String(r.sha256));
                    }
                    Err(e) => {
                        failed = true;
                        m.insert("preview_error".into(), e.to_json(false));
                    }
                }
            }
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
        near_gap: opts.near_gap,
        overhang_deg: opts.overhang_deg,
        min_wall_mm: opts.min_wall,
        build_volume_mm: opts.build_volume,
        seam_angle_deg: opts.seam_angle,
        margin: opts.margin,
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

fn cmd_export(opts: &Opts, config: SessionConfig) -> i32 {
    let usage = |msg: &str| {
        eprintln!("forge-model: {msg}\n\n{USAGE}");
        2
    };
    let Some(root) = &opts.out else {
        return usage("export needs --out DIR");
    };
    let Some(fmt) = &opts.format else {
        return usage("export needs --format");
    };
    let format = match ExportFormat::parse(fmt) {
        Ok(f) => f,
        Err(e) => {
            print_json(&e.to_json(false));
            return 2;
        }
    };
    let views = crate::preview::parse_views(opts.views.as_deref());
    let schema = parse_step_schema(opts.step_schema.as_deref());
    let d = crate::uv::UvOptions::default();
    let uv = crate::uv::UvOptions {
        seam_angle_deg: opts.seam_angle.unwrap_or(d.seam_angle_deg),
        margin: opts.margin.unwrap_or(d.margin),
    };
    let (views, step_schema) = match (views, schema, uv.validate()) {
        (Ok(v), Ok(s), Ok(())) => (v, s),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
            print_json(&e.to_json(false));
            return 2;
        }
    };
    let src = match read_source(opts.file.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("forge-model: {e}");
            return 2;
        }
    };
    let mut session = ModelSession::new(config);
    if let Err(e) = session.eval(&src, &EvalOptions::default()) {
        print_json(&e.to_json(true));
        return 1;
    }
    let eo = ExportOptions {
        step_schema,
        views,
        uv,
        ..ExportOptions::default()
    };
    let parts = match &opts.part {
        Some(p) => vec![p.clone()],
        None => session.part_names(),
    };
    if opts.name.is_some() && parts.len() > 1 {
        return usage("--name needs --part when the script has several parts");
    }
    if let Err(e) = validate_destinations(
        &session,
        parts
            .iter()
            .map(|part| (part.as_str(), format, opts.name.as_deref())),
        None,
    ) {
        print_json(&e.to_json(false));
        return 1;
    }
    let mut records = Vec::new();
    let mut failed = false;
    for part in &parts {
        match export_to_with(&session, root, part, format, opts.name.as_deref(), &eo) {
            Ok(r) => records.push(r.to_json()),
            Err(e) => {
                failed = true;
                records.push(e.to_json(false));
            }
        }
    }
    print_json(&agent_api::mcp::json_obj(vec![(
        "exports",
        JsonValue::Array(records),
    )]));
    i32::from(failed)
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
    let asset_gen_registry =
        match crate::asset_gen_config_cli::resolve_registry(opts.asset_gen_config.as_deref()) {
            Ok(reg) => reg,
            Err(e) => {
                eprintln!("forge-model: {e}");
                return 2;
            }
        };
    let mut scopes = opts.scopes;
    scopes.insert(PermissionScope::ReadOnly);
    let cfg = ServerConfig {
        scopes,
        deny: opts.deny,
        out_root: opts.out,
        create_out_root: false,
    };
    let mut server =
        McpServer::new(ModelSession::new(config), cfg).with_asset_gen_registry(asset_gen_registry);
    match server.serve(std::io::stdin().lock(), std::io::stdout().lock()) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("forge-model: stdio error: {e}");
            1
        }
    }
}
