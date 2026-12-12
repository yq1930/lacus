# Notifications

状态：已作为 `lacus-app-server` 的内置 Rust 插件实现。语言：Rust。作用域：[ADR 002](../../adr/002-plugin-scope.md)（进程与 Session）。

Notifications 把简短的文本消息推送到用户在设置里配好的群机器人：企业微信群机器人、飞书自定义机器人和钉钉自定义机器人。交互式 leader Session 的任务完成或失败、该 Session 等待审批、回答或计划确认，无人值守的 leader Session（定时运行、工作流步骤）等待审批，以及定时任务运行结束时推送。发送在 App Server 进程里进行，不需要开着窗口。Notifications 不写任何 Timeline 事件，也不给模型提供工具。

本设计取代早先的通用渠道设计：没有 `notify` 工具，没有渠道插件接口，也没有 Session 级方法。机器人是用户配置，平台就是上面三个。

## 1. 结构

| 部件 | 作用域 | 依赖 | 提供 |
| --- | --- | --- | --- |
| `notifications` | 进程 | `settings`、`managementMethods`、`partRegistry`、`sessions` 宿主分发 | `notifications` Settings 来源；方法 `notifications.test`；整个进程的投递；监听 Scheduler 的 `schedule/run-ended`；注册 Session 部件 `Notifications` |
| `Notifications` | Session | `sessionIdentity`、`sessionConfig`、`sessionLifecycle`、`sessionStore` | 观察所在 Session 的广播，把通知交给进程投递 |

