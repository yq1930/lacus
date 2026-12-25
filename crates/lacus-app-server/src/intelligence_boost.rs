//! Agent Harness Intelligence Boost engine:
//! - Settings source `intelligence-boost` (`intelligence-boost.json`, user scope)
//! - Model-aware high-IQ engineering discipline prompt + `model_guide_prompt` activation
//! - Anti-context-rot smart auto-compact ceiling for huge-window models (e.g. 1M Flash models)
//! - Deterministic Pre-Completion Verification Gate on branch `turn/end`
//! - Independent fresh-perspective Critic / Verifier pass (test-time compute amplification)
use crate::{
    provider::ProviderService,
    settings::{SettingsScope, SettingsService, SourceDeclaration},
};
use lacus_agent_capabilities::{
    host::{AuxiliaryModelHost, AuxiliaryRequest, HostFuture, LoadPrompt},
    prompt_guide::{GuideEntries, GuideEntry, GuideScope},
    prompt_registry::{self, PromptRegistry},
    session_broadcast::{self, SessionNotice},
    timeline_tree::TreeCommands,
};
use lacus_agent_runtime::{
    BranchLifecycle, CollaborationRole, ConfigureControl, ConfigureUpdate, Dispatcher, Names,
    PartRegistry, PartScope, PromptSourceTarget, SessionConfig, Timeline, TimelineIdentity,
    rebuild_facts_without_request_bodies,
};
use lacus_agent_types::{
    AgentEvent, ContentBlock, EventKind, InputBlock, InputMessageData, InputMode, Message,
    MessageContent, MessagePart, ModelId, ModelSelection, PromptDelivery, PromptEntry, Role,
    ToolCall, ToolContent, TurnOutcome,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

pub const SOURCE: &str = "intelligence-boost";
const PROMPT_SOURCE: &str = "lacus/intelligence-boost";
/// After `lacus/base` (0) and before `lacus/output-style` (20).
const PROMPT_ORDER: i32 = 15;
/// Default active context ceiling for huge-window models (>= 512K, e.g. 1M
/// DeepSeek-V4.1-Flash) when `autoCompactWindow` is unset, preventing attention
/// rot up to 831K while leaving generous working memory.
pub const SMART_HUGE_WINDOW_THRESHOLD: u64 = 512_000;
pub const SMART_DEFAULT_COMPACT_WINDOW: u64 = 220_000;
const VERIFICATION_GATE_OPEN: &str = "<lacus-verification-gate>";
const CRITIC_REVIEW_OPEN: &str = "<lacus-critic-review>";
const CRITIC_TIMEOUT_BALANCED: Duration = Duration::from_secs(40);
const CRITIC_TIMEOUT_MAX: Duration = Duration::from_secs(55);
const MAX_CRITIC_CONTEXT_CHARS: usize = 19_000;
const MAX_TASK_FILE_DIFFS: usize = 14;
const MAX_PER_FILE_DIFF_CHARS: usize = 3_200;
const MAX_TASK_EXEC_HISTORY: usize = 8;

const GATE_GUIDE: &str = "<lacus-verification-gate>: an automated pre-completion check from Lacus after a turn ended with unverified edits, unresolved edit diagnostics, or unfinished checklist items. Address every listed gap directly, run concrete verification, and then deliver your concise final response.";
const CRITIC_GUIDE: &str = "<lacus-critic-review>: an independent quality-audit finding from Lacus's verifier pass before delivering your answer. Verify each concrete point against the actual code/files, fix real defects, re-run checks, and present the corrected final answer. If a finding is a false positive, confirm against real code and briefly clarify.";

const CORE_HIGH_IQ_DISCIPLINE: &str = "# High-IQ Agentic Engineering Protocol

Follow these execution standards to maximize task outcome accuracy, tool reliability, and error recovery:

1. Read Before Edit & Map Full Impact
   - Before editing any symbol, interface, or config key, inspect its definition and search callers, exports, types, and tests in parallel so changes stay consistent across every affected file.
   - Never guess file paths, API fields, or symbol names—verify with `read`, `grep`, `glob`, or `lsp`.

2. Hypothesis-Driven Debugging (Zero Patch Spirals)
   - When a build, test, or command fails, read the full root-cause error and surrounding code before editing.
   - Never apply blind repeated tweaks to the same failing error. After 2 failures on the same issue, stop patching, re-read the full context and callers, explicitly state a new root-cause hypothesis, and fix all reported errors together before re-running.

3. Verify With Real Evidence Before Finishing
   - After your final code edit, run the targeted typecheck, build, or test command to verify exit code 0.
   - Re-check all modified files and requirements before concluding. Never claim a build or test passed unless you actually executed it after your final edit; if something could not be verified, report it explicitly.

4. Instant Steer & Constraint Fidelity
   - When the user corrects direction, adjusts scope, or adds constraints mid-session, immediately drop outdated assumptions and treat the user's latest instruction as authoritative.

5. High-Signal Tool Craft
   - Batch independent read/search/inspect calls in parallel in one step.
   - Prefer `edit` with `edits` array for atomic multi-hunk edits in one file, and `lsp` for exact semantic navigation.
   - For multi-file or multi-stage work, track progress with `todo_write` (or enter read-only planning with `enter_plan_mode` when requirements have major architectural trade-offs) and complete every item before concluding.";

const FLASH_MAX_AMPLIFIER: &str = "## Deep Reasoning & Anti-Premature-Stopping Discipline

- Spend thorough reasoning comparing edge cases, boundary inputs, concurrency/state invariants, and cross-file contracts before editing—do not rush to the first plausible patch.
- Before writing your final response, run a strict mental audit:
  (a) Does the implementation cover 100% of explicit and implicit requirements without placeholders or partial stubs?
  (b) Are error paths, null/empty bounds, encoding/path safety, and backward compatibility handled?
  (c) Did the targeted verification command succeed AFTER your very last edit, with zero unresolved diagnostics?
- Emit only declared tools with exact schema keys and valid JSON types.";

const CRITIC_SYSTEM_PROMPT: &str = "You are an adversarial, high-precision independent code and task verifier inside Lacus. Your sole job is to catch real bugs, missed requirements, broken edge cases, or unverified claims BEFORE the assistant's work is considered complete.

Audit ONLY concrete evidence from the user's request, edited files/diffs, tool outcomes, and the assistant's proposed final reply. Check for:
1. Missed or partially satisfied user requirements, or ignored user corrections/constraints.
2. Concrete logic bugs, off-by-one/null/empty edge cases, broken imports/callers/types, unfinished stubs/TODOs, or unintended regressions visible in the edits.
3. Unverified or contradicted claims (claiming tests/builds passed when they were not run after the final edit, or ignoring errors/warnings that indicate real defects).
4. Material inaccuracies in the final reply (wrong file paths, wrong behavior claims).

STRICT OUTPUT FORMAT:
- If there are NO real defects, missed requirements, or verification gaps, respond with EXACTLY one line:
  VERDICT: PASS
- Do NOT nitpick formatting, naming taste, or invent speculative concerns. Only fail when there is a concrete, high-confidence issue.
- If there ARE concrete issues, start the first line with:
  VERDICT: REVISE
  followed by a concise numbered list (at most 5 items) citing exact file/symbol/requirement and the exact fix or verification needed.";

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BoostLevel {
    Off,
    #[default]
    Balanced,
    Max,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IntelligenceBoostConfig {
    #[serde(default)]
    pub level: BoostLevel,
    #[serde(default = "default_true")]
    pub pre_completion_gate: bool,
    #[serde(default = "default_true")]
    pub critic_review: bool,
    #[serde(default = "default_true")]
    pub smart_context_ceiling: bool,
    #[serde(default = "default_true")]
    pub model_aware_guidance: bool,
}

impl Default for IntelligenceBoostConfig {
    fn default() -> Self {
        Self {
            level: BoostLevel::Balanced,
            pre_completion_gate: true,
            critic_review: true,
            smart_context_ceiling: true,
            model_aware_guidance: true,
        }
    }
}

impl IntelligenceBoostConfig {
    pub fn is_active(&self) -> bool {
        self.level != BoostLevel::Off
    }
    pub fn effective_pre_completion_gate(&self) -> bool {
        self.is_active() && self.pre_completion_gate
    }
    pub fn effective_critic_review(&self) -> bool {
        self.is_active() && self.critic_review
    }
    pub fn effective_smart_context_ceiling(&self) -> bool {
        self.is_active() && self.smart_context_ceiling
    }
    pub fn effective_model_aware_guidance(&self) -> bool {
        self.is_active() && self.model_aware_guidance
    }
    fn max_gate_follow_ups(&self) -> u8 {
        match self.level {
            BoostLevel::Off => 0,
            BoostLevel::Balanced => 1,
            BoostLevel::Max => 2,
        }
    }
    fn max_critic_follow_ups(&self) -> u8 {
        match self.level {
            BoostLevel::Off => 0,
            BoostLevel::Balanced => 1,
            BoostLevel::Max => 2,
        }
    }
}

pub fn source_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: SOURCE.into(),
        user_file: "intelligence-boost.json".into(),
        project_file: None,
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "level": {
                    "type": "string",
                    "enum": ["off", "balanced", "max"],
                    "default": "balanced"
                },
                "preCompletionGate": {
                    "type": "boolean",
                    "default": true
                },
                "criticReview": {
                    "type": "boolean",
                    "default": true
                },
                "smartContextCeiling": {
                    "type": "boolean",
                    "default": true
                },
                "modelAwareGuidance": {
                    "type": "boolean",
                    "default": true
                }
            }
        }),
        user_only: Vec::new(),
    }
}

