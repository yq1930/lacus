//! Best-of-N Multi-Worktree Candidate Evaluator & Selector (`evaluate_candidates`):
//! Enables parallel isolated worktree problem-solving (via `agent` with
//! `isolation: "worktree"`) followed by objective parallel verification,
//! diff comparison, optional heterogeneous Critic judging, and safe winner
//! merge + loser cleanup.
use super::{
    ActiveBoostModel, clip_chars, configured, critic_tools::filter_sensitive_diff_hunks,
    is_zero_test_false_pass, resolve_critic_model,
};
use crate::{git_workspace, provider::ProviderService, settings::SettingsService};
use futures_util::future::join_all;
use lacus_agent_capabilities::{
    host::{AuxiliaryModelHost, HostFuture, ToolExecutionContext},
    host_platform::HostPlatform,
    tool_registry::{ToolContribution, ToolHandler},
};
use lacus_agent_types::{
    ContentBlock, ModelId, ToolCall, ToolContent, ToolDefinition, ToolResult, ToolSource,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

pub(super) const TOOL_NAME: &str = "evaluate_candidates";
const GIT_TIMEOUT: Duration = Duration::from_secs(20);
const WORKTREE_REMOVE_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_VERIFY_TIMEOUT_SECS: u64 = 120;
const MAX_VERIFY_TIMEOUT_SECS: u64 = 300;
const MAX_CANDIDATE_DIFF_CHARS: usize = 12_000;
const MAX_VERIFY_OUTPUT_CHARS: usize = 4_000;
const JUDGE_TIMEOUT: Duration = Duration::from_secs(90);

const DESCRIPTION: &str = "Compare, objectively verify in parallel, and apply the winning solution from 2–4 isolated Git worktree candidates created via `agent` with `isolation: \"worktree\"`. Actions: `compare` (read-only diff + stats + independent comparative judge), `verify` (runs the exact same verification command in parallel across candidate worktrees, checks exit code & false-pass traps, then ranks passing candidates), and `apply` (cleanly merges the winning branch into the current workspace and optionally cleans up losing `lacus/*` worktrees/branches).";

const JUDGE_SYSTEM_PROMPT: &str = "You are an objective, senior staff engineer judging multiple independent candidate solutions to the same task.
Compare ONLY concrete evidence: verification pass/fail outcomes, completeness against the goal, correctness on edge cases, absence of regressions, and cleanliness/minimality of the diff.
Rules:
- A candidate that passed real verification ALWAYS beats a candidate that failed verification.
- Among passing candidates, pick the one with highest correctness, best edge-case safety, and cleanest minimal scope.
- If ALL candidates are defective, incomplete, hacky, or fail acceptance criteria, output `WINNER: NONE` and explain why none should be merged.
Output format:
WINNER: <exact candidate label, or NONE>
RANKING: <label1> > <label2> [> <label3> ...]
RATIONALE:
- Concise bullet points explaining concrete technical differences (at most 5 bullets).";

pub(super) fn tool_contribution(
    cwd: PathBuf,
    session_id: String,
    settings: Arc<SettingsService>,
    provider: Option<Arc<ProviderService>>,
    auxiliary: Option<Arc<AuxiliaryModelHost>>,
    platform: Option<Arc<HostPlatform>>,
    active_model: Arc<ActiveBoostModel>,
    managed_worktrees: Option<PathBuf>,
) -> ToolContribution {
    ToolContribution {
        definition: ToolDefinition {
            name: TOOL_NAME.to_owned(),
            description: DESCRIPTION.to_owned(),
            input_schema: serde_json::from_value(json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["compare", "verify", "apply"],
                        "description": "`compare`: read-only diff & judge ranking; `verify`: run the same command in parallel across candidate worktrees and rank; `apply`: merge winning branch into current workspace and optionally remove losing lacus/* branches/worktrees."
                    },
                    "goal": {
                        "type": "string",
                        "description": "Concise task specification and acceptance criteria for comparative judging."
                    },
                    "candidates": {
                        "type": "array",
                        "minItems": 2,
                        "maxItems": 4,
                        "description": "Candidate solutions (for `compare` and `verify`).",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["label", "branch"],
                            "properties": {
                                "label": { "type": "string", "description": "Short label such as `minimal` or `refactor`." },
                                "branch": { "type": "string", "description": "Local Git branch name produced by the worktree member (e.g. `lacus/...`)." },
                                "path": { "type": "string", "description": "Registered worktree path (required for `verify`, optional for `compare`)." }
                            }
                        }
                    },
                    "verifyCommand": {
                        "type": "string",
                        "description": "Shell verification command run identically in every candidate worktree (required for `verify`)."
                    },
                    "timeoutSecs": {
                        "type": "integer",
                        "minimum": 10,
                        "maximum": 300,
                        "description": "Per-candidate timeout in seconds for `verify` (default 120)."
                    },
                    "useJudge": {
                        "type": "boolean",
                        "description": "Whether to invoke the configured Critic model as comparative tie-breaker/judge (default true)."
                    },
                    "winnerBranch": {
                        "type": "string",
                        "description": "Winning local branch to merge into the current workspace (required for `apply`)."
                    },
                    "loserBranches": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Losing `lacus/*` branches to clean up after a successful merge (for `apply`)."
                    },
                    "cleanupLosers": {
                        "type": "boolean",
                        "description": "Remove losing `lacus/*` worktrees and branches after merge (default true)."
                    },
                    "cleanupWinner": {
                        "type": "boolean",
                        "description": "Remove the merged `lacus/*` winner worktree and branch after a clean merge (default true)."
                    }
                }
            }))
            .expect("valid evaluate_candidates tool schema"),
            source: ToolSource::Extension,
            risk: Some("execute_process".to_owned()),
            metadata: None,
            file_changes: None,
        },
        handler: Arc::new(EvaluateCandidatesHandler {
            cwd,
            session_id,
            settings,
            provider,
            auxiliary,
            platform,
            active_model,
            managed_worktrees,
        }),
    }
}

struct EvaluateCandidatesHandler {
    cwd: PathBuf,
    session_id: String,
    settings: Arc<SettingsService>,
    provider: Option<Arc<ProviderService>>,
    auxiliary: Option<Arc<AuxiliaryModelHost>>,
    platform: Option<Arc<HostPlatform>>,
    active_model: Arc<ActiveBoostModel>,
    managed_worktrees: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CandidateSpec {
    label: String,
    branch: String,
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvaluateInput {
    action: String,
    goal: Option<String>,
    #[serde(default)]
    candidates: Vec<CandidateSpec>,
    verify_command: Option<String>,
    timeout_secs: Option<u64>,
    use_judge: Option<bool>,
    winner_branch: Option<String>,
    #[serde(default)]
    loser_branches: Vec<String>,
    cleanup_losers: Option<bool>,
    cleanup_winner: Option<bool>,
}

struct CandidateReport {
    label: String,
    branch: String,
    commits: u64,
    files_changed: Vec<String>,
    shortstat: String,
    diff_excerpt: String,
    uncommitted: bool,
    verify: Option<VerifyOutcome>,
}

struct VerifyOutcome {
    passed: bool,
    exit_code: Option<i32>,
    duration_ms: u64,
    zero_test_false_pass: bool,
    hides_failure: bool,
    timed_out: bool,
    output_excerpt: String,
}

impl ToolHandler for EvaluateCandidatesHandler {
    fn risk(&self, call: &ToolCall) -> Option<&'static str> {
        match call.input.get("action").and_then(Value::as_str) {
            Some("compare") => Some("read_workspace"),
            Some("apply") => Some("write_filesystem"),
            _ => Some("execute_process"),
        }
    }

    fn is_read_only_call(&self, call: &ToolCall) -> bool {
        call.input.get("action").and_then(Value::as_str) == Some("compare")
    }

    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            let input: EvaluateInput = match serde_json::from_value(Value::Object(call.input)) {
                Ok(parsed) => parsed,
                Err(error) => return Ok(err_result(format!("Invalid input: {error}"))),
            };
            match input.action.as_str() {
                "compare" => Ok(self.run_compare_or_verify(input, false, &context, &cancel).await),
                "verify" => Ok(self.run_compare_or_verify(input, true, &context, &cancel).await),
                "apply" => Ok(self.run_apply(input, &cancel).await),
                other => Ok(err_result(format!(
                    "Unknown action `{other}`; expected `compare`, `verify`, or `apply`."
                ))),
            }
        })
    }
}

