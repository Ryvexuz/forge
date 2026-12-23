//! A journal hit preserves prior evidence even when the underlying files have changed.
use std::fs;
use std::path::Path;

use agent_api::workflow_manifest::{StudioKind, WORKFLOW_SCHEMA, WorkflowManifest, WorkflowStep};
use agent_api::workflow_runner::{
    StepExecutionOutput, StepStatus, WorkflowRunJournal, WorkflowRunner,
};
use agent_api::workflow_schedule::{
    ArtifactFailure, ArtifactPolicy, ArtifactRequirement, WorkflowScheduleError,
    verify_step_artifacts,
};
use foundation::sha256::sha256_hex;

fn copy_step(id: &str, source: &str, destination: &str, upstream: &[&str]) -> WorkflowStep {
    WorkflowStep {
        id: id.into(),
        studio: StudioKind::DevSelfHost,
        verb: "copy".into(),
        args: vec![source.into(), destination.into()],
        depends_on: upstream.iter().map(|id| (*id).into()).collect(),
        produces: vec![format!("dev://copies/{destination}")],
    }
}

/// Read and copy real bytes only when the runner asks for execution.
fn copy_files(
    root: &Path,
    manifest: &WorkflowManifest,
    previous: Option<&WorkflowRunJournal>,
) -> (WorkflowRunJournal, Vec<String>) {
    let mut reads = vec![];
    let journal = WorkflowRunner::new()
        .execute_with(manifest, previous, |step| {
            let [from, to] = step.args.as_slice() else {
                return Err("copy needs two paths".into());
            };
            reads.push(from.clone());
            fs::copy(root.join(from), root.join(to)).map_err(|e| e.to_string())?;
            let bytes = fs::read(root.join(to)).map_err(|e| e.to_string())?;
            Ok(StepExecutionOutput::new(format!("copied {from} to {to}"))
                .with_artifact_bytes(to, &bytes))
        })
        .unwrap();
    (journal, reads)
}

#[test]
fn unchanged_keys_reuse_digests_without_reading_changed_sources_or_recreating_moved_outputs() {
    let root = std::env::temp_dir().join(format!("forge-cache-provenance-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let mut manifest = WorkflowManifest {
        schema: WORKFLOW_SCHEMA.into(),
        name: "Copy chain".into(),
        description: None,
        steps: vec![
            copy_step("deliver", "mid.bin", "out.bin", &["read"]),
            copy_step("read", "in.bin", "mid.bin", &[]),
        ],
    };
    fs::write(root.join("in.bin"), b"old").unwrap();
    let (first, reads) = copy_files(&root, &manifest, None);
    assert_eq!(reads, ["in.bin", "mid.bin"]);
    assert_eq!(first.count(StepStatus::Succeeded), 2);
    let journal = first.to_json().unwrap();
    let prior = WorkflowRunJournal::from_json_str(&journal).unwrap();
    let old = sha256_hex(b"old");
    let policy = ArtifactPolicy::new(vec![
        ArtifactRequirement::new("out.bin", 3, 3).with_sha256(&old),
    ]);
    assert_eq!(
        verify_step_artifacts(&policy, &root).unwrap().total_bytes,
        3
    );
    fs::write(root.join("in.bin"), b"new").unwrap();
    fs::rename(root.join("out.bin"), root.join("saved.bin")).unwrap();

    let (cached, reads) = copy_files(&root, &manifest, Some(&prior));
    assert!(reads.is_empty());
    assert_eq!(cached.count(StepStatus::Cached), 2);
    assert_eq!(prior.to_json().unwrap(), journal);
    for step in &cached.steps {
        let before = prior.step(&step.id).unwrap();
        assert_eq!(step.cache_key, before.cache_key);
        assert_eq!(step.summary, before.summary);
        assert_eq!(step.artifacts, before.artifacts);
        assert_eq!(step.output_digest(), before.output_digest());
    }
    assert_eq!(cached.step("deliver").unwrap().artifacts["out.bin"], old);
    assert_eq!(fs::read(root.join("mid.bin")).unwrap(), b"old");
    assert!(matches!(
        verify_step_artifacts(&policy, &root),
        Err(WorkflowScheduleError::Artifact {
            failure: ArtifactFailure::Missing,
            ..
        })
    ));
    fs::write(root.join("out.bin"), b"bad").unwrap();
    let (again, reads) = copy_files(&root, &manifest, Some(&cached));
    assert!(reads.is_empty());
    assert_eq!(again, cached);
    assert!(
        matches!(verify_step_artifacts(&policy,&root),Err(WorkflowScheduleError::Artifact{
        failure:ArtifactFailure::DigestMismatch{expected,found},..
    }) if expected==old && found==sha256_hex(b"bad"))
    );

    // A changed step definition, unlike a change to the same input path, invalidates both keys.
    fs::rename(root.join("in.bin"), root.join("new.bin")).unwrap();
    manifest.steps[1].args[0] = "new.bin".into();
    let (rerun, reads) = copy_files(&root, &manifest, Some(&again));
    assert_eq!(reads, ["new.bin", "mid.bin"]);
    assert_eq!(rerun.count(StepStatus::Succeeded), 2);
    assert_eq!(
        rerun.step("deliver").unwrap().artifacts["out.bin"],
        sha256_hex(b"new")
    );
    assert_eq!(fs::read(root.join("out.bin")).unwrap(), b"new");
    assert_eq!(fs::read(root.join("saved.bin")).unwrap(), b"old");
    fs::remove_dir_all(root).unwrap();
}
