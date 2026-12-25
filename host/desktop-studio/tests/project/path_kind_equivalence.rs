//! The active prompt stores a PathRequestKind while completion reports a PathKind.
//! Both spellings of an authoring request must retain the same identity.

use std::path::PathBuf;

use desktop_studio::path_requests::{
    AuthoringPathKind as Authoring, PathKind, PathRequestKind as Request, PathRequestState,
    normalize_request_path,
};

const STUDIO: [Request; 12] = [
    Request::ProjectSaveAs,
    Request::ProjectOpen,
    Request::ExportCadStep,
    Request::ExportCadStl,
    Request::ExportCadGcode,
    Request::ExportGeoSvg,
    Request::ExportImagePng,
    Request::ExportDccHeroGlb,
    Request::ExportPlayableLevel,
    Request::ImportDem,
    Request::ImportObj,
    Request::ImportGlb,
];

fn requests() -> impl Iterator<Item = Request> {
    STUDIO
        .into_iter()
        .chain(Authoring::ALL.map(Request::Authoring))
}

#[test]
fn every_kind_round_trips_through_the_prompt() {
    let mut prompt = PathRequestState::default();
    for request in requests() {
        let canonical = PathKind::from(request);
        let nested = PathKind::Studio(request);
        for kind in [canonical, nested] {
            assert_eq!(Request::from(kind), request);
            assert_eq!(PathKind::from(Request::from(kind)), kind);
            prompt.open(kind, "take 2");
            assert_eq!(prompt.active().unwrap().kind, request);
            assert_eq!(prompt.path_kind(), Some(kind));
            assert_eq!(prompt.title(), Some(kind.title()));
            assert_eq!(kind.category_header(), request.category_header());
            assert_eq!(kind.noun(), request.noun());
            assert_eq!(kind.extensions(), request.extensions());
            assert_eq!(kind.is_write(), request.is_write());
            match request {
                Request::Authoring(author) => {
                    assert_eq!(kind, author);
                    assert_eq!(author, kind);
                    assert_eq!(Request::from(author), request);
                    assert_eq!(PathKind::from(author), kind);
                    assert_eq!(kind.is_folder(), author.is_folder());
                    assert_eq!(prompt.kind(), None);
                    assert!(
                        matches!(prompt.path_kind(), Some(PathKind::Authoring(a)) if a == author)
                    );
                }
                other => {
                    assert_eq!(prompt.kind(), Some(other));
                    assert!(!kind.is_folder());
                }
            }
        }
    }
}

#[test]
fn wrapping_does_not_merge_or_split_request_identities() {
    for request in requests() {
        for kind in [PathKind::from(request), PathKind::Studio(request)] {
            for other in requests() {
                let same = request == other;
                assert_eq!(kind == other, same, "{kind:?} vs {other:?}");
                assert_eq!(other == kind, same, "{other:?} vs {kind:?}");
                assert_eq!(kind == PathKind::from(other), same, "{kind:?} vs {other:?}");
                assert_eq!(
                    kind == PathKind::Studio(other),
                    same,
                    "{kind:?} vs {other:?}"
                );
                if let Request::Authoring(author) = other {
                    assert_eq!(kind == author, same, "{kind:?} vs {author:?}");
                    assert_eq!(author == kind, same, "{author:?} vs {kind:?}");
                    assert_eq!(request == author, same, "{request:?} vs {author:?}");
                    assert_eq!(author == request, same, "{author:?} vs {request:?}");
                }
            }
        }
    }
}

#[test]
fn project_extensions_depend_on_the_final_name_and_keep_existing_spellings() {
    for (typed, expected) in [
        ("'work.v2/part v1.2'", "work.v2/part v1.2.bssession"),
        ("part.bs", "part.bs"),
        ("part.v2", "part.v2"),
        ("part.BSSESSION", "part.BSSESSION"),
        ("part.2b", "part.2b.bssession"),
        ("part.x", "part.x.bssession"),
        ("part.", "part.bssession"),
        (".profile", ".profile.bssession"),
        ("a.b.c", "a.b.c.bssession"),
    ] {
        assert_eq!(
            normalize_request_path(Request::ProjectSaveAs, typed).unwrap(),
            PathBuf::from(expected)
        );
    }
    for typed in ["", "''", ".", "..", "work/..", "work/", "work\\", "name\0x"] {
        assert!(
            normalize_request_path(Request::ProjectSaveAs, typed).is_err(),
            "{typed:?}"
        );
    }
    for kind in [
        PathKind::Authoring(Authoring::ExportCadPartStep),
        PathKind::Studio(Request::Authoring(Authoring::ExportCadPartStep)),
    ] {
        assert_eq!(
            normalize_request_path(kind, "work.stp/part.v2").unwrap(),
            PathBuf::from("work.stp/part.v2.step")
        );
        assert_eq!(
            normalize_request_path(kind, "work/part.StP").unwrap(),
            PathBuf::from("work/part.StP")
        );
    }
}

#[test]
fn extension_normalization_does_not_open_or_rewrite_device_stems() {
    // These are lexical checks for Save As only. Never open an OS device.
    for (input, expected) in [
        ("CON", "CON.bssession"),
        ("aux.bs", "aux.bs"),
        ("COM1.v2", "COM1.v2"),
        ("lpt9.2", "lpt9.2.bssession"),
    ] {
        assert_eq!(
            normalize_request_path(Request::ProjectSaveAs, input).unwrap(),
            PathBuf::from(expected)
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_paths_use_the_final_component_after_either_separator() {
    for (typed, expected) in [
        (r"C:\work.v2\part v1.2", r"C:\work.v2\part v1.2.bssession"),
        (r"C:\work.v2/part.bs", r"C:\work.v2/part.bs"),
        (
            r"\\server\share\files.v2\part",
            r"\\server\share\files.v2\part.bssession",
        ),
    ] {
        assert_eq!(
            normalize_request_path(Request::ProjectSaveAs, typed).unwrap(),
            PathBuf::from(expected)
        );
    }
    for folder in [r"C:\", r"C:\work\", r"\\server\share\"] {
        assert!(normalize_request_path(Request::ProjectSaveAs, folder).is_err());
    }
}

#[test]
fn project_requests_accept_opt_in_bsproject_while_keeping_bssession_default() {
    for request in [Request::ProjectSaveAs, Request::ProjectOpen] {
        assert_eq!(request.default_extension(), Some("bssession"));
        assert_eq!(request.extensions(), &["bssession", "bsproject"]);
        assert_eq!(
            PathKind::from(request).extensions(),
            &["bssession", "bsproject"]
        );
        for (typed, expected) in [
            ("scene", "scene.bssession"),
            ("scene.bsproject", "scene.bsproject"),
            ("scene.BSPROJECT", "scene.BSPROJECT"),
            ("'work.v2/part v1.2.bsproject'", "work.v2/part v1.2.bsproject"),
            ("CON.bsproject", "CON.bsproject"),
        ] {
            assert_eq!(
                normalize_request_path(request, typed).unwrap(),
                PathBuf::from(expected),
                "{request:?} {typed:?}"
            );
        }
    }
    assert_eq!(
        normalize_request_path(Request::ExportCadStl, "part.bsproject").unwrap(),
        PathBuf::from("part.bsproject.stl")
    );
}