impl EvaluateCandidatesHandler {
    async fn run_compare_or_verify(
        &self,
        input: EvaluateInput,
        run_verify: bool,
        context: &ToolExecutionContext,
        cancel: &CancellationToken,
    ) -> ToolResult {
        if input.candidates.len() < 2 || input.candidates.len() > 4 {
            return err_result("`candidates` must include between 2 and 4 entries.");
        }
        let verify_cmd = if run_verify {
            let Some(cmd) = input
                .verify_command
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
            else {
                return err_result("`verifyCommand` is required when `action` is `verify`.");
            };
            Some(cmd.to_owned())
        } else {
            None
        };
        let (repo_root, worktrees_by_branch, worktrees_by_path) =
            match inspect_repo_worktrees(&self.cwd).await {
                Ok(info) => info,
                Err(error) => return err_result(error),
            };
        let leader_rel = tokio::fs::canonicalize(&self.cwd)
            .await
            .ok()
            .and_then(|canon_cwd| {
                canon_cwd
                    .strip_prefix(&repo_root)
                    .ok()
                    .filter(|rel| !rel.as_os_str().is_empty())
                    .map(Path::to_path_buf)
            });
        let base_head = match git_rev_parse(&repo_root, "HEAD").await {
            Ok(commit) => commit,
            Err(error) => return err_result(format!("Cannot resolve HEAD: {error}")),
        };
        let timeout = Duration::from_secs(
            input
                .timeout_secs
                .unwrap_or(DEFAULT_VERIFY_TIMEOUT_SECS)
                .clamp(10, MAX_VERIFY_TIMEOUT_SECS),
        );

        let mut validated: Vec<(String, String, Option<PathBuf>)> =
            Vec::with_capacity(input.candidates.len());
        for spec in input.candidates {
            let label = spec.label.trim().to_owned();
            let branch = spec.branch.trim().to_owned();
            if label.is_empty() || !valid_branch_name(&branch) {
                return err_result(format!(
                    "Invalid candidate label `{label}` or branch `{branch}`."
                ));
            }
            if git_rev_parse(&repo_root, &format!("refs/heads/{branch}"))
                .await
                .is_err()
            {
                return err_result(format!("Local branch `{branch}` does not exist."));
            }
            let worktree_path = match spec.path.as_deref().map(str::trim).filter(|p| !p.is_empty())
            {
                Some(raw) => {
                    let Ok(canon) = tokio::fs::canonicalize(raw).await else {
                        return err_result(format!(
                            "Candidate `{label}` path `{raw}` does not exist."
                        ));
                    };
                    let matched_wt = if worktrees_by_path.contains_key(&canon) {
                        Some(canon.clone())
                    } else if let Some(rel) = leader_rel.as_ref()
                        && canon.ends_with(rel)
                    {
                        let mut root_candidate = canon.clone();
                        let depth = rel.components().count();
                        let mut ok = true;
                        for _ in 0..depth {
                            if !root_candidate.pop() {
                                ok = false;
                                break;
                            }
                        }
                        (ok && worktrees_by_path.contains_key(&root_candidate))
                            .then_some(root_candidate)
                    } else {
                        None
                    };
                    match matched_wt
                        .as_ref()
                        .and_then(|wt| worktrees_by_path.get(wt).map(|b| (wt, b)))
                    {
                        Some((wt, Some(wt_branch))) if wt_branch == &branch => Some(wt.clone()),
                        Some((_, Some(other))) => {
                            return err_result(format!(
                                "Candidate `{label}` path `{raw}` is checked out on branch `{other}`, not `{branch}`."
                            ));
                        }
                        Some((_, None)) => {
                            return err_result(format!(
                                "Candidate `{label}` path `{raw}` is on a detached HEAD, not branch `{branch}`."
                            ));
                        }
                        None => {
                            return err_result(format!(
                                "Candidate `{label}` path `{raw}` is not a registered worktree of this repository."
                            ));
                        }
                    }
                }
                None => worktrees_by_branch.get(&branch).cloned(),
            };
            if run_verify {
                let Some(path) = worktree_path.as_ref() else {
                    return err_result(format!(
                        "Candidate `{label}` (`{branch}`) has no registered worktree path; pass `path` or keep the worktree open for `verify`."
                    ));
                };
                if path == &repo_root {
                    return err_result(format!(
                        "Candidate `{label}` (`{branch}`) points to the leader's main workspace; run verification only in isolated candidate worktrees."
                    ));
                }
            }
            if validated.iter().any(|(l, _, _)| l == &label) {
                return err_result(format!(
                    "Duplicate candidate label `{label}`; each candidate must have a unique label."
                ));
            }
            if validated.iter().any(|(_, b, _)| b == &branch) {
                return err_result(format!(
                    "Duplicate candidate branch `{branch}`; each candidate must target a distinct branch."
                ));
            }
            if let Some(path) = worktree_path.as_ref()
                && validated
                    .iter()
                    .any(|(_, _, existing)| existing.as_ref() == Some(path))
            {
                return err_result(format!(
                    "Duplicate candidate worktree `{}` for `{label}`; concurrent verification requires distinct worktrees.",
                    path.display()
                ));
            }
            validated.push((label, branch, worktree_path));
        }

        // Gather diffs & run verification commands across all candidates in parallel.
        let futures = validated.into_iter().map(|(label, branch, wt_path)| {
            let repo_root = repo_root.clone();
            let leader_rel = leader_rel.clone();
            let base_head = base_head.clone();
            let verify_cmd = verify_cmd.clone();
            let platform = self.platform.clone();
            let cancel = cancel.clone();
            async move {
                let commits = git_commit_count(&repo_root, &base_head, &branch).await;
                let files_changed = git_changed_files(&repo_root, &base_head, &branch).await;
                let shortstat = git_shortstat(&repo_root, &base_head, &branch).await;
                let diff_excerpt = git_branch_diff(&repo_root, &base_head, &branch).await;
                let mut uncommitted = match &wt_path {
                    Some(path) => git_has_uncommitted(path).await,
                    None => false,
                };
                let verify = match (&verify_cmd, &wt_path) {
                    (Some(cmd), Some(path)) => {
                        if uncommitted || commits == 0 || files_changed.is_empty() {
                            // Short-circuit invalid candidates instead of burning
                            // up to 300s executing `verifyCommand` on a candidate
                            // that cannot pass objective verification.
                            Some(VerifyOutcome {
                                passed: false,
                                exit_code: None,
                                duration_ms: 0,
                                zero_test_false_pass: false,
                                hides_failure: false,
                                timed_out: false,
                                output_excerpt: if uncommitted {
                                    "Skipped verification: candidate worktree has uncommitted changes."
                                        .into()
                                } else if commits == 0 {
                                    "Skipped verification: candidate branch has no committed changes."
                                        .into()
                                } else {
                                    "Skipped verification: candidate branch has no committed file changes (net diff is empty)."
                                        .into()
                                },
                            })
                        } else {
                            let verify_cwd = leader_rel
                                .as_ref()
                                .map(|rel| path.join(rel))
                                .filter(|sub| sub.is_dir())
                                .unwrap_or_else(|| path.clone());
                            let outcome = run_verify_command(
                                &verify_cwd,
                                path,
                                cmd,
                                timeout,
                                platform.as_deref(),
                                &cancel,
                            )
                            .await;
                            // Clean untracked artifacts produced solely by `verifyCommand`
                            // (e.g. `.pytest_cache`, `__pycache__`, `*.tsbuildinfo`,
                            // `coverage/`) when tracked files remain clean so `apply`
                            // does not reject a verified winner.
                            let mut tracked_cmd = git_workspace::git(path);
                            tracked_cmd.args(["status", "--porcelain", "--untracked-files=no"]);
                            let tracked_clean = git_workspace::run(tracked_cmd, GIT_TIMEOUT)
                                .await
                                .is_ok_and(|out| out.trim().is_empty());
                            if tracked_clean && git_has_uncommitted(path).await {
                                let mut clean_cmd = git_workspace::git(path);
                                clean_cmd.args(["clean", "-fd"]);
                                let _ = git_workspace::run(clean_cmd, GIT_TIMEOUT).await;
                            }
                            // Re-check uncommitted state after verification so a
                            // command that mutated tracked files (e.g. lockfiles or
                            // snapshots) is surfaced honestly before `apply`.
                            uncommitted = git_has_uncommitted(path).await;
                            let mut outcome = outcome;
                            if uncommitted && outcome.passed {
                                outcome.passed = false;
                                if !outcome.output_excerpt.is_empty() {
                                    outcome.output_excerpt.push('\n');
                                }
                                outcome.output_excerpt.push_str(
                                    "[REJECTED] Verification command left uncommitted tracked file mutations.",
                                );
                            }
                            Some(outcome)
                        }
                    }
                    _ => None,
                };
                CandidateReport {
                    label,
                    branch,
                    commits,
                    files_changed,
                    shortstat,
                    diff_excerpt,
                    uncommitted,
                    verify,
                }
            }
        });
        let reports = join_all(futures).await;
        if cancel.is_cancelled() {
            return err_result("Candidate evaluation cancelled.");
        }

        let mut ranked_indices: Vec<usize> = (0..reports.len()).collect();
        ranked_indices.sort_by(|&a, &b| {
            let ra = &reports[a];
            let rb = &reports[b];
            let pa = ra.verify.as_ref().is_some_and(|v| v.passed);
            let pb = rb.verify.as_ref().is_some_and(|v| v.passed);
            let has_changes_a = ra.commits > 0 && !ra.files_changed.is_empty();
            let has_changes_b = rb.commits > 0 && !rb.files_changed.is_empty();
            pb.cmp(&pa)
                .then_with(|| ra.uncommitted.cmp(&rb.uncommitted))
                .then_with(|| has_changes_b.cmp(&has_changes_a))
                .then_with(|| ra.files_changed.len().cmp(&rb.files_changed.len()))
        });

        let passing_count = reports
            .iter()
            .filter(|r| !r.uncommitted && r.verify.as_ref().is_some_and(|v| v.passed))
            .count();
        let candidate_is_actionable = |r: &CandidateReport| {
            !r.uncommitted && r.commits > 0 && !r.files_changed.is_empty()
        };
        let all_candidates_unactionable = !reports.iter().any(candidate_is_actionable);
        // Keep the comparative/anti-cheat Judge active even when only 1
        // candidate passed verification (unless caller explicitly sets
        // `useJudge: false`), but skip when no candidate is actionable or
        // verification ran and 0 candidates passed (avoiding wasted 90s judge calls).
        let should_judge = input.use_judge.unwrap_or(true)
            && self.auxiliary.is_some()
            && !all_candidates_unactionable
            && (!run_verify || passing_count > 0);

        let judge_summary = if should_judge {
            self.run_comparative_judge(
                &repo_root,
                &base_head,
                input.goal.as_deref().unwrap_or(""),
                &reports,
                &context.branch_id,
                cancel,
            )
            .await
        } else {
            None
        };
        if cancel.is_cancelled() {
            return err_result("Candidate evaluation cancelled.");
        }
        // Promote the Comparative Judge's chosen WINNER to rank #1 when allowed
        // (never overriding an objectively verified passing candidate with a failed
        // one, and never recommending an empty or uncommitted candidate branch).
        let mut judge_rejected_all = false;
        if let Some((_, _, Some(decision))) = &judge_summary {
            match *decision {
                JudgeDecision::NoneRejected => {
                    judge_rejected_all = true;
                }
                JudgeDecision::Candidate(chosen_idx) => {
                    if let Some(pos) = ranked_indices.iter().position(|&idx| idx == chosen_idx) {
                        let eligible = candidate_is_actionable(&reports[chosen_idx])
                            && (!run_verify
                                || passing_count == 0
                                || reports[chosen_idx]
                                    .verify
                                    .as_ref()
                                    .is_some_and(|v| v.passed));
                        if eligible {
                            ranked_indices.remove(pos);
                            ranked_indices.insert(0, chosen_idx);
                        }
                    }
                }
            }
        }

        let mut lines = Vec::new();
        lines.push(format!(
            "Best-of-{} candidate evaluation ({}, base {}):",
            reports.len(),
            if run_verify { "verify" } else { "compare" },
            &base_head[..base_head.len().min(8)]
        ));
        for (rank, &idx) in ranked_indices.iter().enumerate() {
            let report = &reports[idx];
            let status = match &report.verify {
                Some(v) if report.uncommitted => {
                    format!("REJECTED: UNCOMMITTED FILES ({} ms)", v.duration_ms)
                }
                Some(v) if v.passed => format!("PASS ({} ms)", v.duration_ms),
                Some(v) if report.commits == 0 || report.files_changed.is_empty() => {
                    format!("REJECTED: NO COMMITTED FILE CHANGES ({} ms)", v.duration_ms)
                }
                Some(v) if v.timed_out => format!("TIMEOUT ({} ms)", v.duration_ms),
                Some(v) if v.zero_test_false_pass => {
                    format!("FALSE-PASS (0 tests, {} ms)", v.duration_ms)
                }
                Some(v) if v.hides_failure => {
                    format!("UNVERIFIED WRAPPER ({} ms)", v.duration_ms)
                }
                Some(v) => format!(
                    "FAIL (exit {}, {} ms)",
                    v.exit_code
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "signal".into()),
                    v.duration_ms
                ),
                None => "not verified".into(),
            };
            lines.push(format!(
                "{}. [{}] branch `{}` | verify: {} | commits: {} | files: {} | {}{}",
                rank + 1,
                report.label,
                report.branch,
                status,
                report.commits,
                report.files_changed.len(),
                if report.shortstat.is_empty() {
                    "no committed diff"
                } else {
                    report.shortstat.as_str()
                },
                if report.uncommitted {
                    " [WARNING: has uncommitted files]"
                } else {
                    ""
                }
            ));
            if let Some(verify) = &report.verify
                && !verify.passed
                && !verify.output_excerpt.is_empty()
            {
                lines.push(format!(
                    "   failure excerpt: {}",
                    clip_chars(&verify.output_excerpt, 400).replace('\n', " | ")
                ));
            }
        }
        if let Some((judge_model, verdict, _)) = &judge_summary {
            lines.push(String::new());
            lines.push(format!("Comparative Judge ({judge_model}):"));
            lines.push(verdict.clone());
        }