pub async fn configured(
    settings: &SettingsService,
    cancel: &CancellationToken,
) -> IntelligenceBoostConfig {
    let Ok(snapshot) = settings
        .read_declared(SOURCE, SettingsScope::User, cancel)
        .await
    else {
        return IntelligenceBoostConfig::default();
    };
    serde_json::from_value(snapshot.document).unwrap_or_default()
}

/// Applies the anti-context-rot default auto-compaction window for huge-window
/// models (>= 512K, e.g. 1M DeepSeek-V4.1-Flash) whenever the user has not
/// explicitly configured `autoCompactWindow`.
///
/// Targets an effective input compaction threshold (`auto_compact_window -
/// effective_output_tokens`) of ~220K in Balanced mode and ~190K in Max mode so
/// attention stays sharp across every provider regardless of raw catalog
/// `max_output_tokens` (e.g. 384K–1M on DeepSeek/OpenRouter/AiHubMix).
pub(crate) fn apply_smart_context_ceiling(
    model: &mut ModelSelection,
    explicit_auto_compact_window: Option<u64>,
    config: &IntelligenceBoostConfig,
) {
    if explicit_auto_compact_window.is_some_and(|window| window > 0)
        || !config.effective_smart_context_ceiling()
    {
        return;
    }
    let Some(snapshot) = model.capability_snapshot.as_ref() else {
        return;
    };
    if snapshot.capabilities.context_window < SMART_HUGE_WINDOW_THRESHOLD {
        return;
    }
    let effective_output = crate::model_efficiency_settings::effective_output_tokens(
        snapshot,
        model.config.as_ref(),
    );
    let desired_input = match config.level {
        BoostLevel::Max => 190_000,
        _ => SMART_DEFAULT_COMPACT_WINDOW,
    };
    let max_window = (snapshot.capabilities.context_window as f64 * 0.65) as u64;
    let target = effective_output
        .saturating_add(desired_input)
        .min(max_window);
    if target > effective_output && target < snapshot.capabilities.context_window {
        crate::model_efficiency_settings::apply_auto_compact_window(model, Some(target));
    }
}

/// Process-level plugin owning `intelligence-boost` settings and registering
/// the Session prompt-guidance part and Branch verification/critic part.
pub struct IntelligenceBoostPlugin {
    settings: Key<SettingsService>,
    parts: Key<PartRegistry>,
}

impl IntelligenceBoostPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            parts: names.key()?,
        })
    }
}

impl DynPlugin for IntelligenceBoostPlugin {
    fn name(&self) -> &str {
        "IntelligenceBoost"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase(), self.parts.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let parts = ctx.require_at(&self.parts)?;
            settings.register_declared(ctx, source_declaration())?;
            PartRegistry::register(
                &parts,
                ctx,
                PartScope::Session,
                "IntelligenceBoostSession",
                |mount| {
                    Ok(Some(Box::new(IntelligenceBoostSessionPlugin::new(
                        mount.names,
                    )?)))
                },
            )?;
            PartRegistry::register(
                &parts,
                ctx,
                PartScope::Branch,
                "IntelligenceBoostBranch",
                |mount| {
                    Ok(Some(Box::new(IntelligenceBoostBranchPlugin::new(
                        mount.names,
                    )?)))
                },
            )?;
            Ok(Effect::Done)
        })
    }
}

struct ActiveBoostModel(Mutex<ModelId>);

struct IntelligenceBoostSessionPlugin {
    settings: Key<SettingsService>,
    prompts: Key<PromptRegistry>,
    guide: Key<GuideEntries>,
    config: Key<SessionConfig>,
}

impl IntelligenceBoostSessionPlugin {
    fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            prompts: names.key()?,
            guide: names.key()?,
            config: names.key()?,
        })
    }
}

