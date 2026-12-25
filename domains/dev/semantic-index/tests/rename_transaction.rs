//! Public workspace rename contract on a trusted, dependency-free Cargo fixture.
//! Needs a working `rust-analyzer`; without one these tests fail.

use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use semantic_index::{RenameVerification, RustWorkspaceIndex, WorkspaceRename};

const FIRST: &str = "src/alpha.rs";
const LIB: &str = "src/lib.rs";
const LOCAL: &str = "src/local.rs";
const LAST: &str = "src/zeta/mod.rs";
const SOURCES: [(&str, &str); 4] = [
    (
        FIRST,
        "pub fn size(scale: u8) -> u8 {\r\n    scale + crate::Widget.scale()\n}\r\n",
    ),
    (
        LIB,
        "pub mod alpha;\r\npub mod local;\npub mod zeta;\r\n\
         pub struct Widget;\n// é音 scale\r\n\
         impl Widget { pub fn scale(&self) -> u8 { 8 } }\n",
    ),
    (LOCAL, "pub fn count() -> u8 { let scale = 1; scale }\n"),
    (
        LAST,
        "pub const TEXT: &str = \"scale 😺\";\r\npub fn read() -> u8 { crate::Widget.scale() }",
    ),
];

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(1);
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "rename-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let ws = Self(dir);
        fs::create_dir_all(ws.0.join("src/zeta")).unwrap();
        fs::write(
            ws.0.join("Cargo.toml"),
            "[workspace]\n[package]\nname = \"shapes\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        for (rel, content) in SOURCES {
            fs::write(ws.0.join(rel), content).unwrap();
        }
        ws
    }

    fn plan(&self) -> WorkspaceRename {
        let index = RustWorkspaceIndex::load(&self.0).unwrap();
        let at = index.source(LIB).unwrap().find("scale(&").unwrap();
        index.plan_rename(LIB, at, "measure").unwrap()
    }

    fn check_sources(&self, except: Option<&str>) {
        for (rel, text) in SOURCES {
            if Some(rel) != except {
                assert_eq!(
                    fs::read(self.0.join(rel)).unwrap(),
                    text.as_bytes(),
                    "{rel}"
                );
            }
        }
        self.check_clean();
    }

    fn check_clean(&self) {
        for dir in ["src", "src/zeta"] {
            for entry in fs::read_dir(self.0.join(dir)).unwrap() {
                let path = entry.unwrap().path();
                assert!(
                    !path.file_name().unwrap().to_string_lossy().starts_with('.'),
                    "unexpected staging file {}",
                    path.display()
                );
            }
        }
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn accepted_bytes_match_preview_and_build_with_unrelated_bindings_intact() {
    let ws = Workspace::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(ws.0.join(FIRST), fs::Permissions::from_mode(0o750)).unwrap();
    }
    let perms = fs::metadata(ws.0.join(FIRST)).unwrap().permissions();
    let plan = ws.plan();
    let preview = plan
        .preview(&RustWorkspaceIndex::load(&ws.0).unwrap())
        .unwrap();
    assert_eq!(plan.apply(&ws.0).unwrap(), [FIRST, LIB, LAST]);
    for (rel, text) in SOURCES {
        let expected = text.replace("scale(", "measure(");
        if rel == LOCAL {
            assert!(!preview.contains_key(rel));
        } else {
            assert_eq!(preview[rel], expected, "{rel}");
        }
        assert_eq!(
            fs::read(ws.0.join(rel)).unwrap(),
            expected.as_bytes(),
            "{rel}"
        );
    }
    assert_eq!(fs::metadata(ws.0.join(FIRST)).unwrap().permissions(), perms);
    ws.check_clean();
    RustWorkspaceIndex::cargo_check(&ws.0, &ws.0.join("target"), None).unwrap();
}

