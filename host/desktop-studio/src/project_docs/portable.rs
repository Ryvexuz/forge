//! Portable export copies what a project document embeds and, in collected
//! mode, the files its artifact index records ([`collect`]). A project that
//! needs any other file is refused here, from the document text alone: nothing
//! is opened or probed, so a missing file is refused like a present one.
//!
//! Recorded outputs (the DCC look-dev PNG), the source editor's cached buffers
//! and documents this build does not know are not dependencies.

use std::collections::BTreeSet;

use nodegraph::subgraph::ASSET_PREFIX;

mod copy;
pub(crate) use copy::collect;

use super::{artifact_index, dcc_stage, media_ws};
use crate::geo_real_import::{GEO_IMPORTED_TERRAIN_DOC_KEY, decode_remembered_terrain};
use crate::material_graph::MATH_GRAPH_DOC;
use crate::session::StudioSessionData;

/// Indexed files named in the refusal before the rest are only counted.
const LISTED_ARTIFACTS: usize = 5;

/// Refuses `data` if any part of it depends on a file outside the project,
/// naming every such dependency and what to do about it.
pub(crate) fn validate(data: &StudioSessionData) -> Result<(), String> {
    check(data, false)
}

/// [`validate`] for an export that also runs [`collect`]: indexed files are
/// allowed, every other outside dependency is still refused.
pub(crate) fn validate_export(data: &StudioSessionData) -> Result<(), String> {
    check(data, true)
}

fn check(data: &StudioSessionData, collected: bool) -> Result<(), String> {
    let invalid = |key: &str, e: String| format!("project document '{key}' invalid: {e}");
    let mut problems = Vec::new();

    if let Some(payload) = data.studio_doc(media_ws::DOC_KEY) {
        for (clip, path) in
            media_ws::footage_references(payload).map_err(|e| invalid(media_ws::DOC_KEY, e))?
        {
            problems.push(format!(
                "media clip {clip} uses footage file '{}': remove that clip",
                path.display()
            ));
        }
    }

    if let Some(payload) = data.studio_doc(dcc_stage::DOC_KEY) {
        let (state, _) =
            dcc_stage::parse_state(payload).map_err(|e| invalid(dcc_stage::DOC_KEY, e))?;
        for (label, path) in [
            ("USD stage", state.usd_stage_path),
            ("rig", state.rig_asset_path),
            ("character", state.character_asset_path),
        ] {
            if let Some(path) = path {
                problems.push(format!(
                    "DCC stage {label} is the file '{path}': clear it from the DCC stage"
                ));
            }
        }
    }

    if let Some(payload) = data.studio_doc(artifact_index::DOC_KEY) {
        let prepared =
            artifact_index::prepare(payload).map_err(|e| invalid(artifact_index::DOC_KEY, e))?;
        let index = prepared.index();
        if !collected && !index.is_empty() {
            let mut listed: Vec<String> = index
                .records()
                .take(LISTED_ARTIFACTS)
                .map(|record| format!("'{}'", record.path()))
                .collect();
            if index.len() > LISTED_ARTIFACTS {
                listed.push(format!("{} more", index.len() - LISTED_ARTIFACTS));
            }
            problems.push(format!(
                "the artifact index lists project files ({}): remove those artifacts from the index",
                listed.join(", ")
            ));
        }
    }

    if let Some(payload) = data.studio_doc(GEO_IMPORTED_TERRAIN_DOC_KEY) {
        let terrain = decode_remembered_terrain(payload)
            .map_err(|e| invalid(GEO_IMPORTED_TERRAIN_DOC_KEY, e))?;
        problems.push(format!(
            "imported terrain reads the DEM file '{}': remove the imported terrain",
            terrain.dem_path.display()
        ));
    }

    let material_graph = data
        .material
        .as_deref()
        .and_then(|body| body.split_once("\ngraph\n"))
        .map(|(_, graph)| graph);
    for (label, graph) in [
        ("material", material_graph),
        ("material graph draft", data.graph_draft.as_deref()),
        ("math graph", data.studio_doc(MATH_GRAPH_DOC)),
    ] {
        for group in graph.map(linked_groups).unwrap_or_default() {
            problems.push(format!(
                "{label} links the group file '{group}': replace the linked group with plain nodes"
            ));
        }
    }

    if problems.is_empty() {
        return Ok(());
    }
    Err(format!(
        "portable export needs a self-contained project. {}",
        problems.join("; ")
    ))
}

