//! Standalone G03 player. Launch with no arguments from a verified package.
//! See examples/package_habit.rs for packaging and offline replay.
use game_editor::HabitProject;
use std::path::Path;
fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice(){
        [op,source,dest] if op=="pack"=>HabitProject::pack_portable(Path::new(source),Path::new(dest)),
        [op,dir] if op=="--verify"=>HabitProject::verify_portable(Path::new(dir)),
        [op,out] if op=="--replay"=>HabitProject::play_portable(Some(Path::new(out))),
        []=>HabitProject::play_portable(None),
        _=>Err("usage: habit-player [pack SOURCE NEW_DIR | --verify PACKAGE | --replay NEW_CAPTURE_DIR]".into()),
    }
}
