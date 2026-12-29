use super::{CatalogChanged, SkillDefinition, SkillSummary, SkillView, SkillsCatalog, SkillsError};
use crate::{
    host::{HostError, HostFuture, LoadPrompt, ToolExecutionContext},
    input_queue::{
        CheckSubmission, SubmitCheckReply, SubmitCheckRequest, SubmitChecks, SubmitEntry,
    },
    prompt_registry::{PromptRegistry, targets},
    prompt_sources::sha256_version,
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry},
};
use lacus_agent_runtime::{
    BranchLifecycle, ConfigureControl, ConfigureUpdate, Names, PromptSourceTarget, SESSION_GROUP,
    SessionConfig, SessionIdentity, SessionLifecycle, SessionLoader,
};
use lacus_agent_types::*;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, InstanceId, Key, TypeKey};
use rutis::{Ctx, Error};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

/// The prompt source of the Skill list, delivered as state.
pub const LIST: &str = "lacus/skills/list";
/// The prompt source of how to use Skills, part of the system prompt.
pub const INSTRUCTIONS_SOURCE: &str = "lacus/skills/instructions";

type View = Result<Arc<SkillView>, SkillsError>;

/// Identifies a view for change detection, including an unavailable one.
fn view_version(view: &View) -> String {
    match view {
        Ok(view) => view.version.clone(),
        Err(error) => format!("unavailable:{}", sha256_version(&error.to_string())),
    }
}

/// The Session's current Skill view, or why it is unavailable.
pub struct SessionSkills {
    current: Mutex<View>,
    /// The how-to-use text: [`super::INSTRUCTIONS`] or the factory
    /// configuration's replacement.
    instructions: Arc<str>,
    /// Notified when the current view changes.
    changed: watch::Sender<()>,
}
impl SessionSkills {
    fn new(view: View, instructions: Arc<str>) -> Self {
        Self {
            current: Mutex::new(view),
            instructions,
            changed: watch::Sender::new(()),
        }
    }
    pub fn current(&self) -> View {
        self.current.lock().unwrap().clone()
    }
    /// Enabled Skills of the current view, for input suggestions.
    pub fn list(&self) -> Result<Vec<SkillSummary>, SkillsError> {
        Ok(self
            .current()?
            .skills
            .values()
            .map(|skill| SkillSummary {
                id: skill.id.clone(),
                name: skill.name.clone(),
                description: skill.description.clone(),
                argument_hint: skill.argument_hint.clone(),
                user_invocable: skill.user_invocable,
                model_invocable: skill.model_invocable,
            })
            .collect())
    }
    fn replace(&self, view: View) {
        let mut current = self.current.lock().unwrap();
        if view_version(&current) != view_version(&view) {
            *current = view;
            drop(current);
            self.changed.send_replace(());
        }
    }
}

/// Two prompt sources: how to use Skills, in the system prompt, and the
/// Skill list, state after the rules and the environment. The list escapes
/// its own SKILL.md values.
impl LoadPrompt for SessionSkills {
    fn load(
        &self,
        target: PromptSourceTarget,
        cancel: CancellationToken,
    ) -> HostFuture<'_, Option<PromptEntry>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("prompt source load cancelled".into()));
            }
            if target.source == INSTRUCTIONS_SOURCE {
                return Ok(Some(PromptEntry {
                    source: target.source,
                    version: sha256_version(&self.instructions),
                    body: self.instructions.to_string(),
                    scope: target.scope,
                    delivery: PromptDelivery::System,
                    order: 30,
                }));
            }
            let list = match self.current() {
                Ok(view) => view.list.clone(),
                Err(error) => Some(crate::context_block::text(&format!(
                    "Skills unavailable: {error}"
                ))),
            };
            Ok(list.map(|body| PromptEntry {
                source: target.source,
                version: sha256_version(&body),
                body,
                scope: target.scope,
                delivery: PromptDelivery::State,
                order: 300,
            }))
        })
    }
}