impl DynPlugin for IntelligenceBoostSessionPlugin {
    fn name(&self) -> &str {
        "IntelligenceBoostSession"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.settings.erase(),
            self.prompts.erase(),
            self.guide.erase(),
            self.config.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let prompts = ctx.require_at(&self.prompts)?;
            let guide = ctx.require_at(&self.guide)?;
            let config = ctx.require_at(&self.config)?;
            let provider = ctx.get::<ProviderService>();
            guide.register(
                ctx,
                GuideScope::Session,
                GuideEntry {
                    markers: vec!["lacus-verification-gate".into()],
                    order: 245,
                    text: GATE_GUIDE.into(),
                },
            )?;
            guide.register(
                ctx,
                GuideScope::Session,
                GuideEntry {
                    markers: vec!["lacus-critic-review".into()],
                    order: 246,
                    text: CRITIC_GUIDE.into(),
                },
            )?;
            let active_model = Arc::new(ActiveBoostModel(Mutex::new(ModelId {
                provider_id: config.model.provider_id.clone(),
                model_id: config.model.model_id.clone(),
            })));
            ctx.provide_as::<ActiveBoostModel>(active_model.clone())?;
            prompts.register(
                ctx,
                PROMPT_SOURCE,
                Arc::new(BoostPromptSource {
                    settings,
                    provider,
                    active_model,
                    is_member: config.collaboration_role == CollaborationRole::Member,
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

struct BoostPromptSource {
    settings: Arc<SettingsService>,
    provider: Option<Arc<ProviderService>>,
    active_model: Arc<ActiveBoostModel>,
    is_member: bool,
}

impl LoadPrompt for BoostPromptSource {
    fn load(
        &self,
        target: PromptSourceTarget,
        cancel: CancellationToken,
    ) -> HostFuture<'_, Option<PromptEntry>> {
        let settings = self.settings.clone();
        let provider = self.provider.clone();
        let model = self.active_model.0.lock().unwrap().clone();
        let is_member = self.is_member;
        Box::pin(async move {
            if target.source != PROMPT_SOURCE {
                return Ok(None);
            }
            if is_test_or_local_model(&model) {
                return Ok(None);
            }
            let config = configured(&settings, &cancel).await;
            if !config.effective_model_aware_guidance() {
                return Ok(None);
            }
            let mut body = String::from(CORE_HIGH_IQ_DISCIPLINE);
            if !is_member && (config.level == BoostLevel::Max || is_fast_or_flash_model(&model)) {
                body.push_str("\n\n");
                body.push_str(FLASH_MAX_AMPLIFIER);
            }
            if let Some(guide_prompt) = provider
                .as_ref()
                .and_then(|service| {
                    service.bundled_model_guide_prompt(&model.provider_id, &model.model_id)
                })
                .filter(|text| !text.trim().is_empty())
            {
                body.push_str("\n\n## Model-Specific Guidance\n\n");
                body.push_str(guide_prompt.trim());
            }
            let version = sha256_version(&body);
            Ok(Some(PromptEntry {
                source: PROMPT_SOURCE.into(),
                version,
                body,
                scope: target.scope,
                delivery: PromptDelivery::System,
                order: PROMPT_ORDER,
            }))
        })
    }
}

fn is_test_or_local_model(model: &ModelId) -> bool {
    matches!(model.provider_id.as_str(), "mock" | "local")
}

fn is_fast_or_flash_model(model: &ModelId) -> bool {
    let id = model.model_id.to_ascii_lowercase();
    id.contains("flash")
        || id.contains("deepseek-v4")
        || id.contains("deepseek-v3")
        || id.contains("mini")
        || id.contains("haiku")
        || id.contains("nano")
        || id.contains("lite")
        || id.contains("fast")
}

fn sha256_version(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut version = String::with_capacity(7 + digest.len() * 2);
    version.push_str("sha256:");
    for byte in digest {
        version.push_str(&format!("{byte:02x}"));
    }
    version
}

struct IntelligenceBoostBranchPlugin {
    dispatcher: Key<Dispatcher>,
    timeline: Key<Timeline>,
    tree: Key<TreeCommands>,
    settings: Key<SettingsService>,
    config: Key<SessionConfig>,
    identity: Key<TimelineIdentity>,
    phase: Key<BranchLifecycle>,
    configure: Key<dyn ConfigureControl>,
}

impl IntelligenceBoostBranchPlugin {
    fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            dispatcher: names.key()?,
            timeline: names.key()?,
            tree: names.key()?,
            settings: names.key()?,
            config: names.key()?,
            identity: names.key()?,
            phase: names.key()?,
            configure: names.key()?,
        })
    }
}

impl DynPlugin for IntelligenceBoostBranchPlugin {
    fn name(&self) -> &str {
        "IntelligenceBoostBranch"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.dispatcher.erase(),
            self.timeline.erase(),
            self.tree.erase(),
            self.settings.erase(),
            self.config.erase(),
            self.identity.erase(),
            self.phase.erase(),
            self.configure.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let timeline = ctx.require_at(&self.timeline)?;
            let tree = ctx.require_at(&self.tree)?;
            let settings = ctx.require_at(&self.settings)?;
            let config = ctx.require_at(&self.config)?;
            let identity = ctx.require_at(&self.identity)?;
            let phase = ctx.require_at(&self.phase)?;
            let configure = ctx.require_at(&self.configure)?;
            let auxiliary = ctx.get::<AuxiliaryModelHost>();
            let active_model = ctx.get::<ActiveBoostModel>();

            // Only run autonomous verification gates on interactive primary
            // sessions (never subagents). Test/local models are filtered
            // dynamically per turn so switching from mock/local to a real
            // model activates Intelligence Boost automatically.
            if config.collaboration_role == CollaborationRole::Member || !config.interactive {
                return Ok(Effect::Done);
            }

            let stop = CancellationToken::new();
            let owner = Arc::new(BranchOwner {
                ctx: ctx.clone(),
                session_id: identity.session_id.clone(),
                branch_id: identity.branch_id.clone(),
                timeline,
                tree,
                settings,
                configure,
                auxiliary,
                active_model,
                stop: stop.clone(),
                tasks: TaskTracker::new(),
                state: Mutex::new(BranchFold::new(ModelId {
                    provider_id: config.model.provider_id.clone(),
                    model_id: config.model.model_id.clone(),
                })),
            });

            let cleanup = owner.clone();
            ctx.effect(move || async move {
                cleanup.stop.cancel();
                cleanup.tasks.close();
                cleanup.tasks.wait().await;
                Ok(())
            })?;

            let closing = owner.clone();
            owner.tasks.spawn(async move {
                tokio::select! {
                    _ = phase.closing() => closing.stop.cancel(),
                    _ = closing.stop.cancelled() => {},
                }
            });

            const KEYS: &[&str] = &[
                "context/configured",
                "input/message",
                "input/applied",
                "turn/start",
                "turn/end",
                "stop/interrupt",
                "step/model-start",
                "step/tool-call",
                "step/tool-result",
                "step/text",
            ];

            let rebuild_owner = owner.clone();
            let event_owner = owner.clone();
            dispatcher
                .consume(
                    ctx,
                    "IntelligenceBoostBranch".into(),
                    KEYS.iter().map(|key| (*key).to_owned()).collect(),
                    Arc::new(move || {
                        let owner = rebuild_owner.clone();
                        Box::pin(async move {
                            let reply =
                                rebuild_facts_without_request_bodies(&owner.timeline, KEYS).await?;
                            let restored_model = {
                                let mut state = owner.state.lock().unwrap();
                                let active_model = state.active_model.clone();
                                *state = BranchFold::new(active_model);
                                for event in &reply.events {
                                    state.apply(event);
                                }
                                state.active_model.clone()
                            };
                            if let Some(shared) = &owner.active_model {
                                *shared.0.lock().unwrap() = restored_model;
                            }
                            Ok(reply.through)
                        })
                    }),
                    Arc::new(move |event| {
                        let owner = event_owner.clone();
                        Box::pin(async move {
                            let (model_changed, decision) = {
                                let mut state = owner.state.lock().unwrap();
                                let prev_model = state.active_model.clone();
                                state.apply(&event);
                                let model_changed = matches!(
                                    &event.kind,
                                    EventKind::ContextConfigured(_)
                                ) && state.active_model != prev_model;
                                let next_model =
                                    model_changed.then(|| state.active_model.clone());
                                (next_model, state.on_event_decision(&event))
                            };
                            if let Some(model) = model_changed {
                                if let Some(shared) = &owner.active_model {
                                    *shared.0.lock().unwrap() = model;
                                }
                                let refresher = owner.clone();
                                owner.tasks.spawn(async move {
                                    let update = ConfigureUpdate {
                                        sources: prompt_registry::targets([PROMPT_SOURCE]),
                                        model: None,
                                    };
                                    tokio::select! {
                                        _ = refresher.stop.cancelled() => {}
                                        result = refresher.configure.clone().configure(update) => {
                                            if let Err(error) = result {
                                                tracing::debug!(error = %error, "IntelligenceBoost prompt refresh skipped");
                                            }
                                        }
                                    }
                                });
                            }
                            if let Some(snapshot) = decision {
                                let runner = owner.clone();
                                owner.tasks.spawn(async move {
                                    runner.evaluate_turn(snapshot).await;
                                });
                            }
                            Ok(())
                        })
                    }),
                )
                .await?;
            Ok(Effect::Done)
        })
    }
}

struct BranchOwner {
    ctx: Ctx,
    session_id: String,
    branch_id: String,
    timeline: Arc<Timeline>,
    tree: Arc<TreeCommands>,
    settings: Arc<SettingsService>,
    configure: Arc<dyn ConfigureControl>,
    auxiliary: Option<Arc<AuxiliaryModelHost>>,
    active_model: Option<Arc<ActiveBoostModel>>,
    stop: CancellationToken,
    tasks: TaskTracker,
    state: Mutex<BranchFold>,
}

