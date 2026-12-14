//! Claude Code tool names as Lacus tools: what a Claude Code agent's `tools`
//! and `disallowedTools` lists come to.
use std::collections::HashSet;

/// The tools a member gets when an agent only says which tools it may not use.
pub const STANDARD_MEMBER_TOOLS: &[&str] = &[
    "read",
    "write",
    "edit",
    "glob",
    "grep",
    "exec",
    "exec_stop",
    "web_fetch",
    "web_search",
    "todo_write",
    "agent",
    "skill",
    "lsp",
    "wait",
    "recall",
    "present",
    "ask_user",
];

/// Lacus 自己的工具名，原样保留。
const LACUS_TOOLS: &[&str] = &[
    "read",
    "write",
    "edit",
    "glob",
    "grep",
    "present",
    "exec",
    "exec_stop",
    "web_search",
    "web_fetch",
    "todo_write",
    "agent",
    "skill",
    "lsp",
    "wait",
    "recall",
    "mark_chapter",
    "exit_plan_mode",
    "sessions",
    "show_pane",
    "terminal",
    "terminal_run",
    "ask_user",
    "computer",
    "memory",
    "schedule_wakeup",
    "settings",
];

/// Splits a tool list written as one string at commas or whitespace outside parentheses.
pub fn split_tool_list(value: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for c in value.chars() {
        if c == '(' {
            depth += 1;
            current.push(c);
        } else if c == ')' {
            depth = depth.saturating_sub(1);
            current.push(c);
        } else if depth == 0 && (c == ',' || c.is_whitespace()) {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                items.push(trimmed.to_owned());
            }
            current.clear();
        } else {
            current.push(c);
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        items.push(trimmed.to_owned());
    }
    items
}

/// The Lacus tools for the tool names a Claude Code file lists, each once, in
/// the order first named. A name with arguments in parentheses
/// (`Bash(git diff:*)`, `Agent(explore)`) counts as the bare name; names Lacus
/// has no tool for are left out.
pub fn lacus_tool_names<I, S>(names: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for name in names {
        let trimmed = name.as_ref().trim();
        let bare = if trimmed.contains('(') && trimmed.ends_with(')') {
            trimmed
                .split_once('(')
                .map(|(before, _)| before.trim())
                .unwrap_or(trimmed)
        } else {
            trimmed
        };
        if bare.is_empty() {
            continue;
        }
        for &tool in mapped_tools(bare) {
            if seen.insert(tool) {
                result.push(tool.to_owned());
            }
        }
    }
    result
}

fn mapped_tools(name: &str) -> &'static [&'static str] {
    match name {
        "Read" | "NotebookRead" => &["read"],
        "Write" => &["write"],
        "Edit" | "MultiEdit" | "NotebookEdit" => &["edit"],
        "Glob" | "LS" => &["glob"],
        "Grep" => &["grep"],
        "Bash" => &["exec", "exec_stop"],
        "KillShell" | "KillBash" | "TaskStop" => &["exec_stop"],
        "WebFetch" => &["web_fetch"],
        "WebSearch" => &["web_search"],
        "TodoWrite" | "TodoRead" | "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" => {
            &["todo_write"]
        }
        "Task" | "Agent" => &["agent"],
        "Skill" => &["skill"],
        "LSP" => &["lsp"],
        "AskUserQuestion" => &["ask_user"],
        "ExitPlanMode" => &["exit_plan_mode"],
        _ => LACUS_TOOLS
            .iter()
            .position(|tool| *tool == name)
            .map_or(&[][..], |index| &LACUS_TOOLS[index..=index]),
    }
}
