//! Local commands for the editable Model panel. The host grants authority and
//! controls cancellation. No request carries a grant, file path or script.
use crate::DesktopStudioApp;
use agent_api::PermissionScope;
use foundation::json::{JsonOptions, JsonValue as Json, parse_json_with_options};
use std::sync::atomic::{AtomicBool, Ordering};

pub const MAX_COMMANDS: usize = 128;
pub const MAX_REQUEST_BYTES: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ModelAction {
    Create,
    Query,
    SetWidth(f64),
    SetFloors(u32),
    Subdivide(u32),
    Undo,
    Redo,
}

impl ModelAction {
    pub fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Query => "query",
            Self::SetWidth(_) => "set_width",
            Self::SetFloors(_) => "set_floors",
            Self::Subdivide(_) => "subdivide",
            Self::Undo => "undo",
            Self::Redo => "redo",
        }
    }

    // Format only validated scalars and fixed command names. The shared
    // editor enforces generator, topology and replay limits on the candidate.
    fn command(self) -> Result<String, ModelAgentError> {
        match self {
            Self::Create => Ok("model_new".into()),
            Self::Query => Ok("query model".into()),
            Self::SetWidth(width) if width.is_finite() && width > 0. => {
                Ok(format!("model_set width {width}"))
            }
            Self::SetFloors(floors) if floors > 0 => Ok(format!("model_set floors {floors}")),
            Self::Subdivide(levels) if levels > 0 => Ok(format!("model_subdivide {levels}")),
            Self::Undo => Ok("model_undo".into()),
            Self::Redo => Ok("model_redo".into()),
            _ => Err(invalid(format!(
                "{} needs a positive finite value",
                self.name()
            ))),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelRequest {
    pub request_id: String,
    pub action: ModelAction,
    /// Required for edits, undo and redo. Obtain it from a successful query.
    pub expected_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelReceipt {
    pub request_id: String,
    pub action: &'static str,
    pub prior_sha256: Option<String>,
    /// SHA-256 of the exact editable model file, including undo and redo.
    pub sha256: String,
    pub triangles: usize,
    pub undo: usize,
    pub redo: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ModelAgentError {
    Invalid(String),
    Denied,
    BudgetExceeded,
    Cancelled,
    Stale,
    Editor(String),
}

impl std::fmt::Display for ModelAgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::Editor(message) => f.write_str(message),
            Self::Denied => f.write_str("model action denied by host scope"),
            Self::BudgetExceeded => f.write_str("model command budget exhausted"),
            Self::Cancelled => f.write_str("model command cancelled"),
            Self::Stale => f.write_str("expected_sha256 does not match the current editable model"),
        }
    }
}
impl std::error::Error for ModelAgentError {}

fn invalid(detail: impl Into<String>) -> ModelAgentError {
    ModelAgentError::Invalid(detail.into())
}

impl ModelRequest {
    pub fn from_json(input: &str) -> Result<Self, ModelAgentError> {
        let options = JsonOptions {
            overflow_int_to_float: false,
            ..JsonOptions::strict(MAX_REQUEST_BYTES, 2)
        };
        let value = parse_json_with_options(input, options).map_err(|e| invalid(e.to_string()))?;
        let fields = value
            .as_object()
            .ok_or_else(|| invalid("expected request object"))?;
        if fields.get("version").and_then(Json::as_i64) != Some(1) {
            return Err(invalid("expected version 1"));
        }
        let text = |k| {
            fields
                .get(k)
                .and_then(Json::as_str)
                .ok_or_else(|| invalid(format!("expected string {k}")))
        };
        let integer = |k| {
            fields
                .get(k)
                .and_then(Json::as_u32)
                .ok_or_else(|| invalid(format!("expected unsigned integer {k}")))
        };
        let (action, arg) = match text("action")? {
            "create" => (ModelAction::Create, None),
            "query" => (ModelAction::Query, None),
            "set_width" => (
                ModelAction::SetWidth(
                    fields
                        .get("width")
                        .and_then(Json::as_f64)
                        .ok_or_else(|| invalid("expected number width"))?,
                ),
                Some("width"),
            ),
            "set_floors" => (ModelAction::SetFloors(integer("floors")?), Some("floors")),
            "subdivide" => (ModelAction::Subdivide(integer("levels")?), Some("levels")),
            "undo" => (ModelAction::Undo, None),
            "redo" => (ModelAction::Redo, None),
            _ => return Err(invalid("unknown model action")),
        };
        for k in fields.keys() {
            if !matches!(
                k.as_str(),
                "version" | "request_id" | "action" | "expected_sha256"
            ) && Some(k.as_str()) != arg
            {
                return Err(invalid(format!("unknown field {k}")));
            }
        }
        let expected_sha256 = if fields.contains_key("expected_sha256") {
            Some(text("expected_sha256")?.to_owned())
        } else {
            None
        };
        let req = Self {
            request_id: text("request_id")?.to_owned(),
            action,
            expected_sha256,
        };
        req.validate()?;
        Ok(req)
    }

    fn validate(&self) -> Result<(), ModelAgentError> {
        if self.request_id.len() > 64
            || self.request_id.trim().is_empty()
            || self.request_id.chars().any(char::is_control)
        {
            return Err(invalid(
                "request_id must be 1–64 bytes without control characters",
            ));
        }
        match (&self.action, self.expected_sha256.as_deref()) {
            (ModelAction::Create | ModelAction::Query, None) => Ok(()),
            (ModelAction::Create | ModelAction::Query, Some(_)) => {
                Err(invalid("unexpected expected_sha256"))
            }
            (_, Some(hex))
                if hex.len() == 64
                    && hex
                        .bytes()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) =>
            {
                Ok(())
            }
            _ => Err(invalid(
                "expected_sha256 must be 64 lowercase hexadecimal digits",
            )),
        }
    }
}

