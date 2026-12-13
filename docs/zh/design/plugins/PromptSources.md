# PromptSources

状态：草案（#548）。需求：[面向模型的提示词 §7 与 §9.1](../model-prompts.md#7-语言)。规则：[设计规则](../../../architecture/rust-agent/principles.md) §1、§4 与 §5，[ADR 002](../../adr/002-plugin-scope.md)。作用域：Session。语言：Rust。当前能力见 [PromptSources](../../../architecture/rust-agent/plugins/PromptSources.md) 的能力页。English: [English](../../../design/plugins/PromptSources.md)。

PromptSources 提供 Session 的具名提示词来源和 Session 的提示词注册表。它拥有自己撰写的来源的措辞——base 提示词和 shell 指引——而承载但不拥有宿主的 system prompt 以及用户与项目的 `AGENTS.md`。它把运行时环境和日期作为事实陈述。它不贡献任何输入指南条目：它投递的标记是 Prompt 的，由 Prompt 写出并解释（[Prompt §4](Prompt.md#4-内建条目及其写入者)）。

## 1. 来源及其分类

每个来源是一个名字，带所有者、投递方式和分类（[面向模型的提示词 §4](../model-prompts.md#4-协议与策略)）。分类按文字而不是按来源，一个来源的块里混有两类时也一样。

| 来源 | 投递 | 顺序 | 作者 | 分类 |
| --- | --- | --- | --- | --- |
| `lacus/base` | System | 0 | PromptSources | 策略 |
| `lacus/output-style` | System | 20 | App Server 的 OutputStyle 部分（§3.1） | 策略 |
| `lacus/session` | System | 50 | 宿主或 profile | 内容 |
| `lacus/instructions/project` | Context（`<lacus-rule>`） | 100 | 项目 | 内容 |
| `lacus/instructions/user` | Context（`<lacus-rule>`） | 110 | 用户 | 内容 |
| `lacus/output-style/custom` | Context（`<lacus-rule>`） | 120 | 用户，由 App Server 的 OutputStyle 部分承载（§3.1） | 内容 |
| `lacus/environment/context` | State（`<lacus-state>`） | 200 | PromptSources | 事实，另有两段指引（§1.2） |
| `lacus/environment/date` | State（`<lacus-state>`） | 210 | PromptSources | 事实 |
| `lacus/language` | State（`<lacus-state>`） | 220 | App Server 的 ReplyLanguage 部分（§3） | 事实 |

### 1.1 策略

`lacus/base` 是策略：身份那句话和各项规则——安全、语气、客观、工程、git、工作方法、结束回合，以及链接约定。它是关于怎样工作的指引；无论它说什么，运行时都一样。

shell 指引也是策略。它是环境来源为操作者的 shell 携带的那句话（`Use POSIX shell syntax. …`，或 PowerShell、cmd、Git Bash 等版本），以及在 Windows 上的文件编码指引：怎样引用、怎样调用带空格的路径、向 read 工具请求哪种旧编码。它没有一句陈述运行时事实。

两者都可以在 PromptSources 的出厂配置里替换（§2）；产品一个都不设置，所以候选走的是随产品发布的装配（[面向模型的提示词 §8.1](../model-prompts.md#81-规则)）。

### 1.2 事实，以及对环境来源的报告

环境来源陈述事实：工作目录、Session 的每个附加目录（`<additional_directory>`，[环境 §2.4](../../../design/environments.md#24-what-a-session-does-with-them)）、home 目录、shell 的可执行文件与版本、它的输出编码、平台、时区。日期来源陈述日期，按进程的本地时区。

**环境来源里有两段文字是指引而不是事实**：`shell_guidance` 与 `file_encoding_guidance`。它们告诉模型怎样工作；即使换成别的说法，运行时也完全一样，而且它们不对任何运行时事实作出真假判断。它们留在原处——在环境块里，正如模型今天读到的——并成为出厂配置里的策略成员。把它们移出状态块会改变每次请求携带的内容，那是一次文字改动，本 issue 不做。

### 1.3 内容

`lacus/session` 是宿主或 profile 的 system prompt：承载，从不编辑。用户和项目的 `AGENTS.md` 是指令正文：按文件读取，用上下文块的转义规则转义，使它的文字无法伪造标记，然后原样承载——项目的那份加一行标明路径以及它适用于该目录及其子目录的抬头，用户的那份加一行标明它是 `~/AGENTS.md` 的抬头。项目正文依次是工作目录最近的 `AGENTS.md`，以及每个附加目录最近的 `AGENTS.md`，各带自己的抬头；已经承载过的文件和用户自己的 `AGENTS.md` 不再重复承载。两者都不被概括、改写或裁剪，只去掉首尾空白。文件缺失或不可读时不产生条目，而不是产生一个空条目。操作者自己的回复风格（§3.1）同样是内容：是操作者的话，转义后原样承载。

## 2. 策略在出厂配置

出厂配置承载这三段策略文字，形状与[摘要策略](../plugins/ContextCompaction.md#134-评估)那个可选的 system prompt 相同：各是一个可选成员，`None` 表示沿用内建文字，产品 profile 一个都不设置。

| 成员 | 替换 |
| --- | --- |
| `base` | `lacus/base` 的身份与规则 |
| `shell_guidance` | 环境来源携带的 shell 指引，按 shell 版本 |
| `file_encoding_guidance` | 环境来源携带的文件编码指引 |

候选通过随产品发布的装配装入——同一个插件，用一份配置构造——绝不在请求边界上打补丁（[面向模型的提示词 §8.1](../model-prompts.md#81-规则)）。

## 3. "Agent prompt language" 状态来源

这个来源指明模型对操作者书写所用的语言（[面向模型的提示词 §7](../model-prompts.md#7-语言)）。它解决操作者的环境语言与其消息语言不一致的情形——往中文会话里粘贴英文日志或代码——把回答语言变成明确的选择，而不是从上一条消息推断。

**块。** 来源 `lacus/language`，投递 State，顺序 220，排在环境与日期之后。正文是一句话，语言用英文名：

```text
<lacus-state source="lacus/language">The operator set this session's reply language to Simplified Chinese, whatever language their messages, the files or the tool results are in.</lacus-state>
```

正文陈述这项设置本身，不要求任何事：状态块总是被读成情况而不是指令，它指明的是模型对操作者书写所用的语言（[面向模型的提示词 §7](../model-prompts.md#7-语言)）。语言名就是操作者所选的那些——English、简体中文、繁體中文、日本語、한국어、Bahasa Indonesia、Deutsch、Français、Español、Português (Brasil)、Português (Portugal)。这句话的措辞是策略：在来源被构建时按当前文字判定（[面向模型的提示词 §8](../model-prompts.md#8-一次改动怎样判定)），本文不构建它。

**没有选择就没有块。** 操作者没有选过语言时——跟随系统默认——来源不产生条目，base 那句话的规则成立。

**载体。** App Server 用自己的 `reply-language` 设置来源（`reply-language.json`，用户作用域）保存这项选择：`{"language": 代码}`，代码取界面语言之一（`en`、`zh-CN`、`ja`、`ko`、`zh-Hant`、`id`、`de`、`fr`、`es`、`pt-BR`、`pt-PT`），没有或为 `null` 表示没选。网页工作区的 Agent 默认设置写它；CLI 的 `/language` 仍只把界面语言存进客户端自己的文件。App Server 的 `ReplyLanguage` Session 部分（[reply_language.rs](../../../../crates/lacus-app-server/src/reply_language.rs)）向 PromptRegistry 注册 `lacus/language`，每次加载时读这个来源。成员的 Session 没有这个来源：成员写给派它的 agent，而不是操作者。它不在 PromptSourcesBranch 核对的来源里，所以 Prompt 在分支打开时采纳这个条目，改动作用于之后开始的 Session。

### 3.1 回复风格来源

操作者可以选模型在工作时怎样对自己书写，和 Claude Code 的 output styles 一样：**默认**，即 base 提示词的语气；**讲解**，额外写出关于当前代码的模式与取舍的简短讲解，放在 `> [!TIP]` 提示框里；**学习**，同样写讲解，并把值得动手的小段代码留给操作者写、标成 `TODO(human)`，等操作者写完再继续；或者**操作者自己的风格**，和 Claude Code 的自定义 output styles 一样：一个名称、一句说明，以及用操作者自己的话写的指令。

**块。** 来源 `lacus/output-style`，投递 System，顺序 20，排在它所调整语气的 base 提示词之后。正文是所选风格的指引，以 `# Output style: …` 开头；默认风格不产生条目。这段指引和 base 提示词的语气一样是策略（[面向模型的提示词 §8](../model-prompts.md#8-一次改动怎样判定)）。

**操作者自己的风格。** 来源 `lacus/output-style/custom`，投递 Context，顺序 120，排在用户的 `~/AGENTS.md` 之后。它的文字是操作者的，所以是用户作用域的规则，不进 System（[面向模型的提示词 §5](../model-prompts.md#5-作用域)，第 3 条）：正文先是标明风格名称的标题，再是一句话说明这是操作者自己写并选中的、用于模型怎样对他书写的风格，并且取代指令里其他任何回复风格，然后是指令本身；名称和指令都按上下文块的转义规则转义。一个已经采纳了内置风格系统条目的 Session 之后加载到操作者自己的风格时，会读到这句话，于是较新的选择生效。只有选择指向一个存在的操作者风格时才产生条目。它是规则，所以改动会在进行中 Session 的分支打开或恢复时到达，和 `AGENTS.md` 的改动一样，不会让缓存前缀分叉。

**载体。** App Server 的 `output-style` 设置来源（`output-style.json`，用户作用域）：`{"style": "explanatory" | "learning" | "custom:<名称>"}`，没有或为 `null` 表示默认。操作者自己的风格是第二个来源 `output-styles`（`output-styles.json`，用户作用域）：`{"styles": {"<名称>": {"description"?, "instructions"}}}`，最多 32 个，名称最多 40 个字符且首尾不能是空白，说明最多 300 个字符、只在选风格时显示，指令最多 32,000 个字符。网页工作区的 Agent 默认设置写选择；它的“回复风格”页两个都写。App Server 的 `OutputStyle` Session 部分（[output_style.rs](../../../../crates/lacus-app-server/src/output_style.rs)）向 PromptRegistry 注册这个来源，每次加载时读设置，旁边再注册操作者自己风格的来源；成员的 Session 和回复语言一样两个都没有。它是系统条目，在分支打开时被采纳：改动作用于之后开始的 Session，不会让进行中 Session 的缓存前缀分叉。

## 4. 依赖

| 服务 | 用途 |
| --- | --- |
| `S:PromptRegistry` | 按名字登记每个来源，直到本部件卸载 |
| `P:HostPlatform` | home、环境与操作者的 shell |
| `S:SessionConfig` | 工作目录与宿主的 system prompt |

## 5. 跨模块需求

1. **这个 Session 的操作者语言**（§3）：由 App Server 的 `reply-language` 设置来源和它的 `ReplyLanguage` 部分满足，由后者填充这个块。
2. **插件桥接**（[Prompt §6.1](Prompt.md#61-插件桥接)）：没有再向 PromptSources 提出的需求；它的来源投递的标记是 Prompt 的，由 Prompt 的页面提出它们所需的东西。

## 6. 规则检查

| 规则 | 本文如何满足 |
| --- | --- |
| §1 插件与能力有界 | 来源、它们的分类与文字是 PromptSources 的；指南的框架与它写出的那些标记的条目是 Prompt 的 |
| §3 正交 | 来源走既有的提示词来源契约；本文不新增自己的路由 |
| §4 规则 1 `apply` 取得资源、清理释放 | 来源在 `apply` 里登记，随该部件的那一代结束 |
| §4 规则 6 上下文来自被消费的事件 | 来源仍经采用与 Append 输入到达模型；本文不增加路径 |
| §4 规则 7 公开事件与服务 | 没有新服务：语言来源是既有集合里多加一个名字，操作者自己的风格也是 |
| §4 规则 8 基础设施不变 | 没有改变。语言这个事实是 App Server 的一个设置来源，经现有的设置与提示词来源机制读取 |
| ADR 002 D1 作用域 | 来源活在 Session，也就是它们状态所在之处 |
| D4 配置 | PromptSources 不加配置文件；策略成员是插件的出厂配置，正如摘要策略的 system prompt 那样。回复语言是 App Server 的 `reply-language` 设置来源，回复风格是它的 `output-style` 与 `output-styles` 设置来源 |
| 面向模型的提示词 §5 第 3 条 System 只放静态文字 | 内置风格的指引是产品的固定文字，由设置选取。操作者自己的风格是他的话，所以作为用户作用域的规则到达，和 `~/AGENTS.md` 一样 |
| D5 语言中立的契约 | 语言来源是既有通道上的数据块 |
| ADR 008 D2 不写交付状态 | 本文只陈述设计 |
| ADR 008 D3 只管自己的范围 | 指南的路由与框架留在 [Prompt](Prompt.md) 的页面上 |

## 7. 绑定附录

```rust
/// 出厂配置里来源的策略文字。产品一个都不设置，因此生效的是内建文字。
#[derive(Clone, Default)]
pub struct PromptSourcesConfig {
    /// 取代内建身份与规则的 `lacus/base`。
    pub base: Option<Arc<str>>,
    /// 环境来源携带的 shell 指引，按版本。
    pub shell_guidance: Option<Arc<dyn Fn(ShellEdition) -> String + Send + Sync>>,
    /// 环境来源携带的文件编码指引。
    pub file_encoding_guidance: Option<Arc<str>>,
}

impl PromptSourcesPlugin {
    /// 内建策略文字生效的插件。
    pub fn new(names: &Names<'_>, today: Today) -> rutis::Result<Self>;
    /// 出厂配置里换成候选文字的插件。
    pub fn with_config(
        names: &Names<'_>,
        today: Today,
        config: PromptSourcesConfig,
    ) -> rutis::Result<Self>;
}
```

语言来源在本插件之外绑定，由 App Server 的 `ReplyLanguage` 部分完成：名字 `lacus/language`、投递 `State`、顺序 220，选了语言时正文来自 `reply-language` 设置，没选时不产生条目。

回复风格来源以同样方式绑定，由 App Server 的 `OutputStyle` 部分完成：名字 `lacus/output-style`、投递 `System`、顺序 20，正文是 `output-style` 设置所指内置风格的指引，默认风格或操作者自己的风格不产生条目。同一部分绑定操作者自己的风格：名字 `lacus/output-style/custom`、投递 `Context`、顺序 120，正文是设置以 `custom:<名称>` 指向、取自 `output-styles` 设置的那个风格，其他情况不产生条目。
