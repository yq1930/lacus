# ModelProvider

Owner: [model_provider.rs](../../../../crates/lacus-agent-capabilities/src/model_provider.rs),
[output.rs](../../../../crates/lacus-agent-capabilities/src/output.rs) and
[recovery.rs](../../../../crates/lacus-agent-capabilities/src/model_provider/recovery.rs).
Runs prepared model calls, validates/commits streamed output and owns terminal
settlement and bounded retry/recovery.

## Image handling

Every image block in a request is handled when the request is built, from that
request's model (Attachments A.1; [images.rs](../../../../crates/lacus-agent-capabilities/src/model_provider/images.rs)).
The rule covers images in user content and images inside a tool result alike: a
model that does not accept image input gets the text placeholder in the block's
place, an image the request cannot carry gets the other placeholder, and every
other image is sent as is, except that a request carries at most eight
tool-result images plus any the model has not answered yet: when it carries a
ninth, the six oldest get a placeholder telling the model to run the tool
again. Images leave in such batches so the prefix a provider caches changes
once per batch, not with every new image. The decision changes the request
only; the adopted input, the Timeline and the stored tool result never change.

The same step stamps the request with its Session's id (`metadata.session_id`).
Every other call a Session makes goes through it too (`session_request`): a
prompt suggestion and a side question build on the line's request as its own
call sent it, so they read the prefix that call cached, and a compaction
summary, a title or a review carries the id a provider may require (OpenCode Go
refuses a request without one).

## Dependencies

| Service | Purpose |
| --- | --- |
| `B:ContextPreparation` | Validate budget and access prepared context. |
| `P:ModelHost` | The process model driver; scripted in this local graph. |
| `B:Dispatcher` | Replay unsettled calls, receive calls/steers/interrupts and report faults. |
| `B:Timeline` | Commit output. |
| `B:TimelineIdentity` | Session and branch ids of the `model.invoke` span. |

## Events and lifetime

Consumes `model/call`, `stop/interrupt`, `step/model-start`, `input/applied`,
`turn/start`, `turn/end`. Produces `step/text`, `step/thinking`,
`step/tool-use-start`, `step/tool-use`, `step/model-content`, `model/usage`
and `step/model-output-end`; see Output for block commit boundaries.
The first event of each text/thinking block is preassigned its block id as the
event `id`; later same-kind deltas are grouped by the open block until a
thinking/text/tool event starts the next one. Provider `TextEnd`/`ThinkingEnd`
are not durable boundaries. `ModelProgress` exposes the same ids as
`text_part_id` / `thinking_part_id` while the block is open.
Progress state is transient. Only one call runs at a time. Steer may replace a
request before irreversible output; stop cancels and drains native work.
Cleanup cancels, joins tasks and aggregates failures. Replay fails unended
historical calls without invoking the model again. Retry is bounded and cannot
repeat irreversible output. The bound is the provider's conversation budget
when its failure policy sets one (product connections: ten attempts, five
minutes of pauses that double from one second up to thirty, and no new attempt
fifteen minutes after the first began), otherwise three attempts within sixty
seconds of pauses. While a request pauses before another attempt,
`ModelProgress.retry` holds the next attempt, the end of the pause and the
failure's cause, HTTP status and message; it is cleared when the pause ends. The aimux bridge bounds each wait for the reply to
start or continue at five minutes; an expired wait fails as a transient
transport failure, so a silent connection is retried in place while nothing was
committed instead of holding the turn. A reply that finishes its turn with
neither non-whitespace text nor a tool call fails as `lacus_empty_reply`, so a
turn never ends in silence: a request that committed none of its output is
retried in place within the same bound, and otherwise the turn fails and its
Retry takes over. Only the conversation's own requests are held to this;
titles, suggestions, compaction and review read their replies elsewhere and
keep empty ones. The process-model constructor also
injects the process `ProviderConnectionResolver` to resolve each request's
connection; this profile does not.

A provider's `max_tokens` stop fails that turn with a `max_tokens` presentation,
the request's provider/model identity and an action to increase the output limit.
It is not a context-budget recovery signal and is never retried automatically.
The private daemon log records model request failures with their Session, turn and request
identities. The Session remains available for a later input or model configuration.
A presentation supplied by the model host takes precedence; ModelFailurePolicy
provides a presentation only when the host supplied none.

## Tests

[host_flows.rs](../../../../crates/lacus-agent-capabilities/tests/host_flows.rs):
`invalid_model_stream_is_cancelled_and_drained_before_settlement`,
`transient_retries_are_bounded_and_stop_after_irreversible_output`,
`stop_during_native_drain_keeps_an_already_completed_model_result`.

<!-- generated:plugin ModelProvider — 由 `cargo run -p xtask -- graph` 从真实装配生成，勿手改 -->
| 项 | 值 |
| --- | --- |
| 作用域 | 分支 |
| 注入 | `B:ContextPreparation`、`B:Dispatcher`、`B:Timeline`、`B:TimelineIdentity`、`P:ModelHost` |
| 提供 | `B:ModelProvider`、`B:StateCell<ModelProgress>` |
| 被注入于 | — |
<!-- /generated -->