        let structured_candidates: Vec<Value> = ranked_indices
            .iter()
            .map(|&idx| {
                let r = &reports[idx];
                json!({
                    "label": r.label,
                    "branch": r.branch,
                    "commits": r.commits,
                    "filesChanged": r.files_changed,
                    "shortstat": r.shortstat,
                    "uncommitted": r.uncommitted,
                    "verify": r.verify.as_ref().map(|v| json!({
                        "passed": v.passed,
                        "exitCode": v.exit_code,
                        "durationMs": v.duration_ms,
                        "zeroTestFalsePass": v.zero_test_false_pass,
                        "hidesFailure": v.hides_failure,
                        "timedOut": v.timed_out,
                    })),
                })
            })
            .collect();
        let all_candidates_failed = run_verify && passing_count == 0;
        if all_candidates_failed {
            lines.push(String::new());
            lines.push(
                "WARNING: All candidates failed verification (no branch is recommended for merge; fix or regenerate before calling `apply`)."
                    .to_owned(),
            );
        } else if all_candidates_unactionable {
            lines.push(String::new());
            lines.push(
                "WARNING: No candidate branch has clean committed changes (all candidates are empty or have uncommitted files; no branch is recommended for merge)."
                    .to_owned(),
            );
        } else if judge_rejected_all {
            lines.push(String::new());
            lines.push(
                "WARNING: Comparative Judge returned WINNER: NONE (all candidates had defects or missed acceptance criteria; no branch is recommended for merge)."
                    .to_owned(),
            );
        }
        let top_branch = if all_candidates_failed || all_candidates_unactionable || judge_rejected_all
        {
            None
        } else {
            ranked_indices
                .iter()
                .copied()
                .find(|&i| {
                    candidate_is_actionable(&reports[i])
                        && (!run_verify || reports[i].verify.as_ref().is_some_and(|v| v.passed))
                })
                .map(|i| reports[i].branch.as_str())
        };
        let mut structured = serde_json::Map::new();
        structured.insert("recommendedBranch".into(), json!(top_branch));
        structured.insert(
            "allCandidatesFailed".into(),
            json!(all_candidates_failed || all_candidates_unactionable || judge_rejected_all),
        );
        structured.insert("candidates".into(), json!(structured_candidates));
        if let Some((judge_model, verdict, _)) = judge_summary {
            structured.insert("judgeModel".into(), json!(judge_model));
            structured.insert("judgeVerdict".into(), json!(verdict));
        }

