//! Resolve a manifest once before authorization, then execute the planned steps.

use std::collections::BTreeMap;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use agent_api::workflow_manifest::{WorkflowManifest, WorkflowStep};
use agent_api::workflow_runner::{FailurePolicy, StepExecutionOutput, StepStatus, WorkflowRunner};
use asset_db::{AssetDb, AssetRecord};

use super::{
    Step, StudioError, StudioPlan, StudioTools, VerbArea, VerbSpec, Work, cost, denied, invalid,
    message, registered,
};

/// An observation describes the database at the two ends of this step.
/// Presence can satisfy a manifest even when the handler never wrote the URI.
/// These observations say nothing about file contents or external effects.
#[derive(Debug, PartialEq, Eq)]
enum Observation {
    New,
    Changed,
    Unchanged,
    Missing,
    Removed,
}

impl Observation {
    fn between(before: Option<&AssetRecord>, after: Option<&AssetRecord>) -> Self {
        match (before, after) {
            (None, Some(_)) => Self::New,
            (Some(a), Some(b)) if a == b => Self::Unchanged,
            (Some(_), Some(_)) => Self::Changed,
            (Some(_), None) => Self::Removed,
            (None, None) => Self::Missing,
        }
    }
}

/// Per-run companion to the runner's journal. The manifest supplies the order
/// of declared URIs and the runner retains the bounded replies and errors.
/// Preparation can fail before dispatch. An error after dispatch can leave
/// edits in place and still incurs the normal command cost.
struct Attempt {
    id: String,
    canonical: &'static str,
    dispatched: bool,
    charged: usize,
    outputs: Vec<Observation>,
}

impl Attempt {
    fn new(item: &WorkflowStep, step: &Step) -> Self {
        Self {
            id: item.id.clone(),
            canonical: step.spec.name,
            dispatched: false,
            charged: 0,
            outputs: Vec::new(),
        }
    }

    fn observe(
        &mut self,
        db: Option<&AssetDb>,
        item: &WorkflowStep,
        before: &[Option<AssetRecord>],
    ) {
        self.outputs = item
            .produces
            .iter()
            .zip(before)
            .map(|(uri, prior)| {
                Observation::between(prior.as_ref(), db.and_then(|db| db.get_by_uri(uri)))
            })
            .collect();
    }

    fn first_absent<'a>(&self, item: &'a WorkflowStep) -> Option<&'a str> {
        item.produces
            .iter()
            .zip(&self.outputs)
            .find_map(|(uri, change)| {
                matches!(change, Observation::Missing | Observation::Removed)
                    .then_some(uri.as_str())
            })
    }
}

#[derive(Default)]
struct Attempts(Vec<Attempt>);

impl Attempts {
    fn charged(&self) -> usize {
        self.0.iter().map(|a| a.charged).sum()
    }

    fn diagnostic(&self, failed_id: &str) -> String {
        let mut new = 0;
        let mut changed = 0;
        let mut unchanged = 0;
        let mut missing = 0;
        let mut removed = 0;
        for output in self.0.iter().flat_map(|a| &a.outputs) {
            match output {
                Observation::New => new += 1,
                Observation::Changed => changed += 1,
                Observation::Unchanged => unchanged += 1,
                Observation::Missing => missing += 1,
                Observation::Removed => removed += 1,
            }
        }
        let verb = self
            .0
            .iter()
            .find(|a| a.id == failed_id)
            .map_or("", |a| a.canonical);
        let ran = self.0.iter().filter(|a| a.dispatched).count();
        format!(
            "verb={verb} attempted={} ran={ran} charged={}. Declared database records across attempts had new={new} changed={changed} unchanged={unchanged} missing={missing} removed={removed}. Check current state before retrying.",
            self.0.len(),
            self.charged()
        )
    }
}