App Server 在有存储（`database_path`）时加入这一行。Session 部件在每个 Session 都挂载，但只观察协作角色为 leader 的 Session。非交互的 Session（定时运行、工作流步骤）只报告一直没人处理的审批；Session 没有标题时用运行的任务名作标题：这类运行的结束由 Scheduler 自己通知，它也不会提问。Collaboration 成员和辅助请求自己不会触发通知。运行结束事件按名字监听，不是依赖（[ADR 002 D2](../../adr/002-plugin-scope.md#d2-no-wiring-modules)）：没有 Scheduler 时，定时结果只是不会到来。

## 2. 数据与状态

`notifications` Settings 来源只有用户文件 `notifications.json`，所有成员都是 user-only：只有客户端写入能改。

| 成员 | 含义 |
| --- | --- |
| `channels.wecom`、`channels.feishu`、`channels.dingtalk` | `{enabled, webhook?, secret?}`。`enabled` 默认 `false`。`webhook` 是机器人的 http(s) 地址；`secret` 是飞书的签名校验密钥或钉钉的加签密钥（企业微信没有）。两者都是 write-only：读取只告诉是否已设置，编辑时省略会保留，只有明确清除才删除 |
| `events` | `turnCompleted`、`turnFailed`、`approvalPending`、`questionPending`（也包括计划确认）、`scheduleEnded`，默认都是 `true` |
| `language` | `en`（默认）或 `zh`，消息的语言。Web 设置页每次保存时写入页面当前语言 |

内存状态，都不从 Timeline 重建：

- 进程保存最近一次读到的设置（来源每次变更后重读）、最近处理过的 1024 条通知的键，以及每个渠道最近一分钟的发送时间。重启后清空；事件不重放，所以重启不会重复发送。
- Session 部件为 `main` 保存每个进行中 turn 的开始时间和最新回复、最新的 `turn/start`，以及仍未处理的审批和提问。只有已保存的设置会发送的通知（事件开着且有机器人开着）才启动延迟检查；等待期间它持有 Session（[生命周期](../../../architecture/rust-agent/lifecycle.md)），空闲卸载不会把它丢掉。没有机器人开着时，不检查也不持有。

## 3. 流程

### 3.1 任务结束

`main` 收到 `completed` 或 `failed` 的 `turn/end` 后，部件等 3 秒。期间 `main` 上没有更新的 `turn/start`（排队消息没有开始下一个 turn）时，发出通知：Session 标题、从 `turn/start` 算起的用时，以及该 turn 的最后回复，失败时为错误。`cancelled` 的 turn 不发：是用户自己停的。

### 3.2 等待用户

任一分支的 `approval/request`，或 `ask_user`、`exit_plan_mode` 的 `step/tool-call`，开始 10 秒等待。审批仍未处理、调用仍无结果时，发出“等待审批”（附工具和它的命令或理由）、“等待回答”（附问题）或“计划待确认”（附计划）。10 秒内处理掉就不发。

### 3.3 定时任务结束

Scheduler 对每个结束的运行发出一次 `schedule/run-ended`（[Scheduler A.6](Scheduler.md#a6-运行结果投递)）。`completed`、`failed`、`timed_out`、`lost`、`cancelled` 时，进程行在有运行 Session 时经 `session.history` 读取它的最后回复，发出通知：任务名（任务已删除时为 id）、状态和用时。`skipped`、`missed` 不发。

### 3.4 投递

每条通知有一个键：所属 Session 与对应的 turn、审批或调用，或者运行。处理过的键直接丢弃。文本第一行是标题行：标题（最多 80 个字符）、用时，审批时附工具；然后空一行写详情，截到 300 个字符。标题和详情里的密钥按[密钥打码规则](../../../design/plugins/Memory.md#6-secret-masking)遮盖（`secret_mask::hide_secrets`）：每个密钥整段换成 `******`，赋值只要 4 个字符以上就算。

每个已启用且有 webhook 的机器人并发收到文本。每个渠道每分钟最多 20 条，这是机器人自己的限制；超出的通知丢弃并记日志。网络错误、HTTP 429 或 5xx、平台限流码（企业微信 45009、钉钉 130101、飞书 9499 和 11232）在 1 秒和 4 秒后重试，最多三次；其他失败直接结束。失败日志只有渠道和原因，原因里不含 webhook、密钥或文本。发送从不阻塞 Session。

| 平台 | 请求体 | 有密钥时 |
| --- | --- | --- |
| 企业微信 | `{"msgtype": "text", "text": {"content": …}}`，内容截到 2000 字节 | — |
| 飞书 | `{"msg_type": "text", "content": {"text": …}}` | 请求体带 `timestamp`（秒）和 `sign`：以 `timestamp + "\n" + secret` 为密钥对空消息做 HmacSHA256，再 Base64 |
| 钉钉 | `{"msgtype": "text", "text": {"content": …}}` | 查询串带 `timestamp`（毫秒）和 `sign`：以密钥对 `timestamp + "\n" + secret` 做 HmacSHA256，Base64 后 URL 编码 |

回复里的 `errcode`、`code` 或 `StatusCode` 为 0，或者没有这些字段，即视为成功。

### 3.5 测试消息

`notifications.test {channel}` 向该渠道已保存的机器人发一次固定的测试文本，不重试、不计入限流窗口、不去重，平台接受后回复 `{delivered: true}`。Web 页面为每个已保存的机器人提供这个按钮。

## 4. 接口

| 接口 | 类型 | 用途 |
| --- | --- | --- |
| `notifications` | Settings 来源，用户文件 `notifications.json` | §2 |
| `notifications.test` | 管理方法，写：`{channel: "wecom" \| "feishu" \| "dingtalk"}` → `{delivered: true}` | §3.5。错误：`settings_unavailable`、`not_configured`（未保存 webhook）、`delivery_failed`（平台或网络给出的原因） |
| `schedule/run-ended` | Scheduler 的进程事件，监听 | §3.3 |

## 5. 安全

- 用户打开机器人之前不发送。成员都是 user-only，只有用户在设置里的编辑能启用机器人或改变消息去向。
- webhook 本身就是凭据：拿到它的人都能往群里发消息。webhook 和密钥只保存在用户的设置文件里，从不返回给客户端，也不进日志和错误；投递错误不带地址。
- 消息会离开本机发到平台。内容只有遮盖后的标题、用时和遮盖、截断后的详情；不想让回复内容外发的用户可以关掉对应事件。
- 只使用 http(s) webhook。Notifications 只读取所在 Session 的事件和运行 Session 的历史，不写也不执行任何东西。

## 6. 规则检查

没有部件是 Capability：都不注入 `dispatcher` 或 `timeline`（[插件契约 §6](../plugin-contract.md#6-capability)）。

| 规则 | 本文如何遵守 |
| --- | --- |
| 原则 §4 规则 1（改他人状态用命令） | Notifications 不改其他模块的状态。它读取 Session 广播、Session 元数据和 `session.history`；客户端经 Settings 写它的来源。 |
| 原则 §4 规则 2（移交） | 不适用：Notifications 不接管任何对象。 |
| 原则 §4 规则 3（只在 before 回调干预） | 没有 before 回调。监听器启动自己的任务后返回；等待和网络调用在部件的任务跟踪器里运行。 |
| 原则 §4 规则 4（核心不带业务含义） | 不改核心；使用 Session 广播、声明式 Settings 来源、管理方法、部件注册表和按名字的进程事件。 |
| 原则 §4 规则 5（批次） | 不适用：通知按事件、延迟后单独判定。 |
| 原则 §4 规则 6（上下文来自移交的事件） | 没有内容进入模型。 |
| 原则 §4 规则 7（只用公开事件和服务） | `SessionBroadcast`、`sessionLifecycle`、`sessionStore` 元数据、`sessionConfig`、`sessionIdentity`、`settings`、`managementMethods`、`partRegistry`、`sessions` 宿主分发和 `schedule/run-ended`。 |
| 原则 §4 规则 8（向机制所有者提需求） | 一项，提给 Scheduler（§7）。 |
| 原则 §4 规则 9（只写后续决策要用的事实） | Notifications 不写事件。内存只是投递记录，重启丢失最多漏发一条，不会重复。 |
| 原则 §1（Capability 与 App Server 边界） | 不是 Capability。与 Computer 一样，是带 Session 部件的内置 App Server 行，不新增宿主端口。 |
| ADR 002 D1（作用域跟随状态） | 机器人、去重和限流窗口属于进程，因为用户的机器人服务所有 Session；turn 跟踪属于 Session。 |
| ADR 002 D2（不设接线模块） | 没有接线模块。定时结果以按名字监听的事件到达，不是依赖。 |
| ADR 002 D3（依赖跟随作用域） | Settings、管理方法、部件注册表和宿主分发是进程服务；Session 服务属于 Session。 |
| ADR 002 D4（结构配置与业务配置分离） | PluginManager 管这一行的开关；`notifications.json` 是业务配置，每次发送时读取。 |
| ADR 002 D5（语言中立契约） | 来源、方法、事件和消息格式都是中立的；Rust 形式是实现。 |

## 7. 向机制所有者提出的需求

Scheduler：每个运行结束时，在终态存储之后，于进程总线上发出一次 `schedule/run-ended {runId, jobId, jobName?, sessionId?, state, durationMs?}`，不保证送达。已在 [Scheduler A.6](Scheduler.md#a6-运行结果投递) 接受。