        ToolResult {
            content: ToolContent::Blocks(vec![ContentBlock::Text {
                text: lines.join("\n"),
            }]),
            structured_content: Some(structured),
            is_error: None,
            blob_refs: None,
            background_task: None,
            context_messages: None,
            effects: None,
        }
    }

    async fn run_comparative_judge(
        &self,
        repo_root: &Path,
        base_head: &str,
        goal: &str,
        reports: &[CandidateReport],
        branch_id: &str,
        cancel: &CancellationToken,
    ) -> Option<(String, String, Option<JudgeDecision>)> {
        let auxiliary = self.auxiliary.as_ref()?;
        let config = configured(&self.settings, cancel).await;
        let session_model = self.active_model.for_branch(branch_id);
        let judge_model: ModelId =
            resolve_critic_model(self.provider.as_ref(), &config, &session_model, cancel).await;
        if super::is_test_or_local_model(&judge_model) {
            return None;
        }
        const TOTAL_JUDGE_BUDGET: usize = 36_000;
        let mut sections = Vec::new();
        if !goal.trim().is_empty() {
            sections.push(format!(
                "## Task Goal & Acceptance Criteria\n{}",
                clip_chars(goal.trim(), 2_000)
            ));
        }
        let header_chars: usize = sections.iter().map(|s| s.chars().count() + 2).sum();
        let per_candidate_budget = TOTAL_JUDGE_BUDGET
            .saturating_sub(header_chars)
            / reports.len().max(1);
        let per_candidate_diff_budget = per_candidate_budget.saturating_sub(1_600).max(2_400);
        let mut focus_files: Vec<String> = Vec::new();
        for report in reports {
            for path in &report.files_changed {
                if !focus_files.contains(path) && focus_files.len() < 24 {
                    focus_files.push(path.clone());
                }
            }
            let verify_line = match &report.verify {
                Some(v) => format!(
                    "passed={}, exit={:?}, duration_ms={}, zero_test={}, hides_failure={}, timed_out={}\nOutput excerpt:\n{}",
                    v.passed,
                    v.exit_code,
                    v.duration_ms,
                    v.zero_test_false_pass,
                    v.hides_failure,
                    v.timed_out,
                    clip_chars(&v.output_excerpt, 1_000)
                ),
                None => "not run".into(),
            };
            sections.push(format!(
                "## Candidate `{}` (branch `{}`)\nCommits: {} | Uncommitted: {} | Stat: {}\nFiles: {}\nVerification:\n{}\n\nDiff:\n{}",
                report.label,
                report.branch,
                report.commits,
                report.uncommitted,
                report.shortstat,
                report.files_changed.join(", "),
                verify_line,
                clip_chars(&report.diff_excerpt, per_candidate_diff_budget)
            ));
        }
        let allowed_refs: Vec<String> = reports.iter().map(|r| r.branch.clone()).collect();
        let enable_tools = config.effective_tool_enabled_critic();
        let judge_system = if enable_tools {
            format!(
                "{JUDGE_SYSTEM_PROMPT}\n\nYou have read-only workspace inspection tools (up to 3 rounds). Use them when needed to inspect untouched callers, type contracts, or test assertions on the base repository, OR pass `ref: \"<candidate-branch>\"` to `critic_git_diff` / `critic_read_file` to inspect truncated diffs or full files of any candidate branch before choosing WINNER."
            )
        } else {
            JUDGE_SYSTEM_PROMPT.to_owned()
        };
        let judge_timeout = if enable_tools {
            JUDGE_TIMEOUT.max(Duration::from_secs(90))
        } else {
            JUDGE_TIMEOUT
        };
        let initial_prompt = clip_chars(&sections.join("\n\n"), TOTAL_JUDGE_BUDGET);
        let mut active_judge_model = judge_model.clone();
        let mut outcome = super::critic_tools::run_tool_enabled_audit(
            auxiliary,
            super::critic_tools::ToolAuditParams {
                cwd: repo_root.to_path_buf(),
                session_id: self.session_id.clone(),
                model: active_judge_model.clone(),
                system_prompt: judge_system.clone(),
                initial_prompt: initial_prompt.clone(),
                reasoning_effort: "high".to_owned(),
                max_output_tokens: 3_072,
                max_tool_rounds: if enable_tools { 3 } else { 0 },
                total_timeout: judge_timeout,
                enable_tools,
                task_base_head: Some(base_head.to_owned()),
                focus_files: focus_files.clone(),
                allowed_refs: allowed_refs.clone(),
            },
            cancel.child_token(),
        )
        .await;
        if outcome
            .as_ref()
            .map_or(true, |r| r.text.trim().is_empty())
            && active_judge_model != session_model
            && !cancel.is_cancelled()
            && !super::is_test_or_local_model(&session_model)
        {
            active_judge_model = session_model.clone();
            outcome = super::critic_tools::run_tool_enabled_audit(
                auxiliary,
                super::critic_tools::ToolAuditParams {
                    cwd: repo_root.to_path_buf(),
                    session_id: self.session_id.clone(),
                    model: active_judge_model.clone(),
                    system_prompt: judge_system,
                    initial_prompt,
                    reasoning_effort: "high".to_owned(),
                    max_output_tokens: 3_072,
                    max_tool_rounds: if enable_tools { 3 } else { 0 },
                    total_timeout: judge_timeout.min(Duration::from_secs(75)),
                    enable_tools,
                    task_base_head: Some(base_head.to_owned()),
                    focus_files,
                    allowed_refs,
                },
                cancel.child_token(),
            )
            .await;
        }
        let mut reply = match outcome {
            Ok(res) if !res.text.trim().is_empty() => res.text.trim().to_owned(),
            _ => return None,
        };
        let mut decision = resolve_judge_verdict(&reply, reports);
        if decision.is_none() && !cancel.is_cancelled() {
            let labels: Vec<&str> = reports.iter().map(|r| r.label.as_str()).collect();
            let extract_prompt = format!(
                "Valid candidate labels: {} (or NONE).\n\nRaw judge notes:\n{}\n\nExtract the exact final decision in the required format starting with `WINNER: <label or NONE>`.",
                labels.join(", "),
                clip_chars(&reply, 4_000)
            );
            if let Ok(extracted) = super::critic_tools::run_tool_enabled_audit(
                auxiliary,
                super::critic_tools::ToolAuditParams {
                    cwd: repo_root.to_path_buf(),
                    session_id: self.session_id.clone(),
                    model: active_judge_model.clone(),
                    system_prompt: JUDGE_SYSTEM_PROMPT.to_owned(),
                    initial_prompt: extract_prompt,
                    reasoning_effort: "low".to_owned(),
                    max_output_tokens: 512,
                    max_tool_rounds: 0,
                    total_timeout: Duration::from_secs(15),
                    enable_tools: false,
                    task_base_head: None,
                    focus_files: Vec::new(),
                    allowed_refs: Vec::new(),
                },
                cancel.child_token(),
            )
            .await
            {
                let trimmed = extracted.text.trim();
                if let Some(parsed) = resolve_judge_verdict(trimmed, reports) {
                    reply = trimmed.to_owned();
                    decision = Some(parsed);
                }
            }
        }
        let clipped = clip_chars(&reply, 2_000);
        let display = if decision.is_some() && resolve_judge_verdict(&clipped, reports) != decision
        {
            let winner_label = match decision {
                Some(JudgeDecision::NoneRejected) => "NONE".to_owned(),
                Some(JudgeDecision::Candidate(idx)) => reports
                    .get(idx)
                    .map(|r| r.label.clone())
                    .unwrap_or_else(|| "NONE".to_owned()),
                None => String::new(),
            };
            format!("{clipped}\nWINNER: {winner_label}")
        } else {
            clipped
        };
        Some((
            format!(
                "{}/{}",
                active_judge_model.provider_id, active_judge_model.model_id
            ),
            display,
            decision,
        ))
    }

    async fn run_apply(&self, input: EvaluateInput, cancel: &CancellationToken) -> ToolResult {
        let Some(winner) = input
            .winner_branch
            .as_deref()
            .map(str::trim)
            .filter(|b| valid_branch_name(b))
            .map(str::to_owned)
        else {
            return err_result("`winnerBranch` must be a valid local Git branch name.");
        };
        let (repo_root, worktrees_by_branch, _) = match inspect_repo_worktrees(&self.cwd).await {
            Ok(info) => info,
            Err(error) => return err_result(error),
        };
        if git_rev_parse(&repo_root, &format!("refs/heads/{winner}"))
            .await
            .is_err()
        {
            return err_result(format!("Winner branch `{winner}` does not exist."));
        }
        // Refuse if the winning candidate worktree still has uncommitted edits
        // or untracked files so merging + cleaning up never loses code silently.
        if let Some(winner_wt) = worktrees_by_branch.get(&winner)
            && git_has_uncommitted(winner_wt).await
        {
            return err_result(format!(
                "Refused to merge winner branch `{winner}`: its worktree at `{}` still has uncommitted changes or untracked files. Commit them in that worktree before applying.",
                winner_wt.display()
            ));
        }
        // Refuse if leader working tree has uncommitted tracked edits so user work is safe.
        let mut status_cmd = git_workspace::git(&repo_root);
        status_cmd.args(["status", "--porcelain", "--untracked-files=no"]);
        match git_workspace::run(status_cmd, GIT_TIMEOUT).await {
            Ok(status) if !status.trim().is_empty() => {
                return err_result(
                    "Refused to merge winner branch: current workspace has uncommitted tracked changes. Commit or stash them first.",
                );
            }
            Err(error) => return err_result(format!("git status failed: {error}")),
            _ => {}
        }
        let current_branch = {
            let mut cmd = git_workspace::git(&repo_root);
            cmd.args(["rev-parse", "--abbrev-ref", "HEAD"]);
            git_workspace::run(cmd, GIT_TIMEOUT)
                .await
                .unwrap_or_default()
                .trim()
                .to_owned()
        };
        if !current_branch.is_empty() && winner == current_branch {
            return err_result(format!(
                "Refused to merge winner branch `{winner}`: it is already the currently checked-out branch."
            ));
        }
        let ahead = git_commit_count(&repo_root, "HEAD", &winner).await;
        if ahead == 0 {
            return err_result(format!(
                "Refused to merge winner branch `{winner}`: it has 0 commits ahead of HEAD (nothing to merge; no candidate branches were deleted)."
            ));
        }
        let leader_rel_prefix = tokio::fs::canonicalize(&self.cwd)
            .await
            .ok()
            .and_then(|canon_cwd| {
                canon_cwd
                    .strip_prefix(&repo_root)
                    .ok()
                    .filter(|rel| !rel.as_os_str().is_empty())
                    .map(|rel| format!("{}/", rel.to_string_lossy().replace('\\', "/")))
            });
        let merged_files: Vec<String> = git_changed_files(&repo_root, "HEAD", &winner)
            .await
            .into_iter()
            .map(|file| {
                if let Some(prefix) = leader_rel_prefix.as_deref()
                    && let Some(stripped) = file.strip_prefix(prefix)
                {
                    stripped.to_owned()
                } else {
                    file
                }
            })
            .collect();
        if merged_files.is_empty() {
            return err_result(format!(
                "Refused to merge winner branch `{winner}`: net diff against HEAD has 0 changed files (empty or reverted commits; no candidate branches were deleted)."
            ));
        }
        let mut pre_head_cmd = git_workspace::git(&repo_root);
        pre_head_cmd.args(["rev-parse", "--verify", "HEAD"]);
        let pre_head = git_workspace::run_cancelled(pre_head_cmd, GIT_TIMEOUT, cancel)
            .await
            .map(|out| out.trim().to_owned())
            .map_err(|error| format!("Could not record HEAD before merging `{winner}`: {error}"));
        let pre_head = match pre_head {
            Ok(head) if !head.is_empty() => head,
            Ok(_) => {
                return err_result(format!(
                    "Could not record HEAD before merging `{winner}` (empty rev-parse output)."
                ));
            }
            Err(msg) => return err_result(msg),
        };
        let mut merge_cmd = git_workspace::git(&repo_root);
        merge_cmd.args(["merge", "--no-edit", "--", &winner]);
        let merge_output = git_workspace::run_cancelled(merge_cmd, GIT_TIMEOUT, cancel).await;
        async fn rollback_merge(repo: &Path, expected_head: &str) -> Result<(), String> {
            let mut abort = git_workspace::git(repo);
            abort.args(["merge", "--abort"]);
            let _ = git_workspace::run(abort, GIT_TIMEOUT).await;
            let mut head_cmd = git_workspace::git(repo);
            head_cmd.args(["rev-parse", "--verify", "HEAD"]);
            let current_head = git_workspace::run(head_cmd, GIT_TIMEOUT)
                .await
                .ok()
                .map(|s| s.trim().to_owned());
            let mut merge_head_cmd = git_workspace::git(repo);
            merge_head_cmd.args(["rev-parse", "--verify", "-q", "MERGE_HEAD"]);
            let merge_in_progress = git_workspace::run(merge_head_cmd, GIT_TIMEOUT)
                .await
                .is_ok();
            let mut status_cmd = git_workspace::git(repo);
            status_cmd.args(["status", "--porcelain", "--untracked-files=no"]);
            let tracked_clean = git_workspace::run(status_cmd, GIT_TIMEOUT)
                .await
                .is_ok_and(|out| out.trim().is_empty());
            if current_head.as_deref() == Some(expected_head) && !merge_in_progress && tracked_clean
            {
                return Ok(());
            }
            let mut reset = git_workspace::git(repo);
            reset.args(["reset", "--hard", expected_head]);
            git_workspace::run(reset, GIT_TIMEOUT)
                .await
                .map(|_| ())
                .map_err(|err| {
                    format!(
                        "HEAD/worktree rollback to {expected_head} (current {}) failed: {err}",
                        current_head.as_deref().unwrap_or("unknown")
                    )
                })
        }
        if cancel.is_cancelled() {
            return match rollback_merge(&repo_root, &pre_head).await {
                Ok(()) => err_result("Cancelled (merge cleanly aborted)."),
                Err(detail) => err_result(format!("Cancelled, but rollback failed: {detail}")),
            };
        }
        if let Err(error) = merge_output {
            return match rollback_merge(&repo_root, &pre_head).await {
                Ok(()) => err_result(format!(
                    "Merging `{winner}` failed and was cleanly aborted: {error}"
                )),
                Err(detail) => err_result(format!(
                    "Merging `{winner}` failed ({error}), and rollback failed: {detail}"
                )),
            };
        }

        let mut cleaned = Vec::new();
        let canonical_repo = tokio::fs::canonicalize(&repo_root).await.ok();
        let canonical_managed = match self.managed_worktrees.as_deref() {
            Some(root) => tokio::fs::canonicalize(root).await.ok(),
            None => None,
        };
        let mut cleanup_targets: Vec<String> = Vec::new();
        if input.cleanup_losers.unwrap_or(true) {
            for loser in input.loser_branches {
                let loser = loser.trim();
                if loser.starts_with("lacus/")
                    && valid_branch_name(loser)
                    && loser != winner
                    && loser != current_branch
                {
                    cleanup_targets.push(loser.to_owned());
                }
            }
        }
        if input.cleanup_winner.unwrap_or(true)
            && winner.starts_with("lacus/")
            && valid_branch_name(&winner)
            && winner != current_branch
            && !cleanup_targets.iter().any(|b| b == &winner)
        {
            cleanup_targets.push(winner.clone());
        }
        let mut cleanup_failed = Vec::new();
        for target_branch in cleanup_targets {
            // Safety invariant: only ever delete Lacus-created `lacus/*` branches,
            // and never force-remove worktrees outside `<product home>/worktrees`
            // (or the main repository root itself).
            if let Some(wt_path) = worktrees_by_branch.get(&target_branch) {
                if !wt_path.exists() {
                    let has_parent_dir = wt_path
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir));
                    let managed_lex = !has_parent_dir
                        && (self.managed_worktrees.as_deref().is_some_and(|managed| {
                            wt_path != managed && wt_path.starts_with(managed)
                        }) || canonical_managed.as_deref().is_some_and(|managed| {
                            wt_path != managed && wt_path.starts_with(managed)
                        }));
                    if !managed_lex {
                        cleanup_failed.push(target_branch);
                        continue;
                    }
                    let mut prune = git_workspace::git(&repo_root);
                    prune.args(["worktree", "prune"]);
                    let _ = git_workspace::run(prune, GIT_TIMEOUT).await;
                } else {
                    let allowed = match (&canonical_managed, tokio::fs::canonicalize(wt_path).await) {
                        (Some(managed), Ok(canonical_wt)) => {
                            canonical_wt != *managed
                                && canonical_wt.starts_with(managed)
                                && canonical_repo
                                    .as_ref()
                                    .is_none_or(|repo| canonical_wt != *repo)
                        }
                        _ => false,
                    };
                    if !allowed {
                        cleanup_failed.push(target_branch);
                        continue;
                    }
                    if target_branch == winner && git_has_uncommitted(wt_path).await {
                        cleanup_failed.push(target_branch);
                        continue;
                    }
                    let mut rm = git_workspace::git(&repo_root);
                    rm.args(["worktree", "remove", "--force", "--"]).arg(wt_path);
                    if git_workspace::run(rm, WORKTREE_REMOVE_TIMEOUT)
                        .await
                        .is_ok()
                        && let Some(parent) = wt_path.parent()
                        && let Some(managed) = canonical_managed.as_deref()
                        && tokio::fs::canonicalize(parent)
                            .await
                            .is_ok_and(|cp| cp != managed && cp.starts_with(managed))
                    {
                        let _ = tokio::fs::remove_dir(parent).await;
                    }
                }
            }
            let mut del = git_workspace::git(&repo_root);
            let flag = if target_branch == winner { "-d" } else { "-D" };
            del.args(["branch", flag, "--", &target_branch]);
            if git_workspace::run(del, GIT_TIMEOUT).await.is_ok() {
                cleaned.push(target_branch);
            } else {
                cleanup_failed.push(target_branch);
            }
        }

        let summary = if cleaned.is_empty() {
            format!("Merged winning candidate branch `{winner}` into `{current_branch}`.")
        } else {
            format!(
                "Merged winning candidate branch `{winner}` into `{current_branch}` and cleaned up candidate branch(es): {}.",
                cleaned.join(", ")
            )
        };
        let mut structured = serde_json::Map::new();
        structured.insert("mergedBranch".into(), json!(winner));
        structured.insert("mergedFiles".into(), json!(merged_files));
        structured.insert("cleanedBranches".into(), json!(cleaned));
        if !cleanup_failed.is_empty() {
            structured.insert("cleanupFailed".into(), json!(cleanup_failed));
        }
        ToolResult {
            content: ToolContent::Blocks(vec![ContentBlock::Text { text: summary }]),
            structured_content: Some(structured),
            is_error: None,
            blob_refs: None,
            background_task: None,
            context_messages: None,
            effects: None,
        }
    }
}

