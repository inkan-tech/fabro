//! The autonomy gate of the MCP `fabro_run_create` tool.
//!
//! External agents reach Fabro through `fabro mcp`. They may start only the
//! runs Fabro expects to finish with no human:
//!
//! 1. Deterministic shape: the admitted graph has no `human` stage.
//! 2. Measured reliability: the same workflow has at least
//!    [`MIN_FINISHED_RUNS`] finished runs, and at least [`MIN_SUCCESS_PERCENT`]
//!    percent of them succeeded. Nothing is estimated: a workflow without that
//!    history is refused (fail closed).
//!
//! A finished run is a succeeded, failed or dead run; only a run that
//! succeeded as `completed` counts as a success (a partial success does not).
//! A run failed as
//! `cancelled` is left out: a cancellation is a decision, not an outcome, and
//! the gate itself cancels the runs it refuses.
//!
//! The graph is only known once Petri admits the workflow, so every run is
//! created unstarted, checked, and then started, or cancelled and archived.
//! The gate applies to the MCP tool only; the CLI, the web UI and native
//! workers create runs without it.
//!
//! The gate is on by default. Setting [`GATE_ENV_VAR`] to `off` in the
//! environment of `fabro mcp` turns it off; any other value keeps it on.

use std::sync::Arc;

use anyhow::Context as _;
use fabro_static::EnvVars;
use fabro_tool::{self as run_tools, FabroToolBackend, ToolError, ToolResult};
use fabro_types::{
    FailureReason, Run, RunGraph, RunId, RunProjection, RunStatus, StageHandler, SuccessReason,
};
use schemars::JsonSchema;
use serde::Serialize;

/// The fewest finished runs of a workflow the gate needs to measure it.
pub(crate) const MIN_FINISHED_RUNS: usize = 10;
/// The least share of finished runs, in percent, that must have succeeded.
pub(crate) const MIN_SUCCESS_PERCENT: usize = 90;

/// The environment variable that turns the gate off when set to `off`.
pub(crate) const GATE_ENV_VAR: &str = EnvVars::FABRO_MCP_AUTONOMY_GATE;

/// Whether the gate applies, read from [`GATE_ENV_VAR`].
#[expect(
    clippy::disallowed_methods,
    reason = "The MCP server reads the documented FABRO_MCP_AUTONOMY_GATE process-env control."
)]
pub(crate) fn enabled() -> bool {
    enabled_from(std::env::var(GATE_ENV_VAR).ok().as_deref())
}

/// The gate is off only for the value `off` (any case); unset, empty or any
/// other value keeps it on (fail closed).
fn enabled_from(value: Option<&str>) -> bool {
    !value.is_some_and(|value| value.trim().eq_ignore_ascii_case("off"))
}

/// What the gate measured for one workflow.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct WorkflowHistory {
    pub(crate) succeeded: usize,
    pub(crate) failed:    usize,
}

impl WorkflowHistory {
    pub(crate) fn finished(self) -> usize {
        self.succeeded + self.failed
    }

    /// Whole percent of finished runs that succeeded, rounded down.
    pub(crate) fn success_percent(self) -> Option<usize> {
        (self.finished() > 0).then(|| self.succeeded * 100 / self.finished())
    }
}

/// Why the gate refused a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    HumanStages(Vec<String>),
    NoWorkflowIdentity,
    NotEnoughHistory(WorkflowHistory),
    LowSuccessRate(WorkflowHistory),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HumanStages(ids) => write!(
                f,
                "not deterministic: the workflow has human stages ({})",
                ids.join(", ")
            ),
            Self::NoWorkflowIdentity => f.write_str(
                "no history: the workflow has neither a slug nor a graph name to measure it by",
            ),
            Self::NotEnoughHistory(history) => write!(
                f,
                "not enough history: {} finished runs, {MIN_FINISHED_RUNS} needed",
                history.finished()
            ),
            Self::LowSuccessRate(history) => write!(
                f,
                "success rate too low: {} of {} finished runs succeeded ({}%), \
                 {MIN_SUCCESS_PERCENT}% needed",
                history.succeeded,
                history.finished(),
                history.success_percent().unwrap_or(0)
            ),
        }
    }
}