#[test]
fn reviewed_occurrences_preserve_unrelated_bindings_and_check_unselected_files() {
    let ws = Workspace::new();
    let lib = "pub mod local;\npub fn draw() {}\r\npub fn call() { draw(); }\n\
               pub fn local() -> i32 { let draw = 4; draw }\r\n";
    let other = "pub fn amount() -> i32 { let draw = 5; draw }\n";
    fs::write(ws.0.join(LIB), lib).unwrap();
    fs::write(ws.0.join(LOCAL), other).unwrap();
    let index = RustWorkspaceIndex::load(&ws.0).unwrap();
    let cursor = lib.find("draw();").unwrap();
    // Resolved: only the function and its call.
    let resolved = index.plan_rename(LIB, cursor, "render").unwrap();
    assert_eq!(resolved.verification(), RenameVerification::Analyzer);
    assert_eq!(resolved.edits.keys().collect::<Vec<_>>(), [LIB]);
    assert_eq!(
        resolved.preview(&index).unwrap()[LIB],
        lib.replacen("draw", "render", 2)
    );
    // Syntax only: it also proposes unrelated locals, which review removes.
    let plan = index
        .plan_rename_syntax_only(LIB, cursor, "render")
        .unwrap();
    assert_eq!(plan.verification(), RenameVerification::SyntaxOnly);
    assert_eq!(plan.edits[LIB].len(), 4);
    assert_eq!(plan.edits[LOCAL].len(), 2);
    let selected = plan
        .select_edits(&index, |file, (start, _)| file == LIB && start <= cursor)
        .unwrap();
    let preview = selected.preview(&index).unwrap();
    assert_eq!(preview.len(), 1);
    assert_eq!(preview[LIB], lib.replacen("draw", "render", 2));
    assert_eq!(fs::read_to_string(ws.0.join(LIB)).unwrap(), lib);

    // Without an index, the same selection is checked against the disk.
    let on_disk = plan
        .select_edits_on_disk(&ws.0, |file, (start, _)| file == LIB && start <= cursor)
        .unwrap();
    assert_eq!(on_disk.preview(&index).unwrap(), preview);

    let changed = format!("{other}// someone else edited this\n");
    fs::write(ws.0.join(LOCAL), &changed).unwrap();
    let updated = RustWorkspaceIndex::load(&ws.0).unwrap();
    assert!(plan.select_edits(&updated, |_, _| true).is_err());
    assert!(selected.apply(&ws.0).unwrap_err().contains(LOCAL));
    assert_eq!(fs::read_to_string(ws.0.join(LOCAL)).unwrap(), changed);
    assert_eq!(fs::read_to_string(ws.0.join(LIB)).unwrap(), lib);
    ws.check_clean();

    fs::write(ws.0.join(LOCAL), other).unwrap();
    assert_eq!(selected.apply(&ws.0).unwrap(), [LIB]);
    assert_eq!(fs::read_to_string(ws.0.join(LIB)).unwrap(), preview[LIB]);
    assert_eq!(fs::read_to_string(ws.0.join(LOCAL)).unwrap(), other);
    ws.check_clean();
    RustWorkspaceIndex::cargo_check(&ws.0, &ws.0.join("target"), None).unwrap();
}

#[test]
fn occurrence_selection_cannot_omit_the_definition_or_authorize_forged_edits() {
    let ws = Workspace::new();
    let index = RustWorkspaceIndex::load(&ws.0).unwrap();
    let mut plan = ws.plan();
    assert_eq!(plan.select_edits(&index, |_, _| true).unwrap(), plan);
    assert!(
        plan.select_edits(&index, |file, _| file != LIB)
            .unwrap_err()
            .contains("definition")
    );
    let mut selection = plan.select_edits(&index, |file, _| file != LAST).unwrap();
    selection
        .edits
        .insert(LAST.into(), plan.edits[LAST].clone());
    assert!(selection.apply(&ws.0).is_err());
    plan.edits.remove(FIRST);
    assert!(plan.select_edits(&index, |_, _| true).is_err());
    ws.check_sources(None);
}

#[test]
fn a_method_on_another_type_is_not_renamed() {
    let ws = Workspace::new();
    fs::write(
        ws.0.join(LOCAL),
        "struct Other;\nimpl Other { fn scale(&self) {} }\n",
    )
    .unwrap();
    let index = RustWorkspaceIndex::load(&ws.0).unwrap();
    let at = index.source(LIB).unwrap().find("scale(&").unwrap();
    assert!(index.plan_rename_syntax_only(LIB, at, "measure").is_err());
    let plan = index.plan_rename(LIB, at, "measure").unwrap();
    assert_eq!(plan.edits.keys().collect::<Vec<_>>(), [FIRST, LIB, LAST]);
    ws.check_sources(Some(LOCAL));
}

#[test]
fn last_source_changed_then_restored_permits_retry() {
    let ws = Workspace::new();
    let plan = ws.plan();
    let path = ws.0.join(LAST);
    let edited = SOURCES[3].1.replace("read", "edit");
    fs::write(&path, &edited).unwrap();
    let err = plan.apply(&ws.0).unwrap_err();
    assert!(err.contains(LAST) && err.contains("changed since"), "{err}");
    ws.check_sources(Some(LAST));
    assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    fs::write(&path, SOURCES[3].1).unwrap();
    assert_eq!(plan.apply(&ws.0).unwrap(), [FIRST, LIB, LAST]);
    ws.check_clean();
}