impl StudioTools {
    pub(super) fn plan_workflow(&self, step: &Step) -> Result<StudioPlan, StudioError> {
        let [path] = &step.paths[..] else {
            return Err(invalid(format!("usage: {}", step.spec.usage)));
        };
        let manifest =
            WorkflowManifest::from_path(path).map_err(|e| invalid(format!("workflow: {e}")))?;
        let mut steps = BTreeMap::new();
        for item in &manifest.steps {
            let in_step = |e| match e {
                StudioError::Invalid(m) => invalid(format!("workflow step '{}': {m}", item.id)),
                StudioError::Denied(m) => denied(format!("workflow step '{}': {m}", item.id)),
                failed @ StudioError::Failed(_) => failed,
            };
            let spec = registered(&item.verb).map_err(in_step)?;
            if spec.area == VerbArea::Workflow {
                return Err(in_step(invalid(format!("may not nest {}", spec.name))));
            }
            let step = self.step(spec, item.args.clone()).map_err(in_step)?;
            steps.insert(item.id.clone(), step);
        }
        Ok(StudioPlan(Work::Workflow { manifest, steps }))
    }

    pub(super) fn run_workflow(
        &mut self,
        manifest: &WorkflowManifest,
        steps: &BTreeMap<String, Step>,
        usable: &dyn Fn(&VerbSpec, usize) -> bool,
    ) -> (usize, Result<JsonValue, StudioError>) {
        let mut attempts = Attempts::default();
        let journal = WorkflowRunner::new()
            .with_failure_policy(FailurePolicy::StopOnFirstFailure)
            .execute_with(manifest, None, |item| {
                let step = steps.get(&item.id).ok_or("step was not planned")?;
                let mut attempt = Attempt::new(item, step);
                let spent = if step.spec.name == "help" {
                    attempts.charged()
                } else {
                    0
                };
                let result =
                    self.attempt_step(item, step, &|spec| usable(spec, spent), &mut attempt);
                attempts.0.push(attempt);
                result
            });
        if attempts
            .0
            .iter()
            .any(|a| a.dispatched && a.canonical != "help")
        {
            self.record_unsaved();
        }
        let charged = attempts.charged();
        let journal = match journal {
            Ok(journal) => journal,
            Err(e) => return (charged, Err(StudioError::Failed(format!("workflow: {e}")))),
        };
        let ran = journal.count(StepStatus::Succeeded);
        if let Some(failed) = journal
            .steps
            .iter()
            .find(|step| step.status == StepStatus::Failed)
        {
            let error = format!(
                "workflow '{}' stopped at step '{}' after {ran} of {} steps: {}. {}",
                manifest.name,
                failed.id,
                journal.steps.len(),
                failed.summary,
                attempts.diagnostic(&failed.id)
            );
            return (charged, Err(StudioError::Failed(error)));
        }
        let steps = journal
            .steps
            .iter()
            .map(|step| {
                json_obj(vec![
                    ("id", JsonValue::String(step.id.clone())),
                    ("verb", JsonValue::String(step.verb.clone())),
                    ("reply", JsonValue::String(step.summary.clone())),
                ])
            })
            .collect();
        let mut report = vec![
            ("name", JsonValue::String(manifest.name.clone())),
            (
                "manifest_sha256",
                JsonValue::String(journal.manifest_sha256.clone()),
            ),
            ("steps", JsonValue::Array(steps)),
        ];
        report.extend(self.project_report());
        (charged, Ok(json_obj(report)))
    }

    fn attempt_step(
        &mut self,
        item: &WorkflowStep,
        step: &Step,
        usable: &dyn Fn(&VerbSpec) -> bool,
        attempt: &mut Attempt,
    ) -> Result<StepExecutionOutput, String> {
        self.prepare(step).map_err(message)?;
        // Cloning a record shares its payload. Release these references at the
        // end of this step instead of retaining every input for the whole run.
        let before: Vec<_> = item
            .produces
            .iter()
            .map(|uri| {
                self.app
                    .as_ref()?
                    .workspace
                    .context
                    .doc
                    .db
                    .get_by_uri(uri)
                    .cloned()
            })
            .collect();
        attempt.dispatched = true;
        attempt.charged = cost(step.spec);
        let result = self.run_line(step, usable);
        if !item.produces.is_empty() {
            let db = self.app.as_ref().map(|app| &app.workspace.context.doc.db);
            attempt.observe(db, item, &before);
        }
        let out = result.map_err(message)?;
        if let Some(uri) = attempt.first_absent(item) {
            return Err(format!("did not produce '{uri}'"));
        }
        let replies: Vec<&str> = out.queries.iter().map(|(_, r)| r.as_str()).collect();
        Ok(StepExecutionOutput::new(replies.join(" ")))
    }
}