/// Session part: the current view, its list as a prompt source, and the
/// fixed `skill` tool.
pub struct SkillsPlugin {
    /// The Session instance its content services are keyed in.
    session: InstanceId,
    catalog: Key<SkillsCatalog>,
    config: Key<SessionConfig>,
    identity: Key<SessionIdentity>,
    loader: Key<SessionLoader>,
    lifecycle: Key<SessionLifecycle>,
    prompts: Key<PromptRegistry>,
    tools: Key<ToolRegistry>,
    checks: Key<SubmitChecks>,
    skills: Key<SessionSkills>,
    /// The assembly's [`super::SkillsConfig`], when the assembly installed
    /// the capability ([`super::install_with_config`]): the install call
    /// registers the name and provides the value. The app server registers
    /// the parts from its catalog plugin for every assembly with a home and
    /// not every such assembly installs the capability, so a part with no
    /// name to declare keeps the built-in [`super::INSTRUCTIONS`].
    factory: Option<Key<super::SkillsConfig>>,
}
impl SkillsPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            session: names.instance(SESSION_GROUP)?,
            catalog: names.key()?,
            config: names.key()?,
            identity: names.key()?,
            loader: names.key()?,
            lifecycle: names.key()?,
            prompts: names.key()?,
            tools: names.key()?,
            checks: names.key()?,
            skills: names.key()?,
            factory: names
                .registered::<super::SkillsConfig>()
                .then(|| names.key::<super::SkillsConfig>())
                .transpose()?,
        })
    }
}
impl DynPlugin for SkillsPlugin {
    fn name(&self) -> &str {
        "Skills"
    }
    fn injects(&self) -> Vec<TypeKey> {
        let mut keys = vec![
            self.catalog.erase(),
            self.config.erase(),
            self.identity.erase(),
            self.loader.erase(),
            self.lifecycle.erase(),
            self.prompts.erase(),
            self.tools.erase(),
            self.checks.erase(),
        ];
        keys.extend(self.factory.iter().map(Key::erase));
        keys
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let catalog = ctx.require_at(&self.catalog)?;
            let config = ctx.require_at(&self.config)?;
            let identity = ctx.require_at(&self.identity)?;
            let vars = Arc::new(LoadVars {
                session_id: identity.session_id.clone(),
                project_dir: config.cwd.clone(),
            });
            let loader = ctx.require_at(&self.loader)?;
            let session = ctx.require_at(&self.lifecycle)?;
            let prompts = ctx.require_at(&self.prompts)?;
            let tools = ctx.require_at(&self.tools)?;
            let cwd = PathBuf::from(&config.cwd);
            let lifecycle = ctx.cancellation_token();
            let (wake, mut changes) = watch::channel(());
            ctx.listen::<CatalogChanged>()
                .name(super::catalog_changes())
                .on(move |_, _| {
                    wake.send_replace(());
                    async { Ok(None) }
                })?;
            let contents = Arc::new(tokio::sync::Mutex::new(super::content::Contents::new(
                self.session,
            )));
            let tasks = TaskTracker::new();
            let cleanup = contents.clone();
            let joined = tasks.clone();
            ctx.effect(move || async move {
                joined.close();
                joined.wait().await;
                Ok(cleanup.lock().await.close().await?)
            })?;
            let initial = tasks
                .spawn({
                    let (contents, catalog, cwd, loader, stopped) = (
                        contents.clone(),
                        catalog.clone(),
                        cwd.clone(),
                        loader.clone(),
                        lifecycle.clone(),
                    );
                    async move {
                        contents
                            .lock()
                            .await
                            .update(catalog.query(Some(&cwd)).await, &loader, &stopped)
                            .await
                    }
                })
                .await?;
            // The factory configuration's text replaces the built-in
            // instructions ([`super::SkillsConfig`]).
            let instructions: Arc<str> = match &self.factory {
                Some(key) => ctx
                    .require_at(key)?
                    .instructions
                    .clone()
                    .unwrap_or_else(|| super::INSTRUCTIONS.into()),
                None => super::INSTRUCTIONS.into(),
            };
            let skills = Arc::new(SessionSkills::new(initial, instructions));
            let owner = skills.clone();
            let stopped = lifecycle.clone();
            tasks.spawn(async move {
                tokio::select! {
                    _ = stopped.cancelled() => return,
                    published = session.activated() => if !published { return },
                }
                loop {
                    tokio::select! {
                        biased;
                        _ = stopped.cancelled() => return,
                        _ = session.closing() => return,
                        changed = changes.changed() => if changed.is_err() { return },
                    }
                    let cancel = stopped.child_token();
                    let update = async {
                        let view = catalog.query(Some(&cwd)).await;
                        contents.lock().await.update(view, &loader, &cancel).await
                    };
                    tokio::pin!(update);
                    let view = tokio::select! {
                        biased;
                        _ = session.closing() => {
                            cancel.cancel();
                            let _ = update.await;
                            return;
                        }
                        view = &mut update => view,
                    };
                    owner.replace(view);
                }
            });
            tools.register(
                ctx,
                ToolContribution {
                    definition: skill_definition(),
                    handler: Arc::new(SkillTool {
                        skills: skills.clone(),
                        stopped: lifecycle.clone(),
                        vars: vars.clone(),
                    }),
                },
            )?;
            let checks = ctx.require_at(&self.checks)?;
            checks.register(
                ctx,
                "skills",
                Arc::new(SkillSubmitCheck {
                    skills: skills.clone(),
                    stopped: lifecycle,
                    vars,
                }),
            )?;
            for source in [INSTRUCTIONS_SOURCE, LIST] {
                prompts.register(ctx, source, skills.clone())?;
            }
            ctx.provide_at(self.skills.clone(), skills)?;
            Ok(Effect::Done)
        })
    }
}
/// TS `skillToolDefinition`.
fn skill_definition() -> ToolDefinition {
    ToolDefinition {
        risk: Some("session".into()),
        ..crate::tool_registry::definition(
            "skill",
            "Load and apply a named skill's full SKILL.md instructions. When the user's request matches an available skill, calling this tool is a BLOCKING REQUIREMENT. A request matches a skill when the user names the skill or the request clearly aligns with the skill name or description. Invoke this tool BEFORE generating any response about the task.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "skill_name": {
                        "type": "string",
                        "description": "Skill name to load from the listed skills catalog"
                    },
                    "arguments": {
                        "type": "string",
                        "description": "Arguments for the skill, as the user would type them after its name"
                    }
                },
                "required": ["skill_name"]
            }),
        )
    }
}