/// Library files named by `asset/<file>` node kinds in graph text.
fn linked_groups(graph: &str) -> BTreeSet<&str> {
    graph
        .lines()
        .filter_map(|line| line.split(',').nth(1)?.strip_prefix(ASSET_PREFIX))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DesktopStudioApp;
    use crate::dcc_stage::DccStageState;
    use crate::geo_real_import::{RememberedGeoTerrain, encode_remembered_terrain};

    fn empty() -> StudioSessionData {
        StudioSessionData::from_text("BSSESSION 1\n").expect("bare project")
    }

    fn with_doc(key: &str, payload: String) -> StudioSessionData {
        let mut data = empty();
        data.set_studio_doc(key, payload).expect("set document");
        data
    }

    fn refusal(data: &StudioSessionData) -> String {
        validate(data).expect_err("project with an external dependency")
    }

    fn assert_names(message: &str, parts: &[&str]) {
        for part in parts {
            assert!(message.contains(part), "missing {part:?} in {message}");
        }
    }

    fn media_payload() -> String {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.workspace.interactive.media.playhead_sec = 1.0;
        media_ws::capture(&app)
            .expect("capture media")
            .expect("edited media")
    }

    #[test]
    fn embedded_and_unknown_documents_are_accepted() {
        assert_eq!(validate(&empty()), Ok(()));
        assert_eq!(
            validate(&with_doc(media_ws::DOC_KEY, media_payload())),
            Ok(())
        );
        assert_eq!(validate(&with_doc("lab_notes", "a note".into())), Ok(()));
    }

    #[test]
    fn media_footage_is_refused_without_existing_on_disk() {
        let payload = media_payload();
        let clip = DesktopStudioApp::new_cpu_preview()
            .workspace
            .interactive
            .media
            .clips[0]
            .id;
        // "gone.mov" in the document's hex string encoding.
        let footage = format!("footage_count=1\nfootage={clip} 0 676f6e652e6d6f76\n");
        let payload = payload.replace("live_workspace=", &format!("{footage}live_workspace="));
        let message = refusal(&with_doc(media_ws::DOC_KEY, payload));
        assert_names(&message, &[&format!("media clip {clip}"), "gone.mov"]);
    }

    #[test]
    fn dcc_sources_are_refused_but_a_recorded_output_is_not() {
        let mut state = DccStageState {
            last_lookdev_output_png: Some("lookdev.png".into()),
            ..Default::default()
        };
        let encode = |state: &DccStageState| {
            with_doc(
                dcc_stage::DOC_KEY,
                state.to_json_string().expect("encode stage"),
            )
        };
        assert_eq!(validate(&encode(&state)), Ok(()));
        state.usd_stage_path = Some("set.usda".into());
        state.rig_asset_path = Some("hero_rig.gltf".into());
        state.character_asset_path = Some("hero.glb".into());
        let message = refusal(&encode(&state));
        assert_names(
            &message,
            &["USD stage", "set.usda", "hero_rig.gltf", "hero.glb"],
        );
    }

    #[test]
    fn indexed_artifacts_are_refused_and_the_list_is_bounded() {
        let records: Vec<String> = (0..7)
            .map(|i| {
                format!(
                    r#"{{"bytes":1,"path":"out/{i}.bin","sha256":"{}","uri":"out://{i}"}}"#,
                    "0".repeat(64)
                )
            })
            .collect();
        let payload = format!(
            r#"{{"artifacts":[{}],"format":"{}","version":1}}"#,
            records.join(","),
            artifact_index::FORMAT_TAG
        );
        let message = refusal(&with_doc(artifact_index::DOC_KEY, payload));
        assert_names(&message, &["out/0.bin", "out/4.bin", "2 more"]);
        assert!(!message.contains("out/5.bin"), "{message}");
    }

    #[test]
    fn collected_mode_allows_only_the_indexed_files() {
        let record = format!(
            r#"{{"bytes":1,"path":"out/a.bin","sha256":"{}","uri":"out://a"}}"#,
            "0".repeat(64)
        );
        let payload = format!(
            r#"{{"artifacts":[{record}],"format":"{}","version":1}}"#,
            artifact_index::FORMAT_TAG
        );
        let mut data = with_doc(artifact_index::DOC_KEY, payload);
        assert_eq!(validate_export(&data), Ok(()));
        data.graph_draft = Some("nodes\n0,asset/dirt.bsg,0,0\n".into());
        let message = validate_export(&data).expect_err("linked group");
        assert_names(&message, &["dirt.bsg"]);
        assert!(!message.contains("out/a.bin"), "{message}");
        let corrupted = with_doc(artifact_index::DOC_KEY, "corrupted".into());
        assert!(validate_export(&corrupted).is_err());
    }

    #[test]
    fn imported_terrain_is_refused() {
        let payload = encode_remembered_terrain(&RememberedGeoTerrain {
            name: "ridge".into(),
            dem_path: "ridge.tif".into(),
            target_crs: None,
            crs: "EPSG:32610".into(),
            dims: (4, 4),
            adapter_error: None,
            source: None,
        })
        .expect("encode terrain");
        let message = refusal(&with_doc(GEO_IMPORTED_TERRAIN_DOC_KEY, payload));
        assert_names(&message, &["DEM file", "ridge.tif"]);
    }

    #[test]
    fn linked_material_groups_are_refused_everywhere_at_once() {
        let graph = "schema=1\nkind=graph\nnodes\n0,asset/rust.bsg,0,0\nedges\n";
        let mut data = with_doc(MATH_GRAPH_DOC, graph.replace("rust", "sum"));
        data.material = Some(format!("material=hero/base_color\ngraph\n{graph}"));
        data.graph_draft = Some(graph.replace("rust", "dirt"));
        let message = refusal(&data);
        assert_names(
            &message,
            &[
                "material links the group file 'rust.bsg'",
                "draft links the group file 'dirt.bsg'",
                "math graph links the group file 'sum.bsg'",
            ],
        );
    }

    #[test]
    fn a_document_that_cannot_be_checked_is_refused() {
        for key in [
            media_ws::DOC_KEY,
            dcc_stage::DOC_KEY,
            artifact_index::DOC_KEY,
            GEO_IMPORTED_TERRAIN_DOC_KEY,
        ] {
            let message = refusal(&with_doc(key, "corrupted".into()));
            assert_names(&message, &[&format!("'{key}' invalid")]);
        }
    }
}