/// The ids of the graph's `human` stages, in id order.
pub(crate) fn human_stages(graph: &RunGraph) -> Vec<String> {
    graph
        .nodes
        .iter()
        .filter(|(_, node)| node.kind == StageHandler::Human)
        .map(|(id, _)| id.clone())
        .collect()
}

/// The key the gate groups runs by: the workflow slug, else the graph name.
pub(crate) fn projection_workflow_key(state: &RunProjection) -> Option<String> {
    state
        .spec
        .workflow_slug
        .clone()
        .or_else(|| state.spec.graph_name().map(ToOwned::to_owned))
}

fn run_workflow_key(run: &Run) -> Option<&str> {
    run.workflow
        .slug
        .as_deref()
        .or(run.workflow.graph_name.as_deref())
}

/// The finished runs of `key` among `runs`, leaving out the runs in
/// `exclude` and runs failed as cancelled.
pub(crate) fn workflow_history(runs: &[Run], key: &str, exclude: &[RunId]) -> WorkflowHistory {
    let mut history = WorkflowHistory::default();
    for run in runs {
        if run_workflow_key(run) != Some(key) || exclude.contains(&run.id) {
            continue;
        }
        match run.lifecycle.status {
            RunStatus::Succeeded {
                reason: SuccessReason::Completed,
            } => history.succeeded += 1,
            RunStatus::Failed {
                reason: FailureReason::Cancelled,
            } => {}
            RunStatus::Succeeded {
                reason: SuccessReason::PartialSuccess,
            }
            | RunStatus::Failed { .. }
            | RunStatus::Dead => history.failed += 1,
            _ => {}
        }
    }
    history
}