/// The text a loaded Skill carries: the `skill` tool's result and the block a
/// referenced Skill adds to the operator's input share it.
fn skill_text(
    skill: &SkillDefinition,
    arguments: Option<&str>,
    append_unused: bool,
    vars: &LoadVars,
) -> String {
    let mut parts = vec![
        format!("Skill: {}", skill.name),
        format!("Description: {}", skill.description),
        format!("File: {}", skill.file_path.display()),
    ];
    if !skill.allowed_tools.is_empty() {
        parts.push(format!("Allowed tools: {}", skill.allowed_tools.join(", ")));
    }
    parts.extend([
        "".into(),
        "Instructions:".into(),
        render_instructions(skill, arguments, append_unused, vars),
    ]);
    parts.join("\n")
}

/// What a loaded Skill's `${…}` session variables stand for.
struct LoadVars {
    session_id: String,
    /// The Session's working directory, as hooks receive it.
    project_dir: String,
}

/// Renders a Skill body for one load: `${CLAUDE_SESSION_ID}`,
/// `${LACUS_SESSION_ID}`, `${CLAUDE_PROJECT_DIR}`, and `${LACUS_PROJECT_DIR}`
/// are expanded and author-written injected shell commands are extracted from
/// `skill.body` BEFORE untrusted `$ARGUMENTS`/positional/named arguments are
/// substituted (so arguments cannot expand host variables or inject new shell
/// commands); an unused argument string is appended when `append_unused` is set.
fn render_instructions(
    skill: &SkillDefinition,
    arguments: Option<&str>,
    append_unused: bool,
    vars: &LoadVars,
) -> String {
    let raw_arguments = arguments.unwrap_or("").trim();
    let items = split_arguments(raw_arguments);
    let accepts_arguments = skill.argument_hint.is_some() || !skill.arguments.is_empty();
    let body_with_vars = skill
        .body
        .replace("${CLAUDE_SESSION_ID}", &vars.session_id)
        .replace("${LACUS_SESSION_ID}", &vars.session_id)
        .replace("${CLAUDE_PROJECT_DIR}", &vars.project_dir)
        .replace("${LACUS_PROJECT_DIR}", &vars.project_dir);
    let (body_without_bang, raw_commands) = extract_commands(&body_with_vars);
    let (mut with_commands, mut received) = substitute_arguments(
        &body_without_bang,
        &skill.arguments,
        &items,
        raw_arguments,
        accepts_arguments,
    );
    let mut commands = Vec::with_capacity(raw_commands.len());
    let mut seen = std::collections::BTreeSet::new();
    for command in raw_commands {
        match command {
            InjectedCommand::Inline(cmd) => {
                let (rendered_cmd, used) = substitute_arguments(
                    &cmd,
                    &skill.arguments,
                    &items,
                    raw_arguments,
                    accepts_arguments,
                );
                received |= used;
                if !rendered_cmd.trim().is_empty() && seen.insert(rendered_cmd.clone()) {
                    commands.push(InjectedCommand::Inline(rendered_cmd));
                }
            }
            InjectedCommand::Fence(content) => {
                let (rendered_content, used) = substitute_arguments(
                    &content,
                    &skill.arguments,
                    &items,
                    raw_arguments,
                    accepts_arguments,
                );
                received |= used;
                if !rendered_content.trim().is_empty() && seen.insert(rendered_content.clone()) {
                    commands.push(InjectedCommand::Fence(rendered_content));
                }
            }
        }
    }
    if append_unused && !raw_arguments.is_empty() && !received {
        with_commands.push_str("\n\nARGUMENTS: ");
        with_commands.push_str(raw_arguments);
    }
    if commands.is_empty() {
        return with_commands;
    }
    let mut text = String::from(
        "Before following these instructions, run each of these shell commands in the session's working directory with your shell tool, and use its output wherever the instructions show the command:\n",
    );
    for (index, command) in commands.iter().enumerate() {
        match command {
            InjectedCommand::Inline(command) => {
                text.push_str(&format!("{}. `{command}`\n", index + 1));
            }
            InjectedCommand::Fence(content) => {
                text.push_str(&format!("{}. ```\n{content}\n```\n", index + 1));
            }
        }
    }
    text.push('\n');
    text.push_str(&with_commands);
    text
}