/// One locally authorized session. Keep this handle on the host side and
/// pass requests through it. Queries also consume the bounded command budget.
pub struct ModelAgent {
    scope: PermissionScope,
    remaining: usize,
}

impl ModelAgent {
    pub fn new(scope: PermissionScope, max_commands: usize) -> Self {
        Self {
            scope,
            remaining: max_commands.min(MAX_COMMANDS),
        }
    }

    pub fn execute_json(
        &mut self,
        app: &mut DesktopStudioApp,
        input: &str,
        cancelled: &AtomicBool,
    ) -> Result<ModelReceipt, ModelAgentError> {
        self.execute(app, ModelRequest::from_json(input)?, cancelled)
    }

    pub fn execute(
        &mut self,
        app: &mut DesktopStudioApp,
        request: ModelRequest,
        cancelled: &AtomicBool,
    ) -> Result<ModelReceipt, ModelAgentError> {
        self.run(app, request, || cancelled.load(Ordering::Acquire))
    }

    fn run(
        &mut self,
        app: &mut DesktopStudioApp,
        request: ModelRequest,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<ModelReceipt, ModelAgentError> {
        request.validate()?;
        let action = request.action;
        if self.scope != PermissionScope::SceneMutate
            && !(self.scope == PermissionScope::ReadOnly && action == ModelAction::Query)
        {
            return Err(ModelAgentError::Denied);
        }
        if cancelled() {
            return Err(ModelAgentError::Cancelled);
        }
        let line = action.command()?;
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or(ModelAgentError::BudgetExceeded)?;
        let digest = |model: &sculpt_model::model_scene::ModelScene| {
            asset_db::sha256_hex(model.serialize().as_bytes())
        };
        let prior = app.model.as_ref().map(digest);
        if action == ModelAction::Create && prior.is_some() {
            return Err(invalid("create requires an empty model slot"));
        }
        if request.expected_sha256.is_some() && request.expected_sha256 != prior {
            return Err(ModelAgentError::Stale);
        }
        let mut aborted = false;
        let result = app.model_command_checked(&line, || {
            aborted = cancelled();
            if aborted {
                Err("cancelled".into())
            } else {
                Ok(())
            }
        });
        if aborted {
            return Err(ModelAgentError::Cancelled);
        }
        result.map_err(ModelAgentError::Editor)?;
        let model = app
            .model
            .as_ref()
            .expect("a successful model command has a model");
        let (undo, redo) = model.history();
        Ok(ModelReceipt {
            request_id: request.request_id,
            action: action.name(),
            prior_sha256: prior,
            sha256: digest(model),
            triangles: model.file().scene.meshes[0].indices.len() / 3,
            undo: undo.len(),
            redo: redo.len(),
        })
    }
}

#[test]
fn model_agent_cancels_after_build_before_install() {
    let mut app = DesktopStudioApp::new();
    let mut agent = ModelAgent::new(PermissionScope::SceneMutate, 2);
    let req = ModelRequest {
        request_id: "stop".into(),
        action: ModelAction::Create,
        expected_sha256: None,
    };
    let before = (
        app.camera_zoom,
        app.dag().source_tri_count,
        app.mode_status.clone(),
    );
    let mut calls = 0;
    assert_eq!(
        agent.run(&mut app, req, || {
            calls += 1;
            calls == 2
        }),
        Err(ModelAgentError::Cancelled)
    );
    assert_eq!(calls, 2);
    assert!(app.model.is_none() && !app.model_visible);
    assert_eq!(
        (
            app.camera_zoom,
            app.dag().source_tri_count,
            app.mode_status.clone()
        ),
        before
    );
}
