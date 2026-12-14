# 插件设计

[总体设计](../overview.md)中规划的新插件的设计文档。本地执行的插件及其 Capability 见 [architecture/rust-agent/plugins](../../../architecture/rust-agent/plugins/README.md)。规则：[设计规则](../../../architecture/rust-agent/principles.md) 第 1、4 节，[ADR 002](../../adr/002-plugin-scope.md)，[插件契约](../plugin-contract.md)（[ADR 006](../../adr/006-plugin-contract.md)）。共享合同：[session-access](../contracts/session-access.md)、[session-boundary](../contracts/session-boundary.md)。

插件按状态归属拆成部件，每个部件放在其所有者的作用域：进程、Session 或分支。哪些部件是 Capability（定义见[设计规则](../../../architecture/rust-agent/principles.md)第 1 节），写在设计文档的规则检查里。下表各列是作用域，不表示哪些部件是 Capability。各文档记录设计；交付状态看 issue。阶段 / issue 列是计划和跟踪 issue，不是交付记录。

## 索引

| 插件 | 进程部件 | Session 部件 | 分支部件 | 阶段 / issue |
| --- | --- | --- | --- | --- |
| [Provider 管理](../appserver/provider-management.md) | 现有 Provider：配置、目录、客户端偏好与管理方法 | — | — | #329 |
| [Questions](Questions.md) | — | `ask_user` 工具、`session.question.respond`、运行中 `ask_user` 调用的等待者；没有事件 | — | M2；#262 |
| [Planning](Planning.md) | — | `todo_write` 与 `exit_plan_mode` 工具、`session.plan.*`、`exit_plan_mode` 调用的等待；任务清单与计划模式以带 key 的 `todo:list`、`plan:mode` 块保存 | — | App Server 产品装配 |
| [ShellInput](ShellInput.md) | — | `shell.*` 方法、命令执行 | — | P1 |
| [Attachments](Attachments.md) | — | `attachment.put`、Session 文件 | — | P1 |
| [SessionTitle](SessionTitle.md) | — | 观察首条用户输入的采纳、`session.rename` | — | P1 |
| [PromptSuggestion](PromptSuggestion.md) | App Server 中的 `PromptSuggestionSettings`：`prompt-suggestion` Settings 来源 | 观察完成轮次的事件、`session.suggestion.request` 与 `session.suggestion.respond`、在途请求与正在显示的提示；没有事件 | — | P1；#943 |
| [Goal](Goal.md) | — | `goal_update` 工具、`session.goal.*` | 由 `goal:objective` 与 `goal:status` 块折叠出的目标状态、续跑 | P2 |
| [Pursuit](Pursuit.md)（Goal 的评审裁判模式） | — | `session.goal.set` 的 `judge` | 由评审分支决定的完成请求；结论输入与 Goal 的结局 | M2；#422 |
| [Repeat](../../../design/plugins/Repeat.md)（`/loop`） | 注册它的部件 | `schedule_wakeup` 工具、`session.repeat.set` 与 `session.repeat.clear`；成员没有 | 由 `<lacus-repeat>` 块（键 `repeat:loop`）折叠出的循环、到点且空闲时写入运行、循环的结束、循环期间保持 Session；`RepeatLoop` | — |
| [Web](Web.md) | — | `web_search`、`web_fetch` 工具 | — | P2；可选包 |
| [Memory](../../../design/plugins/Memory.md) | Settings 来源 `memory`、`memory.*` 方法、用户与项目记忆的存储；密钥打码规则 | `memory` 工具来源：开关打开时提供该工具；`lacus/memory/*` 提示词来源 | — | — |
| [Lsp](Lsp.md) | Settings 来源 `lsp`（App Server row） | `lsp` 工具、本 Session 的语言服务器进程 | — | — |
| [Terminals](../../../design/web-workspace.md#44-terminals) | `terminal.*` 方法、操作者的终端、`TerminalNames` | `terminal` 工具：模型读取本 Session 的终端 | — | — |
| [SessionHistory](../../../design/web-workspace.md#420-past-sessions) | — | `sessions` 工具：模型列出、搜索、读取操作者的其他 Session | — | — |
| [ShowPane](../../../design/web-workspace.md#421-showing-a-pane) | 注册它的部件 | `show_pane` 工具：模型在对话旁打开 Web 工作区的面板；成员没有 | — | — |
| [Widgets](../../../design/web-workspace.md#413-widgets) | 注册它的部件 | `lacus/widget`、`lacus/tasks`、`lacus/choices`、`lacus/images` 与 `lacus/findings` 提示来源：Web 工作区如何画出回复里的 `widget` 代码块，把 `task` 代码块画成开始建议任务的卡片（[§4.14](../../../design/web-workspace.md#414-suggested-tasks)），把 `choices` 代码块画成快捷回复按钮（[§4.16](../../../design/web-workspace.md#416-quick-replies)），把指向工作区文件的 Markdown 图片画成图片本身（[§4.18](../../../design/web-workspace.md#418-images)），把 `findings` 代码块画成可勾选修复的审查结果（[§4.19](../../../design/web-workspace.md#419-review-findings)），以及 `mark_chapter` 工具，Web 工作区把它的调用画成章节（[§4.17](../../../design/web-workspace.md#417-chapters)）；成员没有 | — | — |
| [ContextCompaction](ContextCompaction.md)（Loop 与 ContextPreparation 的补充） | — | `ContextModelHost`、摘要 `CompactionStrategyHost`、`session.context.*` | Loop 中的 `context/compact` 指令与压缩步骤；ContextPreparation 中的 K 轮切点与用量查询 | P2 |
| [Prompt](Prompt.md) | — | `guideEntries`：输入指南的框架、生效的条目及其组合 | `Prompt`：它发布的配置所采用的 System 携带按生效条目组合出的指南；宿主准备的请求承载同一份组合，由 Loop 放置 | #548 |
| [PromptSources](PromptSources.md) | — | 具名来源、它们在出厂配置里的策略文字，以及状态与规则两条条目 | — | #548 |
| [Recall](Recall.md) | — | `recall` 工具（把分支历史讲给模型：轮次、一轮、一件事的全文、检索） | — | M2；#129 |
| [Hooks](Hooks.md) | App Server 中的 `HooksSettings`：来源 `hooks`（用户）、`hooks-projects` 与 `hooks-plugins`，经 FileStorage 读取的项目文件 `.lacus/hooks.json`，`hooks.*` 方法与插件登记 | Hook 目录、执行器、向 `submitChecks` 登记供用户输入入口使用的提交检查（`UserPromptSubmit`） | 工具建议、权限请求、工具后（`PostToolUse`、`PostToolUseFailure`）、Stop 与 Session 启动 Hook | M1；#755、#756、#757、#758 |
| [Notifications](Notifications.md) | `notifications` Settings 来源、`notifications.test`、投递到企业微信/飞书/钉钉群机器人、定时运行结果 | 观察交互式 leader Session：任务结束，审批、提问或计划确认待处理 | — | 已实现 |
| [Scheduler](Scheduler.md) | 触发、运行历史（任务在 Settings 中） | `schedule` 工具 | — | P2 |
| [Workflow](Workflow.md) | 运行（定义在 Settings 或项目文件中） | `workflow` 工具 | — | P2 |
| [Collaboration](Collaboration.md) | 成员关系与临时 agent | `agent` 工具（含列出新成员可选模型的 `models` 动作）、报告与消息；两个标记的指南条目 | 委派的事实、唤醒输入与结算 | #551 |
| [ExternalAgent](ExternalAgent.md) | 外部会话、Collaboration 成员类型 `external-agent`；每节点一个桥接行 | —（委派与决定归 Collaboration） | — | P3 |
| [AcpGateway](AcpGateway.md) | 接入方宿主插件：ACP/RPC 连接、请求与清理；位于 daemon 外 | — | — | 支持子集已实现，未发布（#436，PR #441；[验收](../../../design/acp-gateway-acceptance.md)） |
| [TemporaryMcp](../../../design/plugins/TemporaryMcp.md) | 由既有 MCP 功能注册 | 临时绑定、MCP server 子插件和工具；不写持久配置 | — | 已实现；#436 的客户端 MCP 接入 |
| [RemoteGateway](RemoteGateway.md) | 远程入口、设备 | — | — | P3 |
| [Modality](Modality.md) | 任务、实时连接 | — | — | P3 |
| [Skills](../../../design/plugins/Skills.md)（安装） | 既有 SkillsCatalog：预览本地目录或 Git 来源、按选择安装到用户根、更新与确认后移除松散的技能 | —（发现、启用和 `skill` 工具已归 Skills 能力） | — | #740 |
| [PluginManager](PluginManager.md) | 插件配置（`plugins.json`）、安装、插件代码的 loader 行、内容登记 | `PluginTools`（`plugin` 工具） | — | M1 |
| [RuntimeManager](RuntimeManager.md) | 插件代码的 Node 与 Python 运行时：固定版本下载、校验、启动；`runtime.*` | — | — | M1（#476） |

## 按作用域

| 作用域 | 部分 |
| --- | --- |
| 进程部件 | daemon 内的 Provider（管理补充提案）、Scheduler、Workflow、ExternalAgent、Modality、PluginManager、PluginAgents（`agents-plugins` 来源与 `agents.plugins`、`agents.files` 方法）、RuntimeManager、RemoteGateway、Skills（安装）、PromptSuggestion（Settings 来源）、Lsp（Settings 来源）、Terminals（终端及其方法）、SessionHistory（注册它的部件）、ShowPane（注册它的部件）、Repeat（注册它的部件）、Widgets（注册它的部件）、Memory（Settings 来源与存储）、Notifications（Settings 来源与投递）；接入方宿主进程内的 AcpGateway |
| Session 部件 | Questions、Planning、ShellInput、Attachments、SessionTitle、PromptSuggestion、Goal、Repeat、Web、Memory、Notifications、Lsp、Terminal、SessionHistoryTool、ShowPaneTool、Widget、Recall、Hooks、Scheduler、Workflow、PromptSources、Prompt（条目表） |
| 分支部件 | Goal（含 Pursuit）、Repeat、Hooks、Prompt |
