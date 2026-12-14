# PromptSources

Status: Draft (#548). Requirements: [model-facing prompts §7 and §9.1](../model-prompts.md#7-language). Rules: [design rules](../../architecture/rust-agent/principles.md) §1, §4 and §5, [ADR 002](../../adr/002-plugin-scope.md). Scope: Session. Language: Rust. The current capability is on [PromptSources](../../architecture/rust-agent/plugins/PromptSources.md)'s capability page.

PromptSources provides the Session's named prompt sources and the Session's prompt registry. It owns the words of the sources it authors — the base prompt and the shell guidance — and carries, but does not own, the host's system prompt and the user's and the project's `AGENTS.md`. It states the runtime environment and the date as facts. It contributes no input-guide entry: the markers it feeds are Prompt's, which writes them and explains them ([Prompt §4](Prompt.md#4-the-built-in-entries-and-their-writers)).

## 1. Sources and their classes

Each source is one name with an owner, a delivery and a class ([model-facing prompts §4](../model-prompts.md#4-protocol-and-policy)). The class is per text, not per source, where a source's block mixes them.

| Source | Delivery | Order | Author | Class |
| --- | --- | --- | --- | --- |
| `lacus/base` | System | 0 | PromptSources | Policy |
| `lacus/output-style` | System | 20 | The App Server's OutputStyle part (§3.1) | Policy |
| `lacus/session` | System | 50 | The host or the profile | Content |
| `lacus/instructions/project` | Context (`<lacus-rule>`) | 100 | The project | Content |
| `lacus/instructions/user` | Context (`<lacus-rule>`) | 110 | The user | Content |
| `lacus/output-style/custom` | Context (`<lacus-rule>`) | 120 | The user, carried by the App Server's OutputStyle part (§3.1) | Content |
| `lacus/environment/context` | State (`<lacus-state>`) | 200 | PromptSources | Facts, plus two guidance texts (§1.2) |
| `lacus/environment/date` | State (`<lacus-state>`) | 210 | PromptSources | Fact |
| `lacus/language` | State (`<lacus-state>`) | 220 | The App Server's ReplyLanguage part (§3) | Fact |

### 1.1 Policy

`lacus/base` is policy: the identity sentence and the rules — safety, tone, objectivity, engineering, git, working method, ending a turn, and the linking conventions. It is guidance about how to work; the runtime behaves the same whatever it says.

The shell guidance is policy too. It is the sentence the environment source carries for the operator's shell (`Use POSIX shell syntax. …`, or the PowerShell, cmd, Git Bash and other editions), plus the file-encoding guidance on Windows: how to quote, how to invoke a path with spaces, which legacy encodings to ask the read tool for. None of it states a runtime fact.

Both are replaceable at PromptSources' factory configuration (§2); the product sets neither, so a candidate runs through the shipped assembly ([model-facing prompts §8.1](../model-prompts.md#81-the-rule)).

### 1.2 Facts, and the report on the environment source

The environment source states facts: the working directory, each of the Session's additional directories (`<additional_directory>`, [environments §2.4](../environments.md#24-what-a-session-does-with-them)), the home directory, the shell's executable and edition, its output encoding, the platform, and the time zone. The date source states the date, in the process's local time zone.

**Two texts in the environment source are guidance, not facts**: `shell_guidance` and `file_encoding_guidance`. They tell the model how to work; the runtime would behave identically if they said something else, and they are false of nothing. They stay where they are — inside the environment block, as the model reads them today — and they become policy members of the factory configuration. Moving them out of the state block would change what every request carries, which is a text change this issue does not make.

### 1.3 Content

`lacus/session` is the host's or the profile's system prompt: carried, never edited. The user's and the project's `AGENTS.md` are the instruction bodies: read as files, escaped with the context-block escape rule so their text cannot forge a marker, and carried verbatim — the project's with a one-line header naming its path and that it applies to that directory and below, the user's with a header naming it as `~/AGENTS.md`. The project body is the nearest `AGENTS.md` of the working directory followed by the nearest one of each additional directory, each with its own header; a file already carried and the user's own `AGENTS.md` are not carried again. An `AGENTS.md` body is neither summarized, rewritten nor trimmed beyond the surrounding whitespace. A missing or unreadable file produces no entry rather than an empty one. The operator's own output style (§3.1) is content the same way: their words, escaped and carried verbatim.

#### Claude Code instruction files

Claude Code's instruction files are carried as content too. At project level they are read only when the working directory and the directories above it hold no `AGENTS.md`, or when the nearest `AGENTS.md` is the user's own `~/AGENTS.md`: a user's file is not a project's. The read runs from the highest directory of that range, the filesystem root excluded, down to the working directory; each directory contributes, in order, `CLAUDE.md`, `.claude/CLAUDE.md`, `CLAUDE.local.md` and the `.md` rules under `.claude/rules` (recursively, sorted by name). At the home directory level, `.claude/CLAUDE.md` and `.claude/rules` are user-level files and are not read here. `CLAUDE.md` and `.claude/CLAUDE.md` carry the header `# Project instructions (<path>; applies to this directory and below)`, `CLAUDE.local.md` carries `# Personal project instructions (<path>; applies to this directory and below)`, and a rule carries `# Project rule (<path>)`. Without `~/AGENTS.md`, the user level is read as `~/.claude/CLAUDE.md` under `# User instructions (~/.claude/CLAUDE.md)` and the rules under `~/.claude/rules` each under `# User rule (<path>)`. An empty `~/AGENTS.md` keeps them out: with it, the user level has no entry. Additional directories keep to their nearest `AGENTS.md`.

`@path` imports are expanded in these files only, not in `AGENTS.md`. A path is relative to the file that holds it, `~/` names the home directory, and a backslash before a space escapes the space in the path. Expansion stops after four hops, skips inline code and fenced code blocks, and places each imported file immediately after its importer as its own section headed `# Imported instructions (<path>; imported by <importer>)`, with `<path>` the imported file's resolved path. A project-level file imports only files inside its directory — for a file under `.claude`, the directory that holds `.claude`; an import that resolves outside it, or a symlink to one, is not read, so a cloned repository cannot draw local private files into the context. User-level files have no such limit. A file is carried only once.

Other processing applies to these files alone: block-level HTML comments (a line starting with `<!-- ... -->`, outside code blocks) are dropped, and a file larger than 1 MiB, unreadable or not UTF-8 is skipped without failing the Session. A rule whose frontmatter has `paths` is not inlined; instead the level's instructions end with a `# Path-specific rules` section listing each rule file and its patterns and telling the model to read the rule before reading or writing a matching file. Changes to these files are picked up by the existing periodic check, as `AGENTS.md` changes are.

## 2. Policy at the factory configuration

The factory configuration carries the three policy texts, in the shape [the summary strategy's](../plugins/ContextCompaction.md#134-evaluation) optional system prompt uses: an optional member each, `None` keeping the built-in text, and the product profile setting none of them.

| Member | Replaces |
| --- | --- |
| `base` | `lacus/base`'s identity and rules |
| `shell_guidance` | The shell guidance the environment source carries, per shell edition |
| `file_encoding_guidance` | The file-encoding guidance the environment source carries |

A candidate is installed through the shipped assembly — the same plugin, constructed with a configuration — never by patching text at a request boundary ([model-facing prompts §8.1](../model-prompts.md#81-the-rule)).

## 3. The "Agent prompt language" state source

The source names the language the model writes to the operator in ([model-facing prompts §7](../model-prompts.md#7-language)). It settles the case where the operator's environment language and their messages' language disagree — English logs or code pasted into a Chinese session — by making the answer language an explicit choice instead of an inference from the last message.

**The block.** Source `lacus/language`, delivery State, order 220, so it follows the environment and the date. Its body is one sentence, the language named in English:

```text
<lacus-state source="lacus/language">The operator set this session's reply language to Simplified Chinese, whatever language their messages, the files or the tool results are in.</lacus-state>
```

The body states the setting itself, and asks for nothing: a state block is read as the situation, never as an instruction, and it names the language the model writes to the operator in ([model-facing prompts §7](../model-prompts.md#7-language)). The language names are the ones the operator selects — English, Simplified Chinese, Traditional Chinese, Japanese, Korean, Bahasa Indonesia, German, French, Spanish, Portuguese (Brazil), Portuguese (Portugal). The sentence's wording is policy: it is judged against the current text when the source is built ([model-facing prompts §8](../model-prompts.md#8-judging-a-change)), and this design does not build it.

**No selection, no block.** When the operator has chosen no language — the system default — the source produces no entry and the base sentence's rule stands.

**The carrier.** The App Server carries the choice in its `reply-language` Settings source (`reply-language.json`, user scope): `{"language": code}`, the code one of the interface locales' (`en`, `zh-CN`, `ja`, `ko`, `zh-Hant`, `id`, `de`, `fr`, `es`, `pt-BR`, `pt-PT`), absent or `null` for no choice. The Web workspace's Agent defaults set it; the CLI's `/language` still saves only the interface locale, in the client's own file. The App Server's `ReplyLanguage` Session part ([reply_language.rs](../../../crates/lacus-app-server/src/reply_language.rs)) registers `lacus/language` with PromptRegistry and reads the source on each load. A member's Session has no such source: a member writes to the agent that assigned it, not to the operator. The source is not one PromptSourcesBranch checks, so Prompt adopts the entry when a branch opens and a change reaches the Sessions started after it.

### 3.1 The output style source

The operator chooses how the model writes to them while it works, as Claude Code's output styles do: **Default**, the base prompt's tone; **Explanatory**, which adds short insights about the patterns and trade-offs of the code at hand, as `> [!TIP]` callouts; **Learning**, which adds the same insights and hands the operator small, instructive pieces of code to write, marked `TODO(human)`, waiting for them before going on; or **one of their own**, as Claude Code's custom output styles: a name, a line on what it does, and instructions in the operator's words.

**The block.** Source `lacus/output-style`, delivery System, order 20, so it follows the base prompt whose tone it adjusts. Its body is the chosen style's guidance, headed `# Output style: …`; the default style produces no entry. The guidance is policy, like the base prompt's tone ([model-facing prompts §8](../model-prompts.md#8-judging-a-change)).

**The operator's own style.** Source `lacus/output-style/custom`, delivery Context, order 120, after the user's `~/AGENTS.md`. Its words are the operator's, so it is a user-scope rule, never System text ([model-facing prompts §5](../model-prompts.md#5-scopes), rule 3): its body is a heading naming the style, one sentence that the operator wrote and chose it for how the model writes to them and that it takes the place of any other output style in the instructions, then the instructions, the name and the instructions escaped with the context-block escape rule. A Session that adopted a built-in style's system entry and later loads the operator's own reads that sentence, so the newer choice wins. It produces no entry unless the choice names one of the operator's styles that exists. Being a rule, a change reaches a running Session when its branch opens or resumes, as an `AGENTS.md` change does, without forking the cached prefix.

**The carrier.** The App Server's `output-style` Settings source (`output-style.json`, user scope): `{"style": "explanatory" | "learning" | "custom:<name>"}`, absent or `null` for the default. The operator's own styles are a second source, `output-styles` (`output-styles.json`, user scope): `{"styles": {"<name>": {"description"?, "instructions"}}}`, at most 32, each name at most 40 characters with no white space at either end, the description at most 300 characters and only for choosing, the instructions at most 32,000. The Web workspace's Agent defaults set the choice; its Output styles page sets both. The App Server's `OutputStyle` Session part ([output_style.rs](../../../crates/lacus-app-server/src/output_style.rs)) registers the source with PromptRegistry and reads the setting on each load, with the operator's own style's source beside it; a member's Session has neither, as for the reply language. Being a system entry, it is adopted when a branch opens: a change reaches the Sessions started after it and never forks a running Session's cached prefix.

## 4. Dependencies

| Service | Purpose |
| --- | --- |
| `S:PromptRegistry` | Register each source by name, until this part unloads |
| `P:HostPlatform` | Home, environment and the operator's shell |
| `S:SessionConfig` | Working directory and the host's system prompt |

## 5. Cross-module requirements

1. **The operator's language for the Session** (§3): met by the App Server's `reply-language` Settings source and its `ReplyLanguage` part, which fills the block.
2. **The plugin bridge** ([Prompt §6.1](Prompt.md#61-the-plugin-bridge)): no further requirement reaches PromptSources; the markers its sources feed are Prompt's, and Prompt's page raises what they need.

## 6. Rule check

| Rule | How this design complies |
| --- | --- |
| §1 Plugins and capabilities bounded | The sources, their classes and their texts are PromptSources'; the guide's frame and the entries of the markers it writes are Prompt's |
| §3 Orthogonality | The sources travel on the existing prompt-source contract; this design adds no route of its own |
| §4 rule 1 Apply registers, cleanup releases | The sources register from `apply` and end with the part's generation |
| §4 rule 6 Context from consumed events | Sources keep reaching the model through adoption and Append inputs; this design adds no path |
| §4 rule 7 Public events and services | No new service: the language source is one more name in an existing set, and so is the operator's own style |
| §4 rule 8 Infrastructure unchanged | None is changed. The language fact is a Settings source of the App Server's, read through the existing Settings and prompt-source mechanisms |
| ADR 002 D1 Scope | The sources live in the Session, where their state lives |
| D4 Configuration | PromptSources adds no configuration file; the policy members are the plugin's factory configuration, as the summary strategy's system prompt is. The reply language is the App Server's `reply-language` Settings source, and the output style its `output-style` and `output-styles` sources |
| Model-facing prompts §5 rule 3 System holds only static text | The built-in styles' guidance is the product's fixed text, selected by a setting. The operator's own style is their words, so it arrives as a user-scope rule, as `~/AGENTS.md` does |
| D5 Language-neutral contracts | The language source is a state block, data on an existing channel |
| ADR 008 D2 No delivery status | The document states the design only |
| ADR 008 D3 Own scope only | The guide's route and the frame stay on [Prompt](Prompt.md)'s page |

## 7. Binding appendix

```rust
/// Factory configuration of the sources' policy texts. The product sets
/// none of them, so the built-in texts are in force.
#[derive(Clone, Default)]
pub struct PromptSourcesConfig {
    /// `lacus/base` in place of the built-in identity and rules.
    pub base: Option<Arc<str>>,
    /// The shell guidance the environment source carries, per edition.
    pub shell_guidance: Option<Arc<dyn Fn(ShellEdition) -> String + Send + Sync>>,
    /// The file-encoding guidance the environment source carries.
    pub file_encoding_guidance: Option<Arc<str>>,
}

impl PromptSourcesPlugin {
    /// The plugin with the built-in policy texts in force.
    pub fn new(names: &Names<'_>, today: Today) -> rutis::Result<Self>;
    /// The plugin with a candidate's texts at its factory configuration.
    pub fn with_config(
        names: &Names<'_>,
        today: Today,
        config: PromptSourcesConfig,
    ) -> rutis::Result<Self>;
}
```

The language source is bound outside this plugin, by the App Server's `ReplyLanguage` part: name `lacus/language`, delivery `State`, order 220, the body from the `reply-language` setting when one is chosen and no entry when none is.

The output style source is bound the same way, by the App Server's `OutputStyle` part: name `lacus/output-style`, delivery `System`, order 20, the body the guidance of the built-in style the `output-style` setting names and no entry for the default or one of the operator's own. The same part binds the operator's own style: name `lacus/output-style/custom`, delivery `Context`, order 120, the body the style the setting names as `custom:<name>` from the `output-styles` setting, and no entry otherwise.