fn split_arguments(input: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        match quote {
            Some(active) if ch == active => quote = None,
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                started = true;
            }
            None if ch.is_whitespace() => {
                if started {
                    items.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            None => {
                current.push(ch);
                started = true;
            }
        }
    }
    if started {
        items.push(current);
    }
    items
}

fn is_name_byte(byte: Option<u8>) -> bool {
    byte.is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn escapes_placeholder(
    body: &str,
    dollar: usize,
    names: &[String],
    accepts_arguments: bool,
) -> bool {
    let rest = &body[dollar + 1..];
    let next = dollar + 1;
    if rest.starts_with("ARGUMENTS") {
        let after = next + "ARGUMENTS".len();
        let character = body.as_bytes().get(after).copied();
        if character == Some(b'[') || !is_name_byte(character) {
            return true;
        }
    }
    if !accepts_arguments {
        return false;
    }
    let bytes = body.as_bytes();
    if bytes.get(next).is_some_and(u8::is_ascii_digit) {
        let digits_len = bytes[next..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        return !is_name_byte(bytes.get(next + digits_len).copied());
    }
    names.iter().any(|name| {
        rest.starts_with(name.as_str()) && !is_name_byte(bytes.get(next + name.len()).copied())
    })
}

fn substitute_arguments(
    body: &str,
    names: &[String],
    items: &[String],
    raw_arguments: &str,
    accepts_arguments: bool,
) -> (String, bool) {
    let bytes = body.as_bytes();
    let mut output = String::with_capacity(body.len());
    let mut received = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if bytes.get(i + 1) == Some(&b'$') => {
                if escapes_placeholder(body, i + 1, names, accepts_arguments) {
                    output.push('$');
                } else {
                    output.push('\\');
                    output.push('$');
                }
                i += 2;
            }
            b'$' => {
                let rest = &body[i + 1..];
                if let Some(after) = rest.strip_prefix("ARGUMENTS") {
                    let after_pos = i + 1 + "ARGUMENTS".len();
                    if let Some(bracketed) = after.strip_prefix('[') {
                        let digits_len = bracketed.bytes().take_while(u8::is_ascii_digit).count();
                        if digits_len > 0 && bracketed.as_bytes().get(digits_len) == Some(&b']') {
                            let end = after_pos + 1 + digits_len + 1;
                            let index = bracketed[..digits_len].parse::<usize>().ok();
                            match index.and_then(|index| items.get(index)) {
                                Some(item) => {
                                    output.push_str(item);
                                    received = true;
                                }
                                None => output.push_str(&body[i..end]),
                            }
                            i = end;
                            continue;
                        }
                    } else if !is_name_byte(bytes.get(after_pos).copied()) {
                        output.push_str(raw_arguments);
                        received = true;
                        i = after_pos;
                        continue;
                    }
                }
                if accepts_arguments {
                    if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                        let digits_len = bytes[i + 1..]
                            .iter()
                            .take_while(|byte| byte.is_ascii_digit())
                            .count();
                        let after_pos = i + 1 + digits_len;
                        if !is_name_byte(bytes.get(after_pos).copied()) {
                            let index = body[i + 1..after_pos].parse::<usize>().ok();
                            match index.and_then(|index| items.get(index)) {
                                Some(item) => {
                                    output.push_str(item);
                                    received = true;
                                }
                                None => output.push_str(&body[i..after_pos]),
                            }
                            i = after_pos;
                            continue;
                        }
                    } else {
                        let mut matched = None;
                        for (index, name) in names.iter().enumerate() {
                            if rest.starts_with(name.as_str()) {
                                let after_pos = i + 1 + name.len();
                                if !is_name_byte(bytes.get(after_pos).copied()) {
                                    matched = Some((index, after_pos));
                                    break;
                                }
                            }
                        }
                        if let Some((index, after_pos)) = matched {
                            if let Some(item) = items.get(index) {
                                output.push_str(item);
                                received = true;
                            }
                            i = after_pos;
                            continue;
                        }
                    }
                }
                output.push('$');
                i += 1;
            }
            _ => {
                let ch = body[i..].chars().next().unwrap();
                output.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    (output, received)
}

enum InjectedCommand {
    Inline(String),
    Fence(String),
}

fn split_line_ending(line: &str) -> (&str, &str) {
    if let Some(line) = line.strip_suffix("\r\n") {
        (line, "\r\n")
    } else if let Some(line) = line.strip_suffix('\n') {
        (line, "\n")
    } else {
        (line, "")
    }
}

fn extract_commands(body: &str) -> (String, Vec<InjectedCommand>) {
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let mut output = String::with_capacity(body.len());
    let mut commands = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut in_fence: Option<(char, usize)> = None;
    let mut i = 0;
    while i < lines.len() {
        let (line, ending) = split_line_ending(lines[i]);
        let trimmed = line.trim_start();
        if let Some((fence_ch, open_len)) = in_fence {
            output.push_str(lines[i]);
            let run_len = trimmed.chars().take_while(|&c| c == fence_ch).count();
            if run_len >= open_len && trimmed[run_len..].trim().is_empty() {
                in_fence = None;
            }
            i += 1;
            continue;
        }
        if line.starts_with("```!") {
            let close = (i + 1..lines.len()).find(|&j| {
                let (candidate, _) = split_line_ending(lines[j]);
                candidate.trim() == "```"
            });
            if let Some(j) = close {
                output.push_str("```");
                output.push_str(ending);
                let mut content_lines = Vec::with_capacity(j - i - 1);
                for content in &lines[i + 1..j] {
                    output.push_str(content);
                    let (content_line, _) = split_line_ending(content);
                    content_lines.push(content_line.to_owned());
                }
                output.push_str(lines[j]);
                let content = content_lines.join("\n");
                if seen.insert(content.clone()) {
                    commands.push(InjectedCommand::Fence(content));
                }
                i = j + 1;
                continue;
            }
        }
        // Skip ordinary Markdown fenced code blocks (``` or ~~~) per CommonMark:
        // a backtick fence info string cannot contain backticks, so inline code
        // like ```` ```foo``` ```` at line start is not misread as an unclosed fence.
        if let Some(first) = trimmed.chars().next()
            && (first == '`' || first == '~')
        {
            let run_len = trimmed.chars().take_while(|&c| c == first).count();
            if run_len >= 3 && (first == '~' || !trimmed[run_len..].contains('`')) {
                in_fence = Some((first, run_len));
                output.push_str(lines[i]);
                i += 1;
                continue;
            }
        }
        let transformed = inject_inline_commands(line, &mut commands, &mut seen);
        output.push_str(&transformed);
        output.push_str(ending);
        i += 1;
    }
    (output, commands)
}

fn inject_inline_commands(
    line: &str,
    commands: &mut Vec<InjectedCommand>,
    seen: &mut std::collections::BTreeSet<String>,
) -> String {
    let bytes = line.as_bytes();
    let mut output = String::with_capacity(line.len());
    let mut copy_from = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'!'
            && (i == 0
                || line[..i]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace))
            && bytes.get(i + 1) == Some(&b'`')
            && let Some(offset) = line[i + 2..].find('`')
        {
            let end = i + 2 + offset;
            let command = &line[i + 2..end];
            if !command.is_empty() {
                output.push_str(&line[copy_from..i]);
                output.push('`');
                output.push_str(command);
                output.push('`');
                if seen.insert(command.to_owned()) {
                    commands.push(InjectedCommand::Inline(command.to_owned()));
                }
                i = end + 1;
                copy_from = i;
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    output.push_str(&line[copy_from..]);
    output
}

/// The `skills` submit check (Hooks A.6.2): an operator's `$skill: <name>`
/// references load those Skills with the same input, before the model sees
/// it.
struct SkillSubmitCheck {
    skills: Arc<SessionSkills>,
    /// The part's lifetime: a stopped or reloading part adds nothing.
    stopped: CancellationToken,
    vars: Arc<LoadVars>,
}
impl CheckSubmission for SkillSubmitCheck {
    fn check(
        &self,
        request: SubmitCheckRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, SubmitCheckReply> {
        Box::pin(async move {
            let interrupted = || HostError::Cancelled("the entry's call was interrupted".into());
            if cancel.is_cancelled() {
                return Err(interrupted());
            }
            let nothing = SubmitCheckReply::Proceed { blocks: Vec::new() };
            // A branch's first input is built from its prompt alone.
            if request.entry == SubmitEntry::Branch {
                return Ok(nothing);
            }
            let Some(user) = request.user.as_ref() else {
                return Ok(nothing);
            };
            let names = referenced(&user.content);
            if names.is_empty() {
                return Ok(nothing);
            }
            let arguments = skill_arguments(&user.content);
            // A stopped part, or an unavailable view, has no opinion.
            if self.stopped.is_cancelled() {
                return Ok(nothing);
            }
            let Ok(view) = self.skills.current() else {
                return Ok(nothing);
            };
            // A steer of a queued input carries the block the input already
            // loaded: its reference must not load the Skill a second time.
            let already: std::collections::BTreeSet<String> = user
                .content
                .iter()
                .enumerate()
                .filter_map(|(index, block)| existing_skill(index, block))
                .collect();
            let mut seen = std::collections::BTreeSet::new();
            let mut blocks = Vec::new();
            for name in names {
                if cancel.is_cancelled() {
                    return Err(interrupted());
                }
                let Some(skill) = view.find(&name) else {
                    continue;
                };
                if already.contains(&crate::context_block::attr(&skill.name))
                    || !seen.insert(skill.name.clone())
                {
                    continue;
                }
                let body = crate::context_block::text(&skill_text(
                    skill,
                    arguments.as_deref(),
                    false,
                    &self.vars,
                ));
                blocks.push(crate::context_block::element(
                    "lacus-skill",
                    &[("name", skill.name.as_str())],
                    &body,
                ));
            }
            Ok(SubmitCheckReply::Proceed { blocks })
        })
    }
}

/// The arguments an operator's message carries for a `$skill:` reference: its
/// own text blocks without the references, joined and trimmed, or `None` when
/// they say nothing else.
fn skill_arguments(content: &[ContentBlock]) -> Option<String> {
    let mut words = Vec::new();
    for (index, block) in content.iter().enumerate() {
        if runtime_block(index, block) {
            continue;
        }
        if let ContentBlock::Text { text } = block {
            words.push(unreferenced(text));
        }
    }
    let words = words.join("\n");
    let arguments = words.trim();
    (!arguments.is_empty()).then(|| arguments.to_owned())
}

/// Whether a text block after the first is runtime content: the prompt guide
/// says the operator's words carry no runtime tag, and every runtime block
/// starts with `<lacus-`, the same test `operator_input` uses in the Hooks
/// runner. The first block is always the operator's own.
fn runtime_block(index: usize, block: &ContentBlock) -> bool {
    if index == 0 {
        return false;
    }
    let ContentBlock::Text { text } = block else {
        return false;
    };
    text.starts_with("<lacus-")
}

/// The Skill name an existing block already loaded, as its attribute holds
/// it: a text block after the first that starts with the marker.
fn existing_skill(index: usize, block: &ContentBlock) -> Option<String> {
    if index == 0 {
        return None;
    }
    let ContentBlock::Text { text } = block else {
        return None;
    };
    let rest = text.strip_prefix("<lacus-skill name=\"")?;
    let name = rest.split('"').next()?;
    (!name.is_empty()).then(|| name.to_owned())
}

/// The Skill names the operator's own text references, in order. A runtime
/// block is not the operator's text, so a steer follows no reference inside
/// it.
fn referenced(content: &[ContentBlock]) -> Vec<String> {
    let mut names = Vec::new();
    for (index, block) in content.iter().enumerate() {
        if runtime_block(index, block) {
            continue;
        }
        let ContentBlock::Text { text } = block else {
            continue;
        };
        references(text, &mut names);
    }
    names
}

/// What an operator message says in the operator's own words, as a Session's
/// title and previews read it: its text blocks but the runtime ones (a loaded
/// Skill's), each without its `$skill:` references, trimmed. A message that
/// says nothing but references reads as the names it references.
pub fn operator_words(content: &[ContentBlock]) -> String {
    let mut words = Vec::new();
    for (index, block) in content.iter().enumerate() {
        if runtime_block(index, block) {
            continue;
        }
        if let ContentBlock::Text { text } = block {
            words.push(unreferenced(text));
        }
    }
    let words = words.join("\n");
    match words.trim() {
        "" => referenced(content).join(" "),
        words => words.to_owned(),
    }
}

/// `text` without the Skill references `references` reads in it: each
/// `$skill:`, the spaces after it, the name and the spaces on its line after
/// that. A `$skill:` with no name after it is no reference and stays.
fn unreferenced(text: &str) -> String {
    let mut words = String::with_capacity(text.len());
    let mut from = 0;
    while let Some(at) = text[from..].find("$skill:") {
        let start = from + at;
        let after = start + "$skill:".len();
        let rest = text[after..].trim_start();
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let next = after + (text[after..].len() - rest.len()) + end;
        if end == 0 {
            words.push_str(&text[from..next]);
            from = next;
            continue;
        }
        words.push_str(&text[from..start]);
        from = next + (text[next..].len() - text[next..].trim_start_matches([' ', '\t']).len());
    }
    words.push_str(&text[from..]);
    words
}

/// Pushes the Skill names `text` references: `$skill:`, optional spaces, then
/// the run of non-whitespace characters that follows, matched exactly.
fn references(text: &str, names: &mut Vec<String>) {
    let mut from = 0;
    while let Some(at) = text[from..].find("$skill:") {
        let after = from + at + "$skill:".len();
        let rest = text[after..].trim_start();
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        if end > 0 {
            names.push(rest[..end].to_owned());
        }
        from = after + (text[after..].len() - rest.len()) + end;
    }
}

struct SkillTool {
    skills: Arc<SessionSkills>,
    stopped: CancellationToken,
    vars: Arc<LoadVars>,
}
impl ToolHandler for SkillTool {
    fn is_read_only_hint(&self) -> bool {
        true
    }
    fn execute(
        &self,
        call: ToolCall,
        _: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("skill load cancelled".into()));
            }
            let Some(name) = call.input.get("skill_name").and_then(|name| name.as_str()) else {
                return Ok(ToolResult::error(
                    "Invalid input: skill_name must be a string",
                ));
            };
            if self.stopped.is_cancelled() {
                return Err(HostError::Cancelled("skills reloading".into()));
            }
            let view = match self.skills.current() {
                Ok(view) => view,
                Err(error) => return Ok(failure(format!("Skills unavailable: {error}"))),
            };
            let skill = match view.find(name) {
                Some(skill) => skill.clone(),
                None if view.disabled.contains(name) => {
                    return Ok(failure(format!("Skill is disabled: {name}")));
                }
                None => {
                    let suggestions = view.suggest(name, 3);
                    if suggestions.is_empty() {
                        return Ok(failure(format!("Unknown skill: {name}")));
                    }
                    return Ok(failure(format!(
                        "Unknown skill: {name}. Did you mean: {}?",
                        suggestions.join(", ")
                    )));
                }
            };
            if !skill.model_invocable {
                return Ok(failure(format!(
                    "Skill {} can only be invoked by the user",
                    skill.name
                )));
            }
            let arguments = call
                .input
                .get("arguments")
                .and_then(|arguments| arguments.as_str());
            let content = skill_text(&skill, arguments, true, &self.vars);
            let structured = serde_json::json!({
                "success": true,
                "name": skill.name,
                "description": skill.description,
                "allowedTools": skill.allowed_tools,
                "filePath": skill.file_path.to_string_lossy(),
            });
            Ok(ToolResult {
                structured_content: structured.as_object().cloned(),
                ..ToolResult::text(content)
            })
        })
    }
}

