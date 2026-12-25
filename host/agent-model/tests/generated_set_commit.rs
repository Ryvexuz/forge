//! Publish all files in a standalone model generation or report a recoverable failure.
//! Send the same MCP requests as an ordinary client. No Studio or network provider.
use foundation::path::Canonical as _;
mod common;

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent_api::JsonValue;
use agent_api::asset_gen::{
    AssetGenArtifact, AssetGenArtifactKind, AssetGenError, AssetGenHealth, AssetGenJobId,
    AssetGenJobStatus, AssetGenProvider, AssetGenProviderInfo, AssetGenResponse,
    DeterministicMockProvider, EditImageRequest, GenerateImageRequest, ImageTo3dRequest,
    RemoveBgRequest,
};
use agent_api::mcp::{INVALID_PARAMS, json_obj};
use agent_model::BrepBackend;
use agent_model::asset_gen_tools::{TOOL_ASSET_GEN, TOOL_GENERATE_IMAGE, TOOL_JOB_STATUS};
use common::{Client, get, s, scratch, text};

const BASE: &str = "set/cover.png";
const FIRST: &str = "set/cover_1.json";
const LAST: &str = "set/cover_2.json";

struct Site(PathBuf);

impl Site {
    fn new() -> Self {
        Self(scratch("generated-set"))
    }

    fn old(&self) {
        fs::create_dir(self.0.join("set")).unwrap();
        for rel in [BASE, FIRST, LAST] {
            fs::write(self.0.join(rel), format!("original {rel}")).unwrap();
        }
    }