fn err_result(message: impl Into<String>) -> ToolResult {
    ToolResult {
        content: ToolContent::Blocks(vec![ContentBlock::Text {
            text: message.into(),
        }]),
        structured_content: None,
        is_error: Some(true),
        blob_refs: None,
        background_task: None,
        context_messages: None,
        effects: None,
    }
}

fn parse_diff_git_b_path(line: &str) -> String {
    let rest = line.strip_prefix("diff --git ").unwrap_or(line).trim();
    if let Some((_, right)) = rest.rsplit_once(" \"b/") {
        return right.trim_end_matches('"').trim().to_owned();
    }
    if let Some((_, right)) = rest.rsplit_once(" b/") {
        return right.trim_matches('"').trim().to_owned();
    }
    String::new()
}

fn valid_branch_name(branch: &str) -> bool {
    !branch.is_empty()
        && !branch.starts_with('-')
        && !branch.contains("..")
        && !branch.chars().any(|c| c.is_whitespace() || c.is_control())
}

async fn inspect_repo_worktrees(
    cwd: &Path,
) -> Result<(PathBuf, HashMap<String, PathBuf>, HashMap<PathBuf, Option<String>>), String> {
    let mut top = git_workspace::git(cwd);
    top.args(["rev-parse", "--show-toplevel"]);
    let root_str = git_workspace::run(top, GIT_TIMEOUT)
        .await
        .map_err(|err| format!("Not inside a Git repository: {err}"))?;
    let root = tokio::fs::canonicalize(root_str.trim())
        .await
        .unwrap_or_else(|_| PathBuf::from(root_str.trim()));

    let mut list = git_workspace::git(&root);
    list.args(["worktree", "list", "--porcelain"]);
    let raw = git_workspace::run(list, GIT_TIMEOUT)
        .await
        .map_err(|err| format!("git worktree list failed: {err}"))?;
    let mut by_branch = HashMap::new();
    let mut by_path = HashMap::new();
    let mut current_path: Option<PathBuf> = None;
    let mut current_branch: Option<String> = None;
    for line in raw.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if let Some(path) = current_path.take() {
                let canon = tokio::fs::canonicalize(&path).await.unwrap_or(path);
                let branch = current_branch.take();
                if let Some(b) = &branch {
                    by_branch.insert(b.clone(), canon.clone());
                }
                by_path.insert(canon, branch);
            }
            current_branch = None;
        } else if let Some(path) = line.strip_prefix("worktree ") {
            current_path = Some(PathBuf::from(path.trim()));
        } else if let Some(branch_ref) = line.strip_prefix("branch refs/heads/") {
            current_branch = Some(branch_ref.trim().to_owned());
        }
    }
    Ok((root, by_branch, by_path))
}

