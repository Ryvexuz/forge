//! Resolve a manifest once before authorization, then execute the planned steps.

use std::collections::BTreeMap;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use agent_api::workflow_manifest::WorkflowManifest;
use agent_api::workflow_runner::{FailurePolicy, StepExecutionOutput, StepStatus, WorkflowRunner};

use super::{
    Step, StudioError, StudioPlan, StudioTools, VerbArea, VerbSpec, Work, cost, denied, invalid,
    message, registered,
};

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
        usable: &dyn Fn(&VerbSpec) -> bool,
    ) -> (usize, Result<JsonValue, StudioError>) {
        let mut charged = 0;
        let journal = WorkflowRunner::new()
            .with_failure_policy(FailurePolicy::StopOnFirstFailure)
            .execute_with(manifest, None, |item| {
                let step = steps.get(&item.id).ok_or("step was not planned")?;
                self.prepare(step).map_err(message)?;
                charged += cost(step.spec);
                let out = self.run_line(step, usable).map_err(message)?;
                let db = &self.app().workspace.context.doc.db;
                if let Some(uri) = item.produces.iter().find(|u| db.get_by_uri(u).is_none()) {
                    return Err(format!("did not produce '{uri}'"));
                }
                let replies: Vec<&str> = out.queries.iter().map(|(_, r)| r.as_str()).collect();
                Ok(StepExecutionOutput::new(replies.join(" ")))
            });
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
                "workflow '{}' stopped at step '{}' after {ran} of {} steps: {}",
                manifest.name,
                failed.id,
                journal.steps.len(),
                failed.summary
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
}