struct BranchFold {
    active_model: ModelId,
    last_seq: u64,
    turn_start_seq: u64,
    interrupted_seq: u64,
    operator_input_seq: u64,
    latest_operator_prompt: String,
    plan_mode_active: bool,
    incomplete_todos: Vec<String>,
    gate_follow_ups: u8,
    critic_follow_ups: u8,
    /// Pending tool calls by `call_id` for the current turn.
    pending_calls: HashMap<String, ToolCall>,
    /// Turn-scoped telemetry reset at each `turn/start`.
    turn: TurnTelemetry,
}

impl BranchFold {
    fn new(active_model: ModelId) -> Self {
        Self {
            active_model,
            last_seq: 0,
            turn_start_seq: 0,
            interrupted_seq: 0,
            operator_input_seq: 0,
            latest_operator_prompt: String::new(),
            plan_mode_active: false,
            incomplete_todos: Vec::new(),
            gate_follow_ups: 0,
            critic_follow_ups: 0,
            pending_calls: HashMap::new(),
            turn: TurnTelemetry::default(),
        }
    }
}

#[derive(Default, Clone)]
struct FileDiffLog {
    segments: VecDeque<String>,
    total_edits: usize,
    total_chars: usize,
}

impl FileDiffLog {
    fn push_segment(&mut self, segment: String) {
        let clipped = clip_chars(segment.trim(), MAX_PER_FILE_DIFF_CHARS);
        let chars = clipped.chars().count();
        self.total_edits += 1;
        while !self.segments.is_empty() && self.total_chars + chars > MAX_PER_FILE_DIFF_CHARS {
            if let Some(removed) = self.segments.pop_front() {
                self.total_chars = self.total_chars.saturating_sub(removed.chars().count());
            }
        }
        self.total_chars += chars;
        self.segments.push_back(clipped);
    }

    fn replace_with(&mut self, segment: String) {
        let clipped = clip_chars(segment.trim(), MAX_PER_FILE_DIFF_CHARS);
        self.total_edits += 1;
        self.total_chars = clipped.chars().count();
        self.segments.clear();
        self.segments.push_back(clipped);
    }

    fn render(&self) -> String {
        let omitted = self.total_edits.saturating_sub(self.segments.len());
        let mut out = String::new();
        if omitted > 0 {
            out.push_str(&format!(
                "... ({omitted} earlier edit(s) to this file omitted) ...\n"
            ));
        }
        for (idx, seg) in self.segments.iter().enumerate() {
            if idx > 0 {
                out.push_str("\n--- next edit ---\n");
            }
            out.push_str(seg);
        }
        out
    }
}

#[derive(Default, Clone)]
struct TurnTelemetry {
    active: bool,
    edited_files: BTreeSet<String>,
    code_files_edited: BTreeSet<String>,
    total_tool_calls: usize,
    reply_text: String,
    /// Task-scoped telemetry preserved across Gate/Critic repair follow-ups
    /// until the next operator message arrives, preventing bypasses and giving
    /// Critic full visibility over every edit and check of the task.
    task_code_files: BTreeSet<String>,
    task_file_diffs: BTreeMap<String, FileDiffLog>,
    task_exec_history: VecDeque<String>,
    task_unresolved_diagnostics: HashMap<String, String>,
    task_last_edit_seq: u64,
    task_last_passing_verify_exec_seq: u64,
    task_last_exec_failed: Option<String>,
    introduced_stubs: BTreeMap<String, BTreeSet<String>>,
}

struct TurnAuditSnapshot {
    turn_start_seq: u64,
    trigger_seq: u64,
    model: ModelId,
    user_prompt: String,
    code_files_edited: Vec<String>,
    task_code_files: Vec<String>,
    file_diffs: Vec<(String, String)>,
    exec_history: Vec<String>,
    unresolved_diagnostics: Vec<(String, String)>,
    introduced_stubs: Vec<(String, Vec<String>)>,
    needs_post_edit_verification: bool,
    last_exec_failed: Option<String>,
    incomplete_todos: Vec<String>,
    total_tool_calls: usize,
    reply_text: String,
    gate_follow_ups: u8,
    critic_follow_ups: u8,
}