async fn git_rev_parse(root: &Path, rev: &str) -> Result<String, String> {
    let mut cmd = git_workspace::git(root);
    cmd.args(["rev-parse", "--verify", rev]);
    git_workspace::run(cmd, GIT_TIMEOUT)
        .await
        .map(|s| s.trim().to_owned())
        .map_err(|e| e.to_string())
}

async fn git_commit_count(root: &Path, base: &str, branch: &str) -> u64 {
    let mut cmd = git_workspace::git(root);
    cmd.args(["rev-list", "--count", &format!("{base}..{branch}")]);
    git_workspace::run(cmd, GIT_TIMEOUT)
        .await
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

async fn git_changed_files(root: &Path, base: &str, branch: &str) -> Vec<String> {
    let mut cmd = git_workspace::git(root);
    cmd.args(["diff", "--name-only", &format!("{base}...{branch}")]);
    git_workspace::run(cmd, GIT_TIMEOUT)
        .await
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

async fn git_shortstat(root: &Path, base: &str, branch: &str) -> String {
    let mut cmd = git_workspace::git(root);
    cmd.args(["diff", "--shortstat", &format!("{base}...{branch}")]);
    git_workspace::run(cmd, GIT_TIMEOUT)
        .await
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn is_noisy_diff_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(lower.as_str());
    matches!(
        name,
        "cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "bun.lock"
            | "bun.lockb"
            | "poetry.lock"
            | "uv.lock"
            | "composer.lock"
            | "gemfile.lock"
            | "go.sum"
    ) || lower.ends_with(".min.js")
        || lower.ends_with(".min.css")
        || lower.ends_with(".map")
        || lower.ends_with(".snap")
}

fn diff_section_priority(path: &str) -> u8 {
    let lower = path.to_ascii_lowercase();
    if is_noisy_diff_file(&lower) {
        return 4;
    }
    let is_doc_or_style = lower.ends_with(".md")
        || lower.ends_with(".txt")
        || lower.ends_with(".css")
        || lower.ends_with(".scss")
        || lower.ends_with(".svg");
    if is_doc_or_style {
        return 3;
    }
    let is_test = lower.contains("/tests/")
        || lower.starts_with("tests/")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.ends_with("_test.rs")
        || lower.ends_with("_test.go");
    if is_test { 2 } else { 1 }
}

async fn git_branch_diff(root: &Path, base: &str, branch: &str) -> String {
    let mut stat_cmd = git_workspace::git(root);
    stat_cmd.args(["diff", "--stat", &format!("{base}...{branch}"), "--", "."]);
    let stat_summary = git_workspace::run(stat_cmd, GIT_TIMEOUT)
        .await
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();

    let mut cmd = git_workspace::git(root);
    cmd.args([
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        &format!("{base}...{branch}"),
        "--",
        ".",
    ]);
    match git_workspace::run(cmd, GIT_TIMEOUT).await {
        Ok(diff) => {
            let safe = crate::secret_mask::mask_secrets(&filter_sensitive_diff_hunks(&diff));
            let trimmed = safe.trim();
            if trimmed.is_empty() {
                return "(no committed diff)".into();
            }
            // Split into per-file sections, skip noisy lock/generated files, and
            // prioritize production source diffs so lockfiles never blind the judge.
            let mut sections: Vec<(u8, String, String)> = Vec::new();
            let mut current_path = String::new();
            let mut current_buf = String::new();
            for line in trimmed.lines() {
                if line.starts_with("diff --git ") {
                    if !current_buf.is_empty() {
                        sections.push((
                            diff_section_priority(&current_path),
                            current_path.clone(),
                            std::mem::take(&mut current_buf),
                        ));
                    }
                    current_path = parse_diff_git_b_path(line);
                }
                current_buf.push_str(line);
                current_buf.push('\n');
            }
            if !current_buf.is_empty() {
                sections.push((
                    diff_section_priority(&current_path),
                    current_path,
                    current_buf,
                ));
            }
            let mut skipped_noisy = Vec::new();
            sections.retain(|(prio, path, _)| {
                if *prio >= 4 {
                    skipped_noisy.push(path.clone());
                    false
                } else {
                    true
                }
            });
            sections.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            let mut out = String::new();
            if !stat_summary.is_empty() {
                out.push_str("Diff stat:\n");
                out.push_str(&clip_chars(&stat_summary, 1_500));
                out.push_str("\n\n");
            }
            if !skipped_noisy.is_empty() {
                out.push_str(&format!(
                    "[Skipped lock/generated diffs: {}]\n\n",
                    skipped_noisy.join(", ")
                ));
            }
            let reserve_footer = 300usize;
            let remaining = MAX_CANDIDATE_DIFF_CHARS
                .saturating_sub(out.chars().count())
                .saturating_sub(reserve_footer);
            let section_lens: Vec<usize> = sections
                .iter()
                .map(|(_, _, body)| body.trim().chars().count())
                .collect();
            let allocs = super::allocate_diff_budgets(&section_lens, remaining, 1_600);
            let mut used = 0usize;
            let mut omitted_files = Vec::new();
            for ((_, path, body), target_alloc) in sections.into_iter().zip(allocs) {
                if used >= remaining || target_alloc == 0 {
                    omitted_files.push(path);
                    continue;
                }
                let budget = (remaining - used).min(target_alloc);
                let chunk = clip_chars(body.trim(), budget);
                used += chunk.chars().count() + 2;
                out.push_str(&chunk);
                out.push_str("\n\n");
            }
            if !omitted_files.is_empty() {
                let preview: Vec<&str> = omitted_files.iter().take(12).map(String::as_str).collect();
                let extra = omitted_files.len().saturating_sub(preview.len());
                if extra > 0 {
                    out.push_str(&format!(
                        "[Omitted diffs for {} file(s) due to budget: {}, ... +{} more]\n",
                        omitted_files.len(),
                        preview.join(", "),
                        extra
                    ));
                } else {
                    out.push_str(&format!(
                        "[Omitted diffs for {} file(s) due to budget: {}]\n",
                        omitted_files.len(),
                        preview.join(", ")
                    ));
                }
            }
            clip_chars(out.trim(), MAX_CANDIDATE_DIFF_CHARS)
        }
        _ => "(no committed diff)".into(),
    }
}

async fn git_has_uncommitted(path: &Path) -> bool {
    let mut cmd = git_workspace::git(path);
    cmd.args(["status", "--porcelain"]);
    git_workspace::run(cmd, GIT_TIMEOUT)
        .await
        .is_ok_and(|s| !s.trim().is_empty())
}

async fn run_verify_command(
    cwd: &Path,
    worktree_root: &Path,
    command: &str,
    timeout: Duration,
    platform: Option<&HostPlatform>,
    cancel: &CancellationToken,
) -> VerifyOutcome {
    let started = Instant::now();
    let (mut cmd, _isolated_temp) = match platform {
        Some(platform) => {
            match platform
                .prepare_isolated_command(command, cwd, &[worktree_root.to_path_buf()])
                .await
            {
                Ok((mut c, temp)) => {
                    #[cfg(unix)]
                    c.process_group(0);
                    (c, temp)
                }
                Err(error) => {
                    return VerifyOutcome {
                        passed: false,
                        exit_code: None,
                        duration_ms: started.elapsed().as_millis() as u64,
                        zero_test_false_pass: false,
                        hides_failure: false,
                        timed_out: false,
                        output_excerpt: format!(
                            "Verification blocked ({}): {}",
                            error.code, error.reason
                        ),
                    };
                }
            }
        }
        None => {
            return VerifyOutcome {
                passed: false,
                exit_code: None,
                duration_ms: started.elapsed().as_millis() as u64,
                zero_test_false_pass: false,
                hides_failure: false,
                timed_out: false,
                output_excerpt:
                    "Verification blocked (isolation_unavailable): HostPlatform is unavailable."
                        .into(),
            };
        }
    };
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            return VerifyOutcome {
                passed: false,
                exit_code: None,
                duration_ms: started.elapsed().as_millis() as u64,
                zero_test_false_pass: false,
                hides_failure: false,
                timed_out: false,
                output_excerpt: format!("Failed to spawn command: {error}"),
            };
        }
    };
    struct ProcessGroupGuard(Option<u32>);
    impl Drop for ProcessGroupGuard {
        fn drop(&mut self) {
            kill_process_group(self.0.take());
        }
    }
    let pid = child.id();
    let mut pgid_guard = ProcessGroupGuard(pid);
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    const MAX_CAPTURE_BYTES: usize = 256 * 1024;

    let run_bounded = async {
        let out_fut = read_tail_bounded(stdout, MAX_CAPTURE_BYTES);
        let err_fut = read_tail_bounded(stderr, MAX_CAPTURE_BYTES);
        let wait_fut = child.wait();
        let (out, err, status) = tokio::join!(out_fut, err_fut, wait_fut);
        Ok::<_, std::io::Error>((status?, out?, err?))
    };

    let output = tokio::select! {
        _ = cancel.cancelled() => {
            kill_process_group(pgid_guard.0.take());
            let _ = child.kill().await;
            let _ = child.wait().await;
            return VerifyOutcome {
                passed: false,
                exit_code: None,
                duration_ms: started.elapsed().as_millis() as u64,
                zero_test_false_pass: false,
                hides_failure: false,
                timed_out: false,
                output_excerpt: "Verification cancelled.".into(),
            };
        }
        res = tokio::time::timeout(timeout, run_bounded) => res,
    };

    kill_process_group(pgid_guard.0.take());
    let duration_ms = started.elapsed().as_millis() as u64;
    match output {
        Ok(Ok((status, out, err))) => {
            let mut combined = String::from_utf8_lossy(&out).into_owned();
            if !err.is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&String::from_utf8_lossy(&err));
            }
            let exit_code = status.code();
            let zero_test = status.success() && is_zero_test_false_pass(command, &combined);
            let hides_failure = status.success()
                && super::shell_hides_failure_with_files(
                    command,
                    &std::collections::BTreeSet::new(),
                    true,
                );
            let passed = status.success() && !zero_test && !hides_failure;
            // Keep the tail of output (where test summaries & errors live).
            let excerpt = tail_chars(combined.trim(), MAX_VERIFY_OUTPUT_CHARS);
            VerifyOutcome {
                passed,
                exit_code,
                duration_ms,
                zero_test_false_pass: zero_test,
                hides_failure,
                timed_out: false,
                output_excerpt: excerpt,
            }
        }
        Ok(Err(error)) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            VerifyOutcome {
                passed: false,
                exit_code: None,
                duration_ms,
                zero_test_false_pass: false,
                hides_failure: false,
                timed_out: false,
                output_excerpt: format!("Verification I/O error: {error}"),
            }
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            VerifyOutcome {
                passed: false,
                exit_code: None,
                duration_ms,
                zero_test_false_pass: false,
                hides_failure: false,
                timed_out: true,
                output_excerpt: format!("Verification command timed out after {}s.", timeout.as_secs()),
            }
        }
    }
}