fn failure(message: String) -> ToolResult {
    let structured = serde_json::json!({ "success": false, "error": message });
    ToolResult {
        structured_content: structured.as_object().cloned(),
        ..ToolResult::error(message)
    }
}

/// Branch part: while the branch is loaded, has Prompt adopt the Skill list
/// when the Session's view changes. Prompt delivers the list at
/// `branch/start` and `branch/resume`.
pub struct SkillsBranch {
    skills: Arc<SessionSkills>,
}
impl SkillsBranch {
    /// The Session's view, for entry points that reach Skills through a branch.
    pub fn session(&self) -> Arc<SessionSkills> {
        self.skills.clone()
    }
}

pub struct SkillsBranchPlugin {
    skills: Key<SessionSkills>,
    phase: Key<BranchLifecycle>,
    configure: Key<dyn ConfigureControl>,
    branch: Key<SkillsBranch>,
}
impl SkillsBranchPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            skills: names.key()?,
            phase: names.key()?,
            configure: names.key()?,
            branch: names.key()?,
        })
    }
}
impl DynPlugin for SkillsBranchPlugin {
    fn name(&self) -> &str {
        "SkillsBranch"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.skills.erase(),
            self.phase.erase(),
            self.configure.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let skills = ctx.require_at(&self.skills)?;
            let phase = ctx.require_at(&self.phase)?;
            let configure = ctx.require_at(&self.configure)?;
            let lifecycle = ctx.cancellation_token();
            let mut changed = skills.changed.subscribe();
            changed.mark_unchanged();
            let tasks = TaskTracker::new();
            tasks.spawn(async move {
                tokio::select! {
                    _ = lifecycle.cancelled() => return,
                    active = phase.activated() => if !active { return },
                }
                loop {
                    tokio::select! {
                        _ = lifecycle.cancelled() => return,
                        _ = phase.closing() => return,
                        result = changed.changed() => if result.is_err() { return },
                    }
                    let update = ConfigureUpdate {
                        sources: targets([LIST]),
                        model: None,
                    };
                    tokio::select! {
                        _ = lifecycle.cancelled() => return,
                        result = configure.clone().configure(update) => if let Err(error) = result {
                            tracing::warn!(%error, "Skill list was not adopted");
                        },
                    }
                }
            });
            ctx.effect(move || async move {
                tasks.close();
                tasks.wait().await;
                Ok(())
            })?;
            ctx.provide_at(self.branch.clone(), Arc::new(SkillsBranch { skills }))?;
            Ok(Effect::Done)
        })
    }
}