/// The gate's decision for one admitted run.
pub(crate) fn decide(
    graph: &RunGraph,
    key: Option<&str>,
    runs: &[Run],
    exclude: &[RunId],
) -> Result<WorkflowHistory, (Refusal, WorkflowHistory)> {
    let humans = human_stages(graph);
    if !humans.is_empty() {
        return Err((Refusal::HumanStages(humans), WorkflowHistory::default()));
    }
    let Some(key) = key else {
        return Err((Refusal::NoWorkflowIdentity, WorkflowHistory::default()));
    };
    let history = workflow_history(runs, key, exclude);
    if history.finished() < MIN_FINISHED_RUNS {
        return Err((Refusal::NotEnoughHistory(history), history));
    }
    if history.succeeded * 100 < history.finished() * MIN_SUCCESS_PERCENT {
        return Err((Refusal::LowSuccessRate(history), history));
    }
    Ok(history)
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct GatedRunsResult {
    pub(crate) runs: Vec<GatedRunResult>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct GatedRunResult {
    pub(crate) run_id:          String,
    pub(crate) workflow:        Option<String>,
    pub(crate) accepted:        bool,
    /// Why the gate refused the run; absent when it accepted it.
    pub(crate) refusal:         Option<String>,
    pub(crate) history:         WorkflowHistory,
    pub(crate) start_requested: bool,
    pub(crate) status:          String,
}

impl GatedRunsResult {
    pub(crate) fn any_refused(&self) -> bool {
        self.runs.iter().any(|run| !run.accepted)
    }
}

/// Create the runs unstarted, gate each one, then start the accepted runs
/// that asked to start and cancel and archive the refused ones.
pub(crate) async fn create_gated_runs(
    backend: Arc<dyn FabroToolBackend>,
    mut params: run_tools::FabroRunCreateParams,
) -> ToolResult<GatedRunsResult> {
    let start_requested: Vec<bool> = params
        .runs
        .iter()
        .map(|spec| spec.start.unwrap_or(true))
        .collect();
    for spec in &mut params.runs {
        spec.start = Some(false);
    }
    let created = run_tools::create_runs(Arc::clone(&backend), params).await?;
    let created_ids = created
        .runs
        .iter()
        .map(|run| run.run_id.parse::<RunId>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            ToolError::message(format!("the server returned a bad run id: {error}"))
        })?;
    let result = gate_created_runs(&*backend, &created_ids, &start_requested).await;
    result.map_err(|error| {
        let ids = created_ids
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        ToolError::from_anyhow(&error.context(format!(
            "the autonomy gate did not finish; inspect runs {ids} before retrying"
        )))
    })
}

async fn gate_created_runs(
    backend: &dyn FabroToolBackend,
    created_ids: &[RunId],
    start_requested: &[bool],
) -> anyhow::Result<GatedRunsResult> {
    let history_runs = backend
        .list_store_runs()
        .await
        .context("listing runs to measure workflow history failed")?;
    let mut runs = Vec::with_capacity(created_ids.len());
    for (run_id, &start) in created_ids.iter().zip(start_requested) {
        let state = backend
            .get_run_state(run_id)
            .await
            .with_context(|| format!("reading the admitted graph of run {run_id} failed"))?;
        let key = projection_workflow_key(&state);
        let decision = decide(
            &state.spec.graph,
            key.as_deref(),
            &history_runs,
            created_ids,
        );
        let gated = match decision {
            Ok(history) => {
                let summary = if start {
                    backend
                        .start_run(run_id, false)
                        .await
                        .with_context(|| format!("starting accepted run {run_id} failed"))?
                } else {
                    backend.retrieve_run(run_id).await?
                };
                GatedRunResult {
                    run_id: run_id.to_string(),
                    workflow: key,
                    accepted: true,
                    refusal: None,
                    history,
                    start_requested: start,
                    status: summary.lifecycle.status.kind().to_string(),
                }
            }
            Err((refusal, history)) => {
                backend
                    .cancel_run(run_id)
                    .await
                    .with_context(|| format!("cancelling refused run {run_id} failed"))?;
                let summary = backend
                    .archive_run(run_id)
                    .await
                    .with_context(|| format!("archiving refused run {run_id} failed"))?;
                GatedRunResult {
                    run_id: run_id.to_string(),
                    workflow: key,
                    accepted: false,
                    refusal: Some(refusal.to_string()),
                    history,
                    start_requested: start,
                    status: summary.lifecycle.status.kind().to_string(),
                }
            }
        };
        runs.push(gated);
    }
    Ok(GatedRunsResult { runs })
}

pub(crate) fn gated_runs_text(result: &GatedRunsResult) -> String {
    let mut lines = Vec::with_capacity(result.runs.len() + 1);
    lines.push(format!(
        "Autonomy gate: a run starts only if its workflow has no human stage and at least \
         {MIN_SUCCESS_PERCENT}% of its last {MIN_FINISHED_RUNS}+ finished runs succeeded."
    ));
    for run in &result.runs {
        let line = match &run.refusal {
            None => format!(
                "accepted {} ({}): {}/{} succeeded, status {}",
                run.run_id,
                run.workflow.as_deref().unwrap_or("?"),
                run.history.succeeded,
                run.history.finished(),
                run.status
            ),
            Some(refusal) => format!(
                "refused {} ({}): {refusal}; the run was cancelled and archived",
                run.run_id,
                run.workflow.as_deref().unwrap_or("?"),
            ),
        };
        lines.push(line);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use chrono::{TimeZone, Utc};
    use fabro_types::{
        RunGraphNode, RunLifecycle, RunLinks, RunOrigin, RunTimestamps, WorkflowRef, test_support,
    };

    use super::*;

    fn graph(nodes: &[(&str, StageHandler)]) -> RunGraph {
        RunGraph {
            name:  "g".to_string(),
            goal:  String::new(),
            nodes: nodes
                .iter()
                .map(|(id, kind)| {
                    ((*id).to_string(), RunGraphNode {
                        label: (*id).to_string(),
                        kind:  *kind,
                    })
                })
                .collect::<BTreeMap<_, _>>(),
            edges: Vec::new(),
        }
    }

    #[expect(
        clippy::default_trait_access,
        reason = "Run.usage is lithos_llm's Usage, which this crate does not depend on"
    )]
    fn run(slug: &str, status: RunStatus) -> Run {
        Run {
            id:               RunId::new(),
            parent_id:        None,
            children_count:   0,
            title:            "t".to_string(),
            goal:             "t".to_string(),
            workflow:         WorkflowRef {
                slug:       Some(slug.to_string()),
                name:       None,
                graph_name: None,
                node_count: 0,
                edge_count: 0,
            },
            automation:       None,
            repository:       None,
            created_by:       test_support::test_principal(),
            origin:           RunOrigin::default(),
            labels:           HashMap::new(),
            lifecycle:        RunLifecycle {
                status,
                approval: None,
                pending_control: None,
                queue_position: None,
                error: None,
                archived: false,
                archived_at: None,
            },
            sandbox:          None,
            models:           Vec::new(),
            source_directory: None,
            timestamps:       RunTimestamps {
                created_at:    Utc.with_ymd_and_hms(2026, 12, 7, 12, 0, 0).unwrap(),
                started_at:    None,
                last_event_at: None,
                completed_at:  None,
            },
            timing:           None,
            usage:            Default::default(),
            size:             fabro_types::RunSize::default(),
            ask_fabro:        fabro_types::AskFabro::default(),
            diff:             None,
            pull_request:     None,
            current_question: None,
            superseded_by:    None,
            retried_from:     None,
            links:            RunLinks { web: None },
        }
    }

    const OK: RunStatus = RunStatus::Succeeded {
        reason: SuccessReason::Completed,
    };
    const KO: RunStatus = RunStatus::Failed {
        reason: FailureReason::WorkflowError,
    };
    const CANCELLED: RunStatus = RunStatus::Failed {
        reason: FailureReason::Cancelled,
    };

    fn runs(slug: &str, succeeded: usize, failed: usize) -> Vec<Run> {
        let mut out: Vec<Run> = (0..succeeded).map(|_| run(slug, OK)).collect();
        out.extend((0..failed).map(|_| run(slug, KO)));
        out
    }

    fn plain() -> RunGraph {
        graph(&[
            ("start", StageHandler::Start),
            ("work", StageHandler::Agent),
            ("check", StageHandler::Command),
            ("exit", StageHandler::Exit),
        ])
    }

    #[test]
    fn gate_is_off_only_for_the_value_off() {
        assert!(enabled_from(None));
        assert!(enabled_from(Some("")));
        assert!(enabled_from(Some("on")));
        assert!(enabled_from(Some("false")));
        assert!(!enabled_from(Some("off")));
        assert!(!enabled_from(Some(" OFF ")));
    }

    #[test]
    fn refuses_a_graph_with_a_human_stage_whatever_the_history() {
        let g = graph(&[
            ("start", StageHandler::Start),
            ("review", StageHandler::Human),
            ("exit", StageHandler::Exit),
        ]);
        let (refusal, _) = decide(&g, Some("w"), &runs("w", 50, 0), &[]).unwrap_err();
        assert_eq!(refusal, Refusal::HumanStages(vec!["review".to_string()]));
    }

    #[test]
    fn refuses_a_workflow_with_too_few_finished_runs() {
        let (refusal, history) = decide(&plain(), Some("w"), &runs("w", 9, 0), &[]).unwrap_err();
        assert!(matches!(refusal, Refusal::NotEnoughHistory(_)));
        assert_eq!(history.finished(), 9);
    }

    #[test]
    fn accepts_exactly_ninety_percent_and_refuses_below() {
        assert!(decide(&plain(), Some("w"), &runs("w", 9, 1), &[]).is_ok());
        let (refusal, _) = decide(&plain(), Some("w"), &runs("w", 17, 3), &[]).unwrap_err();
        assert!(matches!(refusal, Refusal::LowSuccessRate(_)));
    }

    #[test]
    fn history_ignores_other_workflows_cancellations_unfinished_and_excluded_runs() {
        let mut all = runs("w", 10, 0);
        all.extend(runs("other", 0, 30));
        all.push(run("w", CANCELLED));
        all.push(run("w", RunStatus::Running));
        all.push(run("w", RunStatus::Dead));
        all.push(run("w", RunStatus::Succeeded {
            reason: SuccessReason::PartialSuccess,
        }));
        let excluded = run("w", KO);
        let exclude = vec![excluded.id];
        all.push(excluded);
        let history = workflow_history(&all, "w", &exclude);
        assert_eq!(history, WorkflowHistory {
            succeeded: 10,
            failed:    2,
        });
    }

    #[test]
    fn refuses_a_run_without_workflow_identity() {
        let (refusal, _) = decide(&plain(), None, &runs("w", 20, 0), &[]).unwrap_err();
        assert_eq!(refusal, Refusal::NoWorkflowIdentity);
    }

    mod flow {
        use std::sync::Mutex;

        use async_trait::async_trait;
        use fabro_api::types;
        use fabro_types::{RunIntent, RunStreamItem};

        use super::*;

        /// A backend whose runs get, in creation order, the graphs it holds.
        struct FakeBackend {
            graphs:  Mutex<Vec<RunGraph>>,
            history: Vec<Run>,
            created: Mutex<Vec<(RunId, RunGraph)>>,
            calls:   Mutex<Vec<String>>,
        }

        impl FakeBackend {
            fn new(graphs: Vec<RunGraph>, history: Vec<Run>) -> Self {
                Self {
                    graphs: Mutex::new(graphs),
                    history,
                    created: Mutex::new(Vec::new()),
                    calls: Mutex::new(Vec::new()),
                }
            }

            fn record(&self, call: &str, run_id: &RunId) -> Run {
                self.calls.lock().unwrap().push(format!("{call} {run_id}"));
                let mut summary = run("w", RunStatus::Submitted);
                summary.id = *run_id;
                summary
            }
        }

        #[async_trait]
        impl FabroToolBackend for FakeBackend {
            async fn create_run_from_intent(&self, _intent: RunIntent) -> anyhow::Result<RunId> {
                let run_id = RunId::new();
                let graph = self.graphs.lock().unwrap().remove(0);
                self.created.lock().unwrap().push((run_id, graph));
                Ok(run_id)
            }
            async fn resolve_run(&self, _selector: &str) -> anyhow::Result<Run> {
                anyhow::bail!("not used")
            }
            async fn retrieve_run(&self, run_id: &RunId) -> anyhow::Result<Run> {
                let mut summary = run("w", RunStatus::Submitted);
                summary.id = *run_id;
                Ok(summary)
            }
            async fn start_run(&self, run_id: &RunId, _resume: bool) -> anyhow::Result<Run> {
                Ok(self.record("start", run_id))
            }
            async fn approve_run(&self, _run_id: &RunId) -> anyhow::Result<Run> {
                anyhow::bail!("not used")
            }
            async fn deny_run(
                &self,
                _run_id: &RunId,
                _reason: Option<String>,
            ) -> anyhow::Result<Run> {
                anyhow::bail!("not used")
            }
            async fn cancel_run(&self, run_id: &RunId) -> anyhow::Result<Run> {
                Ok(self.record("cancel", run_id))
            }
            async fn interrupt_run(&self, _run_id: &RunId) -> anyhow::Result<()> {
                anyhow::bail!("not used")
            }
            async fn steer_run(
                &self,
                _run_id: &RunId,
                _text: String,
                _interrupt: bool,
            ) -> anyhow::Result<()> {
                anyhow::bail!("not used")
            }
            async fn archive_run(&self, run_id: &RunId) -> anyhow::Result<Run> {
                Ok(self.record("archive", run_id))
            }
            async fn unarchive_run(&self, _run_id: &RunId) -> anyhow::Result<Run> {
                anyhow::bail!("not used")
            }
            async fn list_store_runs(&self) -> anyhow::Result<Vec<Run>> {
                Ok(self.history.clone())
            }
            async fn list_store_runs_by_parent(
                &self,
                _parent_id: RunId,
            ) -> anyhow::Result<Vec<Run>> {
                anyhow::bail!("not used")
            }
            async fn link_run_parent(
                &self,
                _child_id: &RunId,
                _parent_id: &RunId,
            ) -> anyhow::Result<Run> {
                anyhow::bail!("not used")
            }
            async fn unlink_run_parent(&self, _child_id: &RunId) -> anyhow::Result<Run> {
                anyhow::bail!("not used")
            }
            async fn get_run_state(&self, run_id: &RunId) -> anyhow::Result<RunProjection> {
                let created = self.created.lock().unwrap();
                let (_, graph) = created.iter().find(|(id, _)| id == run_id).unwrap();
                let mut spec = test_support::test_run_spec();
                spec.run_id = *run_id;
                spec.graph = graph.clone();
                spec.workflow_slug = Some("w".to_string());
                Ok(RunProjection::new(String::new(), spec, Utc::now()))
            }
            async fn list_run_stream(
                &self,
                _run_id: &RunId,
                _after: u64,
                _limit: Option<usize>,
            ) -> anyhow::Result<Vec<RunStreamItem>> {
                anyhow::bail!("not used")
            }
            async fn list_run_questions(
                &self,
                _run_id: &RunId,
            ) -> anyhow::Result<Vec<types::ApiQuestion>> {
                anyhow::bail!("not used")
            }
            async fn submit_run_answer(
                &self,
                _run_id: &RunId,
                _question_id: &str,
                _body: types::SubmitAnswerRequest,
            ) -> anyhow::Result<()> {
                anyhow::bail!("not used")
            }
        }

        fn params(count: usize) -> run_tools::FabroRunCreateParams {
            let spec = serde_json::json!({
                "workflow_version_id": fabro_types::WorkflowVersionId::from(
                    fabro_types::BlobHash::new(b"workflow")
                ),
                "target": {"kind": "none"},
            });
            run_tools::FabroRunCreateParams {
                runs: (0..count)
                    .map(|_| serde_json::from_value(spec.clone()).unwrap())
                    .collect(),
            }
        }

        #[tokio::test]
        async fn starts_accepted_runs_and_cancels_and_archives_refused_ones() {
            let human = graph(&[("start", StageHandler::Start), ("ok", StageHandler::Human)]);
            let backend = Arc::new(FakeBackend::new(vec![plain(), human], runs("w", 10, 0)));
            let result = create_gated_runs(backend.clone(), params(2)).await.unwrap();

            let ids: Vec<RunId> = result
                .runs
                .iter()
                .map(|run| run.run_id.parse().unwrap())
                .collect();
            assert!(result.runs[0].accepted);
            assert!(!result.runs[1].accepted);
            assert!(result.any_refused());
            assert_eq!(*backend.calls.lock().unwrap(), vec![
                format!("start {}", ids[0]),
                format!("cancel {}", ids[1]),
                format!("archive {}", ids[1]),
            ]);
        }

        #[tokio::test]
        async fn refuses_every_run_of_a_workflow_without_history() {
            let backend = Arc::new(FakeBackend::new(vec![plain()], Vec::new()));
            let result = create_gated_runs(backend.clone(), params(1)).await.unwrap();

            assert!(!result.runs[0].accepted);
            let text = gated_runs_text(&result);
            assert!(
                text.contains("not enough history: 0 finished runs, 10 needed"),
                "{text}"
            );
            assert!(
                !backend
                    .calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|call| call.starts_with("start")),
                "a refused run must never start"
            );
        }
    }
}