    fn unchanged(&self) {
        for rel in [BASE, FIRST, LAST] {
            assert_eq!(
                fs::read(self.0.join(rel)).unwrap(),
                format!("original {rel}").as_bytes(),
                "{rel}"
            );
        }
        assert_eq!(fs::read_dir(self.0.join("set")).unwrap().count(), 3);
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The local PNG provider with two accompanying JSON records. Neither
/// provider-suggested name may control the parent or override the client's stem.
struct LocalSet<F> {
    png: DeterministicMockProvider,
    on_response: F,
}

fn add_records(artifacts: &mut Vec<AssetGenArtifact>) {
    for i in [1, 2] {
        let data = format!(r#"{{"member":{i}}}"#);
        artifacts.push(AssetGenArtifact::new(
            format!("record-{i}"),
            AssetGenArtifactKind::MetadataJson,
            "application/json",
            "payload.json",
            data.into_bytes(),
            None,
            None,
            Default::default(),
        ));
    }
}

impl<F: Fn(&mut [AssetGenArtifact]) + Send + Sync> AssetGenProvider for LocalSet<F> {
    fn info(&self) -> AssetGenProviderInfo {
        self.png.info()
    }
    fn health_check(&self) -> AssetGenHealth {
        self.png.health_check()
    }
    fn generate_image(
        &self,
        req: &GenerateImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        let mut response = self.png.generate_image(req)?;
        add_records(&mut response.artifacts);
        (self.on_response)(&mut response.artifacts);
        Ok(response)
    }
    fn edit_image(&self, req: &EditImageRequest) -> Result<AssetGenResponse, AssetGenError> {
        self.png.edit_image(req)
    }
    fn image_to_3d(&self, req: &ImageTo3dRequest) -> Result<AssetGenResponse, AssetGenError> {
        self.png.image_to_3d(req)
    }
    fn remove_bg(&self, req: &RemoveBgRequest) -> Result<AssetGenResponse, AssetGenError> {
        self.png.remove_bg(req)
    }
    fn job_status(&self, id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        let mut status = self.png.job_status(id)?;
        if !status.artifacts.is_empty() {
            add_records(&mut status.artifacts);
        }
        Ok(status)
    }
    fn cancel_job(&self, id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        self.png.cancel_job(id)
    }
}

fn client(
    root: &Path,
    on_response: impl Fn(&mut [AssetGenArtifact]) + Send + Sync + 'static,
) -> Client {
    let mut client = Client::ready(BrepBackend::Faceted, Some(root.to_path_buf()));
    let local = LocalSet {
        png: DeterministicMockProvider::default(),
        on_response,
    };
    let registry = client.server.asset_gen_registry_mut();
    let id = local.info().id;
    registry.register(Box::new(local));
    registry.set_active(id).unwrap();
    client
}

fn args() -> JsonValue {
    json_obj(vec![("prompt", s("cover")), ("save_rel_path", s(BASE))])
}

fn write_error(c: &mut Client) -> String {
    let rev = c.server.session().rev();
    let (body, failed) = c.tool(TOOL_GENERATE_IMAGE, args());
    assert!(failed, "{}", text(&body));
    assert_eq!(body.get("ok"), Some(&JsonValue::Bool(false)));
    assert_eq!(
        get(&body, &["error", "code"]).as_str(),
        Some("write_failed")
    );
    assert_eq!(get(&body, &["error", "kind"]).as_str(), Some("io_error"));
    assert!(body.get("saved_paths").is_none());
    assert!(body.get("artifacts").is_none());
    assert_eq!(c.server.session().rev(), rev);
    get(&body, &["error", "message"])
        .as_str()
        .unwrap()
        .to_owned()
}

fn publish(c: &mut Client, out: &Path) {
    let root = out.canonical().unwrap();
    let rev = c.server.session().rev();
    let (result, failed) = c.tool(
        TOOL_ASSET_GEN,
        json_obj(vec![
            ("op", s("generate_image")),
            ("prompt", s("cover")),
            ("save_rel_path", s(BASE)),
        ]),
    );
    assert!(!failed, "{}", text(&result));
    assert_eq!(result.get("ok"), Some(&JsonValue::Bool(true)));
    let saved = get(&result, &["saved_paths"]).as_array().unwrap();
    let items = get(&result, &["artifacts"]).as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(saved.len(), items.len());
    for (index, name) in [BASE, FIRST, LAST].into_iter().enumerate() {
        let artifact = &items[index];
        assert_eq!(get(artifact, &["saved_rel_path"]).as_str(), Some(name));
        assert_eq!(get(artifact, &["saved_path"]), &saved[index]);
        let path = PathBuf::from(saved[index].as_str().unwrap());
        assert_eq!(path, root.join(name));
        let bytes = fs::read(path).unwrap();
        assert_eq!(
            get(artifact, &["sha256_hex"]),
            &s(&foundation::sha256::sha256_hex(&bytes))
        );
        assert_eq!(
            get(artifact, &["byte_len"]).as_i64(),
            Some(bytes.len() as i64)
        );
        if index == 0 {
            assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        } else {
            assert_eq!(bytes, format!(r#"{{"member":{index}}}"#).as_bytes());
        }
    }
    assert_eq!(fs::read_dir(root.join("set")).unwrap().count(), 3);
    assert_eq!(c.server.session().rev(), rev);
}

#[test]
fn invalid_second_derived_destination_does_not_replace_or_create_earlier_members() {
    for existing in [true, false] {
        let site = Site::new();
        let root = &site.0;
        let last = root.join(LAST);
        fs::create_dir_all(&last).unwrap();
        fs::write(last.join("other"), b"unrelated").unwrap();
        if existing {
            fs::write(root.join(BASE), b"old cover").unwrap();
            fs::write(root.join(FIRST), b"old metadata").unwrap();
        }
        let mut c = client(root, |_| {});
        let (diff, failed) = c.eval("piece = box(2,3,4)");
        assert!(!failed, "{}", text(&diff));
        let rev = c.server.session().rev();
        assert_eq!(
            c.tool_rpc_error(TOOL_GENERATE_IMAGE, args()),
            (INVALID_PARAMS, "invalid_params".into())
        );
        assert_eq!(c.server.session().rev(), rev);
        assert_eq!(fs::read(last.join("other")).unwrap(), b"unrelated");
        if existing {
            assert_eq!(fs::read(root.join(BASE)).unwrap(), b"old cover");
            assert_eq!(fs::read(root.join(FIRST)).unwrap(), b"old metadata");
        } else {
            assert!(!root.join(BASE).exists());
            assert!(!root.join(FIRST).exists());
        }
        assert_eq!(
            fs::read_dir(root.join("set")).unwrap().count(),
            if existing { 3 } else { 1 }
        );
        fs::remove_dir_all(last).unwrap();
        publish(&mut c, root);
    }
}

#[test]
fn invalid_final_extension_leaves_no_new_parent_or_partial_files() {
    let site = Site::new();
    let mut c = client(&site.0, |set| set[2].filename = "bad.json\0file".into());
    assert_eq!(
        c.tool_rpc_error(TOOL_GENERATE_IMAGE, args()),
        (INVALID_PARAMS, "invalid_params".into())
    );
    assert_eq!(fs::read_dir(&site.0).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn a_final_symlink_preserves_both_the_old_set_and_the_unrelated_target() {
    let site = Site::new();
    let root = &site.0;
    site.old();
    let last = root.join(LAST);
    let original = root.join("independent");
    fs::rename(&last, &original).unwrap();
    std::os::unix::fs::symlink(&original, &last).unwrap();
    let mut c = client(root, |_| {});
    assert_eq!(
        c.tool_rpc_error(TOOL_GENERATE_IMAGE, args()),
        (INVALID_PARAMS, "invalid_params".into())
    );
    assert_eq!(fs::read_link(&last).unwrap(), original);
    site.unchanged();
}

#[test]
fn a_read_only_final_member_blocks_replacement_and_allows_a_later_retry() {
    let site = Site::new();
    site.old();
    let last = site.0.join(LAST);
    let old = fs::metadata(&last).unwrap().permissions();
    let mut locked = old.clone();
    locked.set_readonly(true);
    fs::set_permissions(&last, locked).unwrap();
    let mut c = client(&site.0, |_| {});
    let detail = write_error(&mut c);
    fs::set_permissions(&last, old).unwrap();
    assert!(detail.contains("cover_2.json"), "{detail}");
    site.unchanged();
    publish(&mut c, &site.0);
}

#[test]
fn a_replaced_parent_during_generation_is_not_a_new_grant() {
    let site = Site::new();
    site.old();
    let folder = site.0.join("set");
    let prior = site.0.join("prior");
    // Windows does not let a folder move while the originals in it are held.
    let refused = Arc::new(Mutex::new(None));
    let seen = refused.clone();
    let mut c = client(&site.0, move |_| {
        if cfg!(windows) {
            *seen.lock().unwrap() = Some(fs::rename(&folder, &prior).map_err(|e| e.kind()));
            return;
        }
        fs::rename(&folder, &prior).unwrap();
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("foreign"), b"keep").unwrap();
    });
    if cfg!(windows) {
        publish(&mut c, &site.0);
        assert_eq!(
            *refused.lock().unwrap(),
            Some(Err(ErrorKind::PermissionDenied))
        );
        return;
    }
    let detail = write_error(&mut c);
    assert!(detail.contains("set"), "{detail}");
    assert_eq!(fs::read_dir(site.0.join("set")).unwrap().count(), 1);
    assert_eq!(fs::read(site.0.join("set/foreign")).unwrap(), b"keep");
    fs::rename(site.0.join("set"), site.0.join("other")).unwrap();
    fs::rename(site.0.join("prior"), site.0.join("set")).unwrap();
    site.unchanged();
}

#[test]
fn a_bad_digest_on_the_last_payload_cannot_commit_earlier_files() {
    let site = Site::new();
    site.old();
    let mut c = client(&site.0, |set| set[2].bytes.push(b' '));
    let detail = write_error(&mut c);
    assert!(detail.contains("cover_2.json"), "{detail}");
    site.unchanged();
}

#[test]
fn metadata_only_then_status_never_writes_and_repeated_saves_replace_the_whole_set() {
    let site = Site::new();
    let mut c = client(&site.0, |_| {});
    let (response, failed) = c.tool(TOOL_GENERATE_IMAGE, json_obj(vec![("prompt", s("cover"))]));
    assert!(!failed, "{}", text(&response));
    assert_eq!(
        get(&response, &["saved_paths"]).as_array().unwrap().len(),
        0
    );
    let id = get(&response, &["job_id"]).clone();
    let (status, failed) = c.tool(TOOL_JOB_STATUS, json_obj(vec![("job_id", id)]));
    assert!(!failed, "{}", text(&status));
    assert_eq!(get(&status, &["artifacts"]).as_array().unwrap().len(), 3);
    assert_eq!(fs::read_dir(&site.0).unwrap().count(), 0);
    publish(&mut c, &site.0);
    fs::write(site.0.join(FIRST), b"prior").unwrap();
    publish(&mut c, &site.0);
}

#[test]
fn the_named_target_must_still_match_when_generation_returns() {
    let site = Site::new();
    site.old();
    let path = site.0.join(BASE);
    let mut c = client(&site.0, move |_| {
        fs::write(&path, b"changed by another editor").unwrap();
    });
    let detail = write_error(&mut c);
    assert!(detail.contains("cover.png"), "{detail}");
    assert_eq!(
        fs::read(site.0.join(BASE)).unwrap(),
        b"changed by another editor"
    );
    for name in [FIRST, LAST] {
        assert_eq!(
            fs::read(site.0.join(name)).unwrap(),
            format!("original {name}").as_bytes()
        );
    }
}

#[cfg(unix)]
#[test]
fn successful_replacement_keeps_each_files_access_bits() {
    use std::os::unix::fs::PermissionsExt;
    let site = Site::new();
    site.old();
    let modes = [(BASE, 0o600), (FIRST, 0o640), (LAST, 0o660)];
    for (name, bits) in modes {
        fs::set_permissions(site.0.join(name), fs::Permissions::from_mode(bits)).unwrap();
    }
    let mut c = client(&site.0, |_| {});
    publish(&mut c, &site.0);
    for (name, bits) in modes {
        assert_eq!(
            fs::metadata(site.0.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            bits,
            "{name}"
        );
    }
}