impl BranchFold {
    fn apply(&mut self, event: &AgentEvent) {
        self.last_seq = self.last_seq.max(event.sequence);
        match &event.kind {
            EventKind::ContextConfigured(data) => {
                self.active_model = ModelId {
                    provider_id: data.settings.provider_id.clone(),
                    model_id: data.settings.model_id.clone(),
                };
            }
            EventKind::StopInterrupt(_) => {
                self.interrupted_seq = event.sequence;
            }
            EventKind::InputMessage(data) => {
                for block in &data.blocks {
                    let InputBlock::Raw { text, key, retire } = block;
                    if key.as_deref() == Some("plan:mode") {
                        self.plan_mode_active =
                            !*retire && text.starts_with("<lacus-plan status=\"active\"");
                    } else if key.as_deref() == Some("todo:list") {
                        self.incomplete_todos = if *retire {
                            Vec::new()
                        } else {
                            parse_incomplete_todos(text)
                        };
                    }
                }
                if let Some(user) = &data.user {
                    let text = extract_user_input_text(user);
                    if !text.is_empty() {
                        self.operator_input_seq = event.sequence;
                        self.latest_operator_prompt = text;
                        self.gate_follow_ups = 0;
                        self.critic_follow_ups = 0;
                        self.turn.task_code_files.clear();
                        self.turn.task_file_diffs.clear();
                        self.turn.task_exec_history.clear();
                        self.turn.task_unresolved_diagnostics.clear();
                        self.turn.task_last_edit_seq = 0;
                        self.turn.task_last_passing_verify_exec_seq = 0;
                        self.turn.task_last_exec_failed = None;
                        self.turn.introduced_stubs.clear();
                    }
                } else {
                    for block in &data.blocks {
                        let InputBlock::Raw { text, .. } = block;
                        if text.starts_with(VERIFICATION_GATE_OPEN) {
                            self.gate_follow_ups = self.gate_follow_ups.saturating_add(1);
                        } else if text.starts_with(CRITIC_REVIEW_OPEN) {
                            self.critic_follow_ups = self.critic_follow_ups.saturating_add(1);
                        }
                    }
                }
            }
            EventKind::TurnStart(_) => {
                self.turn_start_seq = event.sequence;
                let task_code_files = std::mem::take(&mut self.turn.task_code_files);
                let task_file_diffs = std::mem::take(&mut self.turn.task_file_diffs);
                let task_exec_history = std::mem::take(&mut self.turn.task_exec_history);
                let task_unresolved_diagnostics =
                    std::mem::take(&mut self.turn.task_unresolved_diagnostics);
                let task_last_edit_seq = self.turn.task_last_edit_seq;
                let task_last_passing_verify_exec_seq = self.turn.task_last_passing_verify_exec_seq;
                let task_last_exec_failed = self.turn.task_last_exec_failed.take();
                let introduced_stubs = std::mem::take(&mut self.turn.introduced_stubs);
                self.pending_calls.clear();
                self.turn = TurnTelemetry {
                    active: true,
                    task_code_files,
                    task_file_diffs,
                    task_exec_history,
                    task_unresolved_diagnostics,
                    task_last_edit_seq,
                    task_last_passing_verify_exec_seq,
                    task_last_exec_failed,
                    introduced_stubs,
                    ..TurnTelemetry::default()
                };
            }
            EventKind::ModelStart(_) => {
                if self.turn.active {
                    // Keep only the final model reply so intermediate narration
                    // before tool calls never crowds out the proposed answer.
                    self.turn.reply_text.clear();
                }
            }
            EventKind::Text(data) => {
                if self.turn.active && self.turn.reply_text.len() < 8_000 {
                    self.turn.reply_text.push_str(&data.delta);
                }
            }
            EventKind::ToolCall(data) => {
                if !self.turn.active {
                    return;
                }
                self.turn.reply_text.clear();
                for call in &data.calls {
                    self.turn.total_tool_calls += 1;
                    self.pending_calls.insert(call.id.clone(), call.clone());
                }
            }
            EventKind::ToolResult(data) => {
                if !self.turn.active {
                    return;
                }
                for item in &data.results {
                    let Some(call) = self.pending_calls.remove(&item.call_id) else {
                        continue;
                    };
                    let is_error = item.result.is_error == Some(true);
                    let text = tool_content_text(&item.result.content);
                    match call.name.as_str() {
                        "edit" | "write" if !is_error => {
                            let path = item
                                .result
                                .structured_content
                                .as_ref()
                                .and_then(|map| map.get("path"))
                                .and_then(serde_json::Value::as_str)
                                .or_else(|| {
                                    call.input
                                        .get("path")
                                        .and_then(serde_json::Value::as_str)
                                })
                                .unwrap_or("unknown")
                                .to_owned();
                            self.turn.edited_files.insert(path.clone());
                            if is_code_or_config_path(&path) {
                                self.turn.code_files_edited.insert(path.clone());
                                self.turn.task_code_files.insert(path.clone());
                                self.turn.task_last_edit_seq = event.sequence;
                            }
                            if let Some(diag) = extract_post_edit_diagnostic(&text) {
                                self.turn
                                    .task_unresolved_diagnostics
                                    .insert(path.clone(), diag);
                            } else {
                                self.turn.task_unresolved_diagnostics.remove(&path);
                            }
                            let structured_diff = item
                                .result
                                .structured_content
                                .as_ref()
                                .and_then(|map| map.get("diff"))
                                .and_then(serde_json::Value::as_str)
                                .filter(|diff| !diff.trim().is_empty());
                            let is_created_file = item
                                .result
                                .structured_content
                                .as_ref()
                                .and_then(|map| map.get("created"))
                                .and_then(serde_json::Value::as_bool)
                                .unwrap_or(true);
                            let full_write_content = (call.name == "write"
                                && structured_diff.is_none())
                            .then(|| {
                                call.input
                                    .get("content")
                                    .and_then(serde_json::Value::as_str)
                            })
                            .flatten();
                            if is_executable_code_path(&path) {
                                update_introduced_stubs(
                                    &mut self.turn.introduced_stubs,
                                    &path,
                                    structured_diff,
                                    full_write_content,
                                    is_created_file,
                                );
                            }
                            if self.turn.task_file_diffs.len() < MAX_TASK_FILE_DIFFS
                                || self.turn.task_file_diffs.contains_key(&path)
                            {
                                let log = self.turn.task_file_diffs.entry(path.clone()).or_default();
                                if let Some(diff) = structured_diff {
                                    log.push_segment(diff.to_owned());
                                } else if let Some(content) = full_write_content {
                                    let tag = if is_created_file {
                                        "NEW FILE"
                                    } else {
                                        "REWRITTEN FILE"
                                    };
                                    log.replace_with(format_file_excerpt(
                                        tag,
                                        &path,
                                        content,
                                        MAX_PER_FILE_DIFF_CHARS,
                                    ));
                                } else {
                                    log.push_segment(text.clone());
                                }
                            }
                        }
                        "exec" => {
                            let command = call
                                .input
                                .get("command")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("")
                                .trim();
                            let compact_cmd: String = command.chars().take(160).collect();
                            let exit_code = item
                                .result
                                .structured_content
                                .as_ref()
                                .and_then(|map| map.get("exitCode"))
                                .and_then(serde_json::Value::as_i64);
                            let summary = extract_exec_summary(&text, is_error);
                            let exit_tag = exit_code
                                .map(|code| format!(" (exit {code})"))
                                .unwrap_or_default();
                            if is_error {
                                let preview = if summary.is_empty() {
                                    clip_chars(text.trim(), 240)
                                } else {
                                    summary.clone()
                                };
                                self.turn.task_last_exec_failed =
                                    Some(format!("`{compact_cmd}`{exit_tag} -> {preview}"));
                                push_rolling_exec(
                                    &mut self.turn.task_exec_history,
                                    format_exec_record("FAIL", &compact_cmd, &exit_tag, &summary),
                                );
                            } else {
                                let zero_test = is_zero_test_false_pass(command, &text);
                                if !zero_test
                                    && is_verification_command(
                                        command,
                                        &self.turn.task_code_files,
                                    )
                                {
                                    self.turn.task_last_passing_verify_exec_seq = event.sequence;
                                    self.turn.task_last_exec_failed = None;
                                    // A passing build/test clears stale single-file diagnostics.
                                    self.turn.task_unresolved_diagnostics.clear();
                                }
                                let status = if zero_test { "PASS - 0 TESTS" } else { "PASS" };
                                push_rolling_exec(
                                    &mut self.turn.task_exec_history,
                                    format_exec_record(status, &compact_cmd, &exit_tag, &summary),
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            EventKind::TurnEnd(_) => {
                self.turn.active = false;
                self.pending_calls.clear();
            }
            _ => {}
        }
    }

    fn on_event_decision(&self, event: &AgentEvent) -> Option<TurnAuditSnapshot> {
        let EventKind::TurnEnd(data) = &event.kind else {
            return None;
        };
        if !matches!(data.outcome, TurnOutcome::Completed { .. }) {
            return None;
        }
        if self.plan_mode_active
            || self.latest_operator_prompt.trim().is_empty()
            || is_test_or_local_model(&self.active_model)
        {
            return None;
        }
        let needs_post_edit_verification = !self.turn.task_code_files.is_empty()
            && self.turn.task_last_passing_verify_exec_seq < self.turn.task_last_edit_seq;
        let introduced_stubs: Vec<(String, Vec<String>)> = self
            .turn
            .introduced_stubs
            .iter()
            .filter(|(_, lines)| !lines.is_empty())
            .map(|(path, lines)| (path.clone(), lines.iter().take(4).cloned().collect()))
            .collect();
        Some(TurnAuditSnapshot {
            turn_start_seq: self.turn_start_seq,
            trigger_seq: event.sequence,
            model: self.active_model.clone(),
            user_prompt: self.latest_operator_prompt.clone(),
            code_files_edited: self.turn.code_files_edited.iter().cloned().collect(),
            task_code_files: self.turn.task_code_files.iter().cloned().collect(),
            file_diffs: self
                .turn
                .task_file_diffs
                .iter()
                .map(|(k, v)| (k.clone(), v.render()))
                .collect(),
            exec_history: self.turn.task_exec_history.iter().cloned().collect(),
            unresolved_diagnostics: self
                .turn
                .task_unresolved_diagnostics
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            introduced_stubs,
            needs_post_edit_verification,
            last_exec_failed: self.turn.task_last_exec_failed.clone(),
            incomplete_todos: self.incomplete_todos.clone(),
            total_tool_calls: self.turn.total_tool_calls,
            reply_text: self.turn.reply_text.clone(),
            gate_follow_ups: self.gate_follow_ups,
            critic_follow_ups: self.critic_follow_ups,
        })
    }
}

impl BranchOwner {
    fn branch_moved_on(&self, turn_start_seq: u64, trigger_seq: u64) -> bool {
        let state = self.state.lock().unwrap();
        state.interrupted_seq > turn_start_seq
            || state.operator_input_seq > turn_start_seq
            || state.interrupted_seq > trigger_seq
            || state.operator_input_seq > trigger_seq
    }

    async fn evaluate_turn(self: Arc<Self>, snapshot: TurnAuditSnapshot) {
        if self.stop.is_cancelled()
            || is_test_or_local_model(&snapshot.model)
            || self.branch_moved_on(snapshot.turn_start_seq, snapshot.trigger_seq)
        {
            return;
        }
        let config = configured(&self.settings, &self.stop).await;
        if !config.is_active() {
            return;
        }

        // Stage A: Deterministic Pre-Completion Verification Gate (zero extra LLM cost).
        if config.effective_pre_completion_gate()
            && snapshot.gate_follow_ups < config.max_gate_follow_ups()
        {
            let mut gaps = Vec::new();
            if !snapshot.unresolved_diagnostics.is_empty() {
                let diag_list: Vec<String> = snapshot
                    .unresolved_diagnostics
                    .iter()
                    .take(4)
                    .map(|(path, err)| format!("{path}: {err}"))
                    .collect();
                gaps.push(format!(
                    "Unresolved post-edit LSP/syntax errors remain:\n  - {}",
                    diag_list.join("\n  - ")
                ));
            }
            if !snapshot.introduced_stubs.is_empty() {
                let stub_list: Vec<String> = snapshot
                    .introduced_stubs
                    .iter()
                    .take(4)
                    .map(|(path, lines)| format!("{path}: {}", lines.join(" | ")))
                    .collect();
                gaps.push(format!(
                    "Newly added unimplemented stubs or placeholders remain in edited code:\n  - {}",
                    stub_list.join("\n  - ")
                ));
            }
            if snapshot.needs_post_edit_verification {
                let files = if snapshot.code_files_edited.is_empty() {
                    &snapshot.task_code_files
                } else {
                    &snapshot.code_files_edited
                };
                gaps.push(format!(
                    "Code files were edited ({}) without a passing build, typecheck, lint, or test command executed after the final edit. Run the appropriate repository verification command now and fix any errors.",
                    files.join(", ")
                ));
            }
            if let Some(failed_cmd) = &snapshot.last_exec_failed
                && !snapshot.task_code_files.is_empty()
            {
                gaps.push(format!(
                    "The most recent command failed and has not been resolved with a passing check: {failed_cmd}"
                ));
            }
            if !snapshot.incomplete_todos.is_empty() {
                gaps.push(format!(
                    "The active task list still has unfinished items:\n  - {}",
                    snapshot
                        .incomplete_todos
                        .iter()
                        .take(8)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("\n  - ")
                ));
            }
            if !gaps.is_empty() {
                self.emit_notice(
                    "gate_triggered",
                    json!({
                        "branchId": self.branch_id,
                        "turnStartSeq": snapshot.turn_start_seq,
                        "gapsCount": gaps.len(),
                    }),
                );
                let body = format!(
                    "{VERIFICATION_GATE_OPEN}\nPre-completion verification gate paused finalization because concrete gaps were detected:\n{}\n\nResolve these items, verify with real command output, update `todo_write` if active, and then provide your final verified response.\n</lacus-verification-gate>",
                    gaps.iter()
                        .enumerate()
                        .map(|(idx, item)| format!("{}. {item}", idx + 1))
                        .collect::<Vec<_>>()
                        .join("\n")
                );
                self.submit_followup(snapshot.turn_start_seq, snapshot.trigger_seq, body)
                    .await;
                return;
            }
        }

        // Stage B: Independent Fresh-Perspective Critic / Verifier Pass
        // (Test-Time Compute amplification for non-trivial code/multi-step turns).
        let critic_triggered = match config.level {
            BoostLevel::Off => false,
            BoostLevel::Balanced => {
                snapshot.task_code_files.len() >= 2
                    || (!snapshot.task_code_files.is_empty() && snapshot.total_tool_calls >= 5)
            }
            BoostLevel::Max => {
                !snapshot.task_code_files.is_empty() || snapshot.total_tool_calls >= 4
            }
        };
        if !config.effective_critic_review()
            || !critic_triggered
            || snapshot.critic_follow_ups >= config.max_critic_follow_ups()
        {
            return;
        }
        let Some(auxiliary) = &self.auxiliary else {
            return;
        };
        let audit_prompt = build_critic_prompt(&snapshot);
        let (critic_effort, critic_max_tokens, critic_timeout, level_name) = match config.level {
            BoostLevel::Max => ("max", 4_096, CRITIC_TIMEOUT_MAX, "max"),
            _ => ("high", 3_072, CRITIC_TIMEOUT_BALANCED, "balanced"),
        };
        let aux_request = AuxiliaryRequest {
            system: Some(CRITIC_SYSTEM_PROMPT.to_owned()),
            messages: vec![Message {
                role: Role::User,
                content: MessageContent::Parts(vec![MessagePart::Text {
                    provider_metadata: None,
                    text: audit_prompt,
                    start_time: None,
                    end_time: None,
                }]),
            }],
            max_output_tokens: Some(critic_max_tokens),
            session_id: Some(self.session_id.clone()),
            reasoning_effort: Some(critic_effort.to_owned()),
        };

        let critic_started = Instant::now();
        self.emit_notice(
            "critic_started",
            json!({
                "branchId": self.branch_id,
                "turnStartSeq": snapshot.turn_start_seq,
                "filesCount": snapshot.task_code_files.len(),
                "level": level_name,
            }),
        );
        let critic_cancel = self.stop.child_token();
        let reply = match tokio::time::timeout(
            critic_timeout,
            auxiliary
                .0
                .complete(snapshot.model.clone(), aux_request, critic_cancel.clone()),
        )
        .await
        {
            Ok(Ok(reply)) => reply,
            Ok(Err(error)) => {
                self.emit_critic_finished(snapshot.turn_start_seq, "skipped", critic_started);
                tracing::debug!(error = %error, "IntelligenceBoost critic pass skipped due to auxiliary error");
                return;
            }
            Err(_) => {
                critic_cancel.cancel();
                self.emit_critic_finished(snapshot.turn_start_seq, "timeout", critic_started);
                tracing::debug!("IntelligenceBoost critic pass timed out; keeping completed reply");
                return;
            }
        };

        if self.stop.is_cancelled()
            || self.branch_moved_on(snapshot.turn_start_seq, snapshot.trigger_seq)
        {
            self.emit_critic_finished(snapshot.turn_start_seq, "skipped", critic_started);
            return;
        }
        let Some(issues) = parse_critic_revision(&reply.text) else {
            self.emit_critic_finished(snapshot.turn_start_seq, "pass", critic_started);
            return;
        };
        self.emit_critic_finished(snapshot.turn_start_seq, "revise", critic_started);
        let body = format!(
            "{CRITIC_REVIEW_OPEN}\nAn independent pre-delivery audit flagged potential issues in the completed work:\n\n{issues}\n\nInspect the actual files to verify each finding. Fix every confirmed bug, missed requirement, or edge case, re-run verification checks, and then deliver your corrected final summary.\n</lacus-critic-review>"
        );
        self.submit_followup(snapshot.turn_start_seq, snapshot.trigger_seq, body)
            .await;
    }

    fn emit_notice(&self, kind: &str, data: serde_json::Value) {
        session_broadcast::notify(
            &self.ctx,
            &self.session_id,
            SessionNotice {
                source: "IntelligenceBoost".into(),
                kind: kind.into(),
                data,
            },
        );
    }

    fn emit_critic_finished(&self, turn_start_seq: u64, verdict: &str, started: Instant) {
        self.emit_notice(
            "critic_finished",
            json!({
                "branchId": self.branch_id,
                "turnStartSeq": turn_start_seq,
                "verdict": verdict,
                "durationMs": started.elapsed().as_millis() as u64,
            }),
        );
    }

    async fn submit_followup(&self, turn_start_seq: u64, trigger_seq: u64, text: String) {
        if self.stop.is_cancelled() || self.branch_moved_on(turn_start_seq, trigger_seq) {
            return;
        }
        let input = InputMessageData {
            submission_id: Some(format!("intelligence-boost:{}", uuid::Uuid::new_v4())),
            user: None,
            blocks: vec![InputBlock::Raw {
                text,
                key: None,
                retire: false,
            }],
            mode: Some(InputMode::Queue),
        };
        if let Err(error) = self.tree.input(self.branch_id.clone(), input).await {
            tracing::debug!(error = %error, "IntelligenceBoost failed to queue follow-up");
        }
    }
}

fn build_critic_prompt(snapshot: &TurnAuditSnapshot) -> String {
    let mut sections = Vec::new();
    sections.push(format!(
        "## User Request\n{}",
        clip_chars(&snapshot.user_prompt, 2_500)
    ));
    if !snapshot.task_code_files.is_empty() {
        sections.push(format!(
            "## Edited Code Files\n- {}",
            snapshot.task_code_files.join("\n- ")
        ));
    }
    if !snapshot.file_diffs.is_empty() {
        let joined = snapshot
            .file_diffs
            .iter()
            .map(|(path, diff)| format!("### {path}\n{diff}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        sections.push(format!(
            "## Actual Code Changes (Unified Diffs & New Files)\n{}",
            clip_chars(&joined, 10_500)
        ));
    }
    if !snapshot.exec_history.is_empty() {
        sections.push(format!(
            "## Commands Executed & Output Highlights\n- {}",
            clip_chars(&snapshot.exec_history.join("\n- "), 2_800)
        ));
    } else if !snapshot.task_code_files.is_empty() {
        sections.push(
            "## Commands Executed & Output Highlights\n(none — no verification commands executed)"
                .to_owned(),
        );
    }
    let mut signals = Vec::new();
    if snapshot.needs_post_edit_verification {
        signals.push("No passing verification command has run since the latest code edit.".into());
    }
    if !snapshot.unresolved_diagnostics.is_empty() {
        signals.push(format!(
            "Unresolved edit diagnostics remain on: {}",
            snapshot
                .unresolved_diagnostics
                .iter()
                .map(|(p, _)| p.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !snapshot.introduced_stubs.is_empty() {
        signals.push(format!(
            "Potential unimplemented stubs detected in: {}",
            snapshot
                .introduced_stubs
                .iter()
                .map(|(p, _)| p.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !signals.is_empty() {
        sections.push(format!(
            "## Automated Harness Signals\n- {}",
            signals.join("\n- ")
        ));
    }
    if !snapshot.reply_text.is_empty() {
        sections.push(format!(
            "## Assistant Proposed Final Reply\n{}",
            clip_chars(&snapshot.reply_text, 3_600)
        ));
    }
    clip_chars(&sections.join("\n\n"), MAX_CRITIC_CONTEXT_CHARS)
}

fn push_rolling_exec(history: &mut VecDeque<String>, entry: String) {
    if history.len() >= MAX_TASK_EXEC_HISTORY {
        history.pop_front();
    }
    history.push_back(entry);
}

fn format_exec_record(status: &str, command: &str, exit_tag: &str, summary: &str) -> String {
    if summary.is_empty() {
        format!("[{status}]{exit_tag} `{command}`")
    } else {
        format!("[{status}]{exit_tag} `{command}` -> {summary}")
    }
}

fn extract_exec_summary(text: &str, is_error: bool) -> String {
    if let Some(pos) = text.find("Key failure lines:\n") {
        let excerpt = text[pos + "Key failure lines:\n".len()..]
            .lines()
            .take(4)
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" | ");
        if !excerpt.is_empty() {
            return clip_chars(&excerpt, 320);
        }
    }
    let meaningful: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !line.starts_with("Output saved to:")
                && !line.starts_with("Output bytes:")
                && !line.starts_with("Command exited with code")
                && !line.starts_with("[Files modified on disk")
        })
        .collect();
    if meaningful.is_empty() {
        return String::new();
    }
    let selected: Vec<&str> = if is_error {
        meaningful.into_iter().take(4).collect()
    } else {
        let start = meaningful.len().saturating_sub(3);
        meaningful[start..].to_vec()
    };
    clip_chars(&selected.join(" | "), 320)
}

fn format_file_excerpt(tag: &str, path: &str, content: &str, max_chars: usize) -> String {
    let header = format!("[{tag}] {path}\n");
    let budget = max_chars.saturating_sub(header.chars().count());
    let total = content.chars().count();
    if total <= budget {
        return format!("{header}{content}");
    }
    let head_budget = (budget * 2) / 3;
    let tail_budget = budget.saturating_sub(head_budget + 32);
    let head: String = content.chars().take(head_budget).collect();
    let tail: String = content
        .chars()
        .skip(total.saturating_sub(tail_budget))
        .collect();
    format!("{header}{head}\n... (middle omitted) ...\n{tail}")
}

fn is_executable_code_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let Some((_, ext)) = lower.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext,
        "rs" | "ts"
            | "tsx"
            | "mts"
            | "cts"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "vue"
            | "svelte"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "swift"
            | "c"
            | "cc"
            | "cpp"
            | "cxx"
            | "h"
            | "hpp"
            | "cs"
            | "rb"
            | "php"
            | "sh"
            | "bash"
            | "zsh"
    )
}

fn update_introduced_stubs(
    stubs: &mut BTreeMap<String, BTreeSet<String>>,
    path: &str,
    diff: Option<&str>,
    full_write_content: Option<&str>,
    is_created_file: bool,
) {
    if let Some(diff) = diff {
        let entry = stubs.entry(path.to_owned()).or_default();
        for line in diff.lines() {
            if let Some(removed) = line.strip_prefix('-')
                && !line.starts_with("---")
                && let Some(sig) = detect_stub_marker(removed)
            {
                entry.remove(&sig);
            } else if let Some(added) = line.strip_prefix('+')
                && !line.starts_with("+++")
                && let Some(sig) = detect_stub_marker(added)
            {
                entry.insert(sig);
            }
        }
        if entry.is_empty() {
            stubs.remove(path);
        }
    } else if let Some(content) = full_write_content {
        if is_created_file {
            let found: BTreeSet<String> = content.lines().filter_map(detect_stub_marker).collect();
            if found.is_empty() {
                stubs.remove(path);
            } else {
                stubs.insert(path.to_owned(), found);
            }
        } else if let Some(existing) = stubs.get_mut(path) {
            // Rewriting an existing file without a diff (>256KiB or unchanged):
            // never report pre-existing historical stubs as newly introduced,
            // only prune previously tracked stubs that have now been resolved.
            let current_stubs: BTreeSet<String> =
                content.lines().filter_map(detect_stub_marker).collect();
            existing.retain(|sig| current_stubs.contains(sig));
            if existing.is_empty() {
                stubs.remove(path);
            }
        }
    }
}

fn detect_stub_marker(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with("///") || trimmed.starts_with("//!") {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let is_code_stub = ((trimmed.contains("todo!(")
        && !trimmed.contains("\"todo!(")
        && !trimmed.contains("'todo!("))
        || (trimmed.contains("unimplemented!(")
            && !trimmed.contains("\"unimplemented!(")
            && !trimmed.contains("'unimplemented!(")))
        || trimmed.contains("raise NotImplementedError")
        || lower.contains("throw new error(\"not implemented")
        || lower.contains("throw new error('not implemented")
        || lower.contains("throw new error(\"todo")
        || lower.contains("throw new error('todo")
        || trimmed.contains("NotImplementedException")
        || lower.contains("unsupportedoperationexception(\"todo")
        || lower.contains("panic(\"not implemented")
        || lower.contains("panic(\"todo");
    let is_explicit_stub_comment = (trimmed.starts_with("//") || trimmed.starts_with('#'))
        && (lower.contains("todo: implement")
            || lower.contains("fixme: implement")
            || lower.contains("todo: placeholder")
            || lower.contains("fixme: stub")
            || lower.contains("todo: stub"));
    if is_code_stub || is_explicit_stub_comment {
        Some(clip_chars(trimmed, 120))
    } else {
        None
    }
}

fn is_zero_test_false_pass(command: &str, output: &str) -> bool {
    let cmd = command.to_ascii_lowercase();
    let is_test_runner = cmd.contains("cargo test")
        || cmd.contains("cargo nextest")
        || cmd.contains("pytest")
        || cmd.contains("vitest")
        || cmd.contains("jest")
        || cmd.contains("go test");
    if !is_test_runner {
        return false;
    }
    let lower = output.to_ascii_lowercase();
    if lower.contains("running 0 tests") {
        // Cargo may run multiple binaries where some run 0 tests and others pass >0.
        let has_positive_pass = lower.lines().any(|line| {
            line.contains("test result: ok.")
                && !line.contains("0 passed;")
                && line.contains(" passed;")
        });
        return !has_positive_pass;
    }
    lower.contains("collected 0 items")
        || lower.contains("no tests ran")
        || lower.contains("no test files found")
}

fn parse_critic_revision(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let cleaned = line
            .trim()
            .trim_matches(|c: char| matches!(c, '#' | '*' | '_' | '`' | '>' | ' ' | '\t'))
            .replace('：', ":");
        let upper = cleaned.to_ascii_uppercase();
        if upper == "PASS" || upper.starts_with("VERDICT: PASS") || upper.starts_with("VERDICT:PASS")
        {
            return None;
        }
        let inline_tail = if upper.starts_with("VERDICT: REVISE") {
            Some(cleaned["VERDICT: REVISE".len()..].trim_start_matches([':', '-', ' ', '\t']))
        } else if upper.starts_with("VERDICT:REVISE") {
            Some(cleaned["VERDICT:REVISE".len()..].trim_start_matches([':', '-', ' ', '\t']))
        } else if upper == "REVISE" {
            Some("")
        } else {
            None
        };
        if let Some(inline) = inline_tail {
            let mut body_parts = Vec::new();
            if !inline.is_empty() {
                body_parts.push(inline);
            }
            for trailing in &lines[idx + 1..] {
                let t = trailing.trim();
                if t.starts_with("```") {
                    continue;
                }
                body_parts.push(trailing);
            }
            let body = body_parts.join("\n").trim().to_owned();
            if body.is_empty() {
                return None;
            }
            return Some(clip_chars(&body, 2_400));
        }
    }
    tracing::debug!(
        preview = %clip_chars(trimmed, 200),
        "IntelligenceBoost critic reply lacked a recognizable VERDICT line"
    );
    None
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        let mut clipped: String = text.chars().take(max).collect();
        clipped.push_str("\n...(truncated)");
        clipped
    }
}

fn extract_user_input_text(user: &lacus_agent_types::UserInput) -> String {
    let mut out = Vec::new();
    for block in &user.content {
        if let ContentBlock::Text { text } = block {
            let trimmed = text.trim();
            if !trimmed.is_empty() && !trimmed.starts_with("<lacus-skill ") {
                out.push(trimmed);
            }
        }
    }
    out.join("\n")
}

fn tool_content_text(content: &ToolContent) -> String {
    match content {
        ToolContent::Text(text) => text.clone(),
        ToolContent::Blocks(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                ContentBlock::Image { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn parse_incomplete_todos(block: &str) -> Vec<String> {
    let mut unfinished = Vec::new();
    for line in block.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("[>] ")
            .or_else(|| trimmed.strip_prefix("[ ] "))
        {
            if !rest.trim().is_empty() {
                unfinished.push(rest.trim().to_owned());
            }
        }
    }
    unfinished
}

fn extract_post_edit_diagnostic(text: &str) -> Option<String> {
    for marker in [
        "LSP errors after edit:\n",
        "Syntax check error after edit",
    ] {
        if let Some(pos) = text.find(marker) {
            let excerpt: String = text[pos..]
                .lines()
                .take(4)
                .collect::<Vec<_>>()
                .join(" | ");
            return Some(clip_chars(&excerpt, 280));
        }
    }
    None
}

fn is_code_or_config_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let Some((_, ext)) = lower.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext,
        "rs" | "ts"
            | "tsx"
            | "mts"
            | "cts"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "vue"
            | "svelte"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "swift"
            | "c"
            | "cc"
            | "cpp"
            | "cxx"
            | "h"
            | "hpp"
            | "cs"
            | "rb"
            | "php"
            | "sh"
            | "bash"
            | "zsh"
            | "sql"
            | "json"
            | "toml"
            | "yaml"
            | "yml"
            | "css"
            | "scss"
            | "html"
    )
}

fn is_verification_command(command: &str, edited_files: &BTreeSet<String>) -> bool {
    let lower = command.to_ascii_lowercase();
    let known_verifier = [
        "cargo check",
        "cargo test",
        "cargo nextest",
        "cargo build",
        "cargo clippy",
        "npm test",
        "npm run test",
        "npm run typecheck",
        "npm run type-check",
        "npm run build",
        "npm run lint",
        "npm run check",
        "pnpm test",
        "pnpm build",
        "pnpm typecheck",
        "pnpm type-check",
        "pnpm lint",
        "pnpm check",
        "pnpm --filter",
        "yarn test",
        "yarn build",
        "yarn typecheck",
        "yarn type-check",
        "yarn lint",
        "bun test",
        "bun run build",
        "bun run typecheck",
        "bun run check",
        "deno test",
        "deno check",
        "tsc",
        "vue-tsc",
        "vitest",
        "jest",
        "pytest",
        "uv run pytest",
        "python -m unittest",
        "python3 -m unittest",
        "python -m py_compile",
        "python3 -m py_compile",
        "compileall",
        "go test",
        "go build",
        "go vet",
        "golangci-lint",
        "mypy",
        "pyright",
        "ruff",
        "flake8",
        "pylint",
        "eslint",
        "biome",
        "node --test",
        "node --check",
        "make test",
        "make check",
        "make build",
        "cmake --build",
        "bazel test",
        "zig build",
        "zig test",
        "mvn test",
        "mvn verify",
        "gradle test",
        "gradlew",
        "dotnet test",
        "dotnet build",
        "swift test",
        "swift build",
        "rspec",
        "phpunit",
        "php -l",
        "ruby -c",
        "bash -n",
        "zsh -n",
        "sh -n",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if known_verifier {
        return true;
    }
    // Also treat executing an edited standalone script/binary directly (e.g.
    // `python3 script.py`, `node tool.js`, `bash run.sh`, `go run main.go`) as
    // post-edit verification, while excluding pure file/git inspection commands.
    let trimmed = lower.trim_start();
    let runs_script = [
        "python ",
        "python3 ",
        "uv run ",
        "node ",
        "tsx ",
        "ts-node ",
        "bun ",
        "deno run ",
        "go run ",
        "bash ",
        "zsh ",
        "sh ",
        "ruby ",
        "php ",
        "./",
    ]
    .iter()
    .any(|prefix| trimmed.starts_with(prefix));
    if !runs_script {
        return false;
    }
    edited_files.iter().any(|path| {
        let lower_path = path.to_ascii_lowercase();
        let basename = lower_path
            .rsplit('/')
            .next()
            .unwrap_or(lower_path.as_str());
        !basename.is_empty() && lower.contains(basename)
    })
}
