#[path = "abi.rs"]
pub mod abi;
#[path = "alloc_stats.rs"]
pub mod alloc_stats;
#[path = "bidi.rs"]
pub mod bidi;
#[path = "fonts.rs"]
pub mod fonts;
#[path = "mixed.rs"]
pub mod mixed;
#[path = "paths.rs"]
pub mod paths;
#[path = "render.rs"]
pub mod render;
#[path = "scroll.rs"]
pub mod scroll;
#[path = "shape.rs"]
pub mod shape;

pub fn dispatch(args: &[String]) -> u8 {
    let Some(subcmd) = args.first().map(String::as_str) else {
        eprintln!("usage: textcheck <fonts|shape|bidi|mixed|render|scroll|abi> [flags]");
        return 2;
    };
    let rest = &args[1..];
    match subcmd {
        "fonts" => fonts::run(rest),
        "shape" => shape::run(rest),
        "bidi" => bidi::run(rest),
        "mixed" => mixed::run(rest),
        "render" => render::run(rest),
        "scroll" => scroll::run(rest),
        "abi" => abi::run(rest),
        other => {
            eprintln!("unknown subcommand: {other}");
            2
        }
    }
}