async fn read_tail_bounded<R: tokio::io::AsyncRead + Unpin>(
    reader: Option<R>,
    max_bytes: usize,
) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let Some(mut reader) = reader else {
        return Ok(Vec::new());
    };
    let mut ring = std::collections::VecDeque::with_capacity(max_bytes.min(16 * 1024));
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        let slice = if n >= max_bytes {
            ring.clear();
            &buf[n - max_bytes..]
        } else {
            let overflow = ring.len().saturating_add(n).saturating_sub(max_bytes);
            if overflow > 0 {
                ring.drain(..overflow);
            }
            &buf[..n]
        };
        ring.extend(slice.iter().copied());
    }
    Ok(ring.into_iter().collect())
}

#[cfg(unix)]
fn kill_process_group(pid: Option<u32>) {
    if let Some(pid) = pid {
        // SAFETY: negative pid targets the isolated process group led by our child.
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn kill_process_group(_pid: Option<u32>) {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JudgeDecision {
    NoneRejected,
    Candidate(usize),
}

fn clean_judge_token(raw: &str) -> &str {
    raw.trim()
        .trim_matches(|character: char| {
            character.is_whitespace()
                || matches!(
                    character,
                    '`' | '*' | '_' | '"' | '\'' | '[' | ']' | '.' | ',' | ':' | ';' | '：'
                )
        })
        .trim()
}

fn strip_judge_suffix(raw: &str) -> &str {
    let mut head = raw;
    for sep in [" — ", " – ", " - ", "—", "–", "(", ": ", "：", ". ", ", "] {
        if let Some(before) = head.split(sep).next() {
            head = before;
        }
    }
    clean_judge_token(head)
}

fn resolve_judge_verdict(verdict: &str, reports: &[CandidateReport]) -> Option<JudgeDecision> {
    let raw = parse_judge_winner(verdict)?;
    let primary = strip_judge_suffix(raw);
    let primary_candidate = primary
        .get(..10)
        .filter(|prefix| prefix.eq_ignore_ascii_case("candidate "))
        .map(|_| clean_judge_token(&primary[10..]))
        .unwrap_or(primary);
    let first_word = primary_candidate
        .split_whitespace()
        .next()
        .map(clean_judge_token)
        .unwrap_or("");

    let match_exact = |needle: &str| -> Option<usize> {
        if needle.is_empty() {
            return None;
        }
        let mut matched: Option<usize> = None;
        for (idx, report) in reports.iter().enumerate() {
            if report.label.eq_ignore_ascii_case(needle)
                || report.branch.eq_ignore_ascii_case(needle)
            {
                if matched.is_some() {
                    return None;
                }
                matched = Some(idx);
            }
        }
        matched
    };

    if let Some(idx) = match_exact(raw)
        .or_else(|| match_exact(primary))
        .or_else(|| match_exact(primary_candidate))
    {
        return Some(JudgeDecision::Candidate(idx));
    }

    let is_none_token = |token: &str| token.eq_ignore_ascii_case("none");
    if is_none_token(raw)
        || is_none_token(primary)
        || is_none_token(primary_candidate)
        || is_none_token(first_word)
    {
        return Some(JudgeDecision::NoneRejected);
    }

    None
}

fn unwrap_whole_response_fence(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let first_line_end = trimmed.find('\n')?;
    let first_line = trimmed[..first_line_end].trim();
    let marker = if first_line.starts_with("```") {
        '`'
    } else if first_line.starts_with("~~~") {
        '~'
    } else {
        return None;
    };
    let open_len = first_line.chars().take_while(|&c| c == marker).count();
    let info = &first_line[open_len..];
    if marker == '`' && info.contains('`') {
        return None;
    }
    let after_first = &trimmed[first_line_end + 1..];
    let last_nl = after_first.rfind('\n')?;
    let last_line = after_first[last_nl + 1..].trim();
    let close_len = last_line.chars().take_while(|&c| c == marker).count();
    if close_len < open_len || !last_line[close_len..].trim().is_empty() {
        return None;
    }
    let inner = &after_first[..last_nl];
    // Reject if an earlier closing fence terminates the outer block mid-reply.
    let mut nested = false;
    for line in inner.lines() {
        let t = line.trim();
        let len = t.chars().take_while(|&c| c == marker).count();
        if len >= open_len && t[len..].trim().is_empty() {
            nested = true;
            break;
        }
    }
    if nested {
        return None;
    }
    Some(inner)
}

fn scan_judge_winner(verdict: &str) -> Option<&str> {
    let mut in_fence: Option<(char, usize)> = None;
    let mut found: Option<&str> = None;
    for line in verdict.lines() {
        let leading = line.trim_start();
        let fence_marker = if leading.starts_with("```") {
            Some('`')
        } else if leading.starts_with("~~~") {
            Some('~')
        } else {
            None
        };
        if let Some(ch) = fence_marker {
            let rest = leading.trim_start_matches(ch);
            let fence_len = leading.len() - rest.len();
            match in_fence {
                None => {
                    let is_inline = if ch == '`' {
                        rest.contains('`')
                    } else {
                        rest.contains(&"~".repeat(fence_len))
                    };
                    if !is_inline {
                        in_fence = Some((ch, fence_len));
                    }
                }
                Some((open_ch, open_len))
                    if open_ch == ch && fence_len >= open_len && rest.trim().is_empty() =>
                {
                    in_fence = None;
                }
                Some(_) => {}
            }
            continue;
        }
        if in_fence.is_some() {
            continue;
        }
        if leading.starts_with('>') {
            continue;
        }
        // Judge replies often wrap the verdict in Markdown (`**WINNER**: label`,
        // headings, bullets, full-width `WINNER：label`), so normalize prefix cleanly.
        let trimmed = leading
            .trim()
            .trim_start_matches(['-', '*', '#', '_', '`', ' '])
            .trim();
        let Some(after_word) = trimmed
            .get(..6)
            .filter(|prefix| prefix.eq_ignore_ascii_case("winner"))
            .map(|_| &trimmed[6..])
        else {
            continue;
        };
        let after_deco = after_word.trim_start_matches(['*', '_', '`', ' ']);
        let Some(rest) = after_deco
            .strip_prefix(':')
            .or_else(|| after_deco.strip_prefix('：'))
        else {
            continue;
        };
        let candidate = clean_judge_token(rest);
        if !candidate.is_empty() {
            found = Some(candidate);
        }
    }
    found
}

fn parse_judge_winner(verdict: &str) -> Option<&str> {
    scan_judge_winner(verdict)
        .or_else(|| unwrap_whole_response_fence(verdict).and_then(scan_judge_winner))
}

fn tail_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        text.to_owned()
    } else {
        let skipped = count - max;
        format!("...(truncated)\n{}", text.chars().skip(skipped).collect::<String>())
    }
}