#[test]
fn new_binding_in_previously_unedited_source_invalidates_plan() {
    let ws = Workspace::new();
    let plan = ws.plan();
    let conflict = "pub fn measure() {}\n";
    fs::write(ws.0.join(LOCAL), conflict).unwrap();
    assert!(plan.apply(&ws.0).is_err());
    ws.check_sources(Some(LOCAL));
    assert_eq!(fs::read_to_string(ws.0.join(LOCAL)).unwrap(), conflict);
}

#[test]
fn newly_indexable_caller_invalidates_plan() {
    let ws = Workspace::new();
    let plan = ws.plan();
    let caller = "pub fn call() -> u8 { crate::Widget.scale() }\n";
    fs::write(ws.0.join("src/extra.rs"), caller).unwrap();
    assert!(plan.apply(&ws.0).is_err());
    ws.check_sources(None);
    assert_eq!(
        fs::read_to_string(ws.0.join("src/extra.rs")).unwrap(),
        caller
    );
}

#[test]
fn public_plan_fields_cannot_bypass_validation_or_omit_edits() {
    let ws = Workspace::new();
    let index = RustWorkspaceIndex::load(&ws.0).unwrap();
    let mut plan = ws.plan();
    plan.edits.remove(LAST);
    assert!(plan.preview(&index).is_err());
    assert!(plan.apply(&ws.0).is_err());
    let mut plan = ws.plan();
    plan.new_name = "size".into();
    assert!(plan.apply(&ws.0).is_err());
    let mut plan = ws.plan();
    plan.edits.get_mut(FIRST).unwrap()[0] = (usize::MAX, usize::MAX);
    assert!(plan.preview(&index).is_err());
    assert!(plan.apply(&ws.0).is_err());
    let mut plan = ws.plan();
    plan.edits.insert("../foreign.rs".into(), vec![(0, 5)]);
    assert!(plan.apply(&ws.0).is_err());
    ws.check_sources(None);
}

#[test]
fn readonly_last_file_blocks_replacement_even_in_writable_directory() {
    let ws = Workspace::new();
    let plan = ws.plan();
    let path = ws.0.join(LAST);
    let original = fs::metadata(&path).unwrap().permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly.clone()).unwrap();
    let result = plan.apply(&ws.0);
    let actual = fs::metadata(&path).unwrap().permissions();
    fs::set_permissions(&path, original).unwrap();
    assert!(result.is_err(), "{result:?}");
    assert_eq!(actual, readonly);
    ws.check_sources(None);
}

#[cfg(unix)]
#[test]
fn unwritable_last_parent_cannot_leave_earlier_files_changed() {
    use std::os::unix::fs::PermissionsExt;
    let ws = Workspace::new();
    let plan = ws.plan();
    let path = ws.0.join("src/zeta");
    let original = fs::metadata(&path).unwrap().permissions();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o555)).unwrap();
    let result = plan.apply(&ws.0);
    fs::set_permissions(&path, original).unwrap();
    assert!(result.is_err(), "{result:?}");
    ws.check_sources(None);
}

#[cfg(unix)]
#[test]
fn matching_bytes_through_redirected_parent_or_leaf_are_never_published() {
    use std::os::unix::fs::symlink;
    for redirect in ["src/zeta", LAST] {
        let ws = Workspace::new();
        let plan = ws.plan();
        let path = ws.0.join(redirect);
        let original = ws.0.join("elsewhere");
        fs::rename(&path, &original).unwrap();
        symlink(&original, &path).unwrap();
        assert!(plan.apply(&ws.0).is_err(), "{redirect}");
        assert!(path.is_symlink());
        ws.check_sources(None);
    }
}

#[cfg(unix)]
#[test]
fn a_hard_link_is_not_silently_split_by_replacement() {
    let ws = Workspace::new();
    let plan = ws.plan();
    fs::hard_link(ws.0.join(LAST), ws.0.join("alias")).unwrap();
    assert!(plan.apply(&ws.0).is_err());
    ws.check_sources(None);
    assert_eq!(
        fs::read_to_string(ws.0.join("alias")).unwrap(),
        SOURCES[3].1
    );
}
