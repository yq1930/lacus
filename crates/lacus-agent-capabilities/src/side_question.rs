//! SideQuestion, see `docs/design/plugins/SideQuestion.md`.
//!
//! `/btw`: the user asks a question beside the work. The main line's newest
//! model request is cloned with the question appended, so the provider reads
//! the conversation's cached prefix. The answer goes back to the caller only;
//! nothing enters the Timeline and the running turn is not touched.
use crate::auxiliary_model::cap_side_max_tokens;
use crate::context_preparation::ContextPreparation;
use crate::host::{
    HostError, HostErrorKind, ModelChunk, ModelFailureFacts, ModelFailureOrigin, ModelHost,
    ModelStream, ProviderConnectionResolver,
};
use crate::methods::{Interruption, MethodDecl, RpcError, SessionMethods, params};
use crate::model_provider::{RetryScope, invoke_with_recovery, session_request};
use crate::timeline_tree::TreeCommands;
use futures_util::StreamExt;
use lacus_agent_runtime::{AgentBuilder, Feature, Names, SessionIdentity};
use lacus_agent_types::{Message, MessagePart, ModelRequest, Role};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// The Session method namespace.
pub const NAMESPACE: &str = "session.btw";
const DEADLINE: Duration = Duration::from_secs(120);
const QUESTION_CHARS: usize = 4000;
const REQUEST_ID: &str = "requestId";

/// Installs SideQuestion in every Session, resolving each request's
/// connection through the process [`ProviderConnectionResolver`].
pub fn install(builder: &mut AgentBuilder) {
    builder.require_feature(
        Feature::new("SideQuestion").session("SideQuestion", |names| {
            Ok(Box::new(SideQuestionPlugin::new(names)?))
        }),
    );
}

/// The user message that carries the question.
pub fn instruction(question: &str) -> String {
    format!(
        "The user asks a side question while the work above goes on:\n\n{question}\n\nAnswer it briefly from what this conversation already shows, in the user's language. Do not call tools and do not continue the task: the question and your answer stay out of the conversation."
    )
}

/// The side request: `request` with the text its reply has so far, as one
/// assistant message, and the question as one user message. Tool calls and
/// thinking are left out, so the request never holds a call without its
/// result. Everything else is the line's own, so the cached prefix is read.
pub fn side_request(
    request: &ModelRequest,
    content: &[MessagePart],
    question: &str,
) -> Arc<ModelRequest> {
    let mut request = request.clone();
    cap_side_max_tokens(&mut request.config, 4096.0);
    let prefix_len = request.messages.len();
    let said = content
        .iter()
        .filter_map(|part| match part {
            MessagePart::Text { text, .. } if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    if !said.is_empty() {
        request
            .messages
            .push(Arc::new(Message::text(Role::Assistant, said)));
    }
    request
        .messages
        .push(Arc::new(Message::text(Role::User, instruction(question))));
    let mut metadata = request.metadata.clone().unwrap_or_default();
    metadata.turn_id = metadata.turn_id.map(|turn| format!("{turn}/btw"));
    metadata.extensions.insert(
        "cachePrefixMessages".into(),
        serde_json::Value::from(prefix_len as u64),
    );
    metadata.extensions.insert(
        REQUEST_ID.into(),
        format!("btw-{}", uuid::Uuid::new_v4()).into(),
    );
    request.metadata = Some(metadata);
    Arc::new(request)
}

struct SideQuestionPlugin {
    methods: Key<SessionMethods>,
    tree: Key<TreeCommands>,
    model: Key<ModelHost>,
    resolver: Key<ProviderConnectionResolver>,
    identity: Key<SessionIdentity>,
}

impl SideQuestionPlugin {
    fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            methods: names.key()?,
            tree: names.key()?,
            model: names.key()?,
            resolver: names.key()?,
            identity: names.key()?,
        })
    }
}

impl DynPlugin for SideQuestionPlugin {
    fn name(&self) -> &str {
        "SideQuestion"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.methods.erase(),
            self.tree.erase(),
            self.model.erase(),
            self.resolver.erase(),
            self.identity.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let methods = ctx.require_at(&self.methods)?;
            let part = Arc::new(Part {
                session_id: ctx.require_at(&self.identity)?.session_id.clone(),
                tree: ctx.require_at(&self.tree)?,
                model: ctx.require_at(&self.model)?,
                resolver: ctx.require_at(&self.resolver)?,
            });
            methods.register(
                ctx,
                NAMESPACE,
                vec![MethodDecl::new(
                    "session.btw.ask",
                    false,
                    Interruption::Report,
                )],
                Arc::new(move |_, value, cancel, _| {
                    let part = part.clone();
                    Box::pin(async move { part.ask(value, cancel).await })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

struct Part {
    session_id: String,
    tree: Arc<TreeCommands>,
    model: Arc<ModelHost>,
    resolver: Arc<ProviderConnectionResolver>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AskParams {
    #[serde(rename = "sessionId")]
    _session_id: String,
    text: String,
    #[serde(default)]
    branch_id: Option<String>,
}

impl Part {
    async fn ask(&self, value: Value, cancel: CancellationToken) -> Result<Value, RpcError> {
        let params: AskParams = params(value)?;
        let question = params.text.trim();
        if question.is_empty() || question.chars().count() > QUESTION_CHARS {
            return Err(RpcError::invalid(format!(
                "text must hold 1 to {QUESTION_CHARS} characters"
            )));
        }
        let branch_id = params
            .branch_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .unwrap_or("main");
        let preparation = self
            .tree
            .get(branch_id)
            .and_then(|branch| branch.service::<ContextPreparation>())
            .map_err(|error| RpcError::service("unavailable", error.to_string()))?;
        let Some((request, content)) = preparation
            .latest_exchange()
            .await
            .map_err(|error| RpcError::service("failed", error.to_string()))?
        else {
            return Err(RpcError::service(
                "no_conversation",
                "There is no conversation to ask about yet.",
            ));
        };
        // The line's request as its own call sent it, so the prefix it cached is read.
        let request = side_request(
            &session_request(&request, &self.session_id),
            &content,
            question,
        );
        match tokio::time::timeout(DEADLINE, self.answer(request, &cancel)).await {
            Ok(answer) => answer.map(|text| json!({"text": text})),
            Err(_) => Err(RpcError::service(
                "timeout",
                "The side question took too long to answer.",
            )),
        }
    }

    async fn answer(
        &self,
        request: Arc<ModelRequest>,
        cancel: &CancellationToken,
    ) -> Result<String, RpcError> {
        let failed = |error: crate::host::HostError| RpcError::service("failed", error.to_string());
        let resolved = self
            .resolver
            .0
            .resolve(request.clone(), cancel.clone())
            .await
            .map_err(failed)?;
        let text = invoke_with_recovery(
            &self.model,
            &request,
            resolved,
            cancel,
            &mut (),
            |stream, _, cancel, _| Box::pin(read_answer(stream, cancel)),
            RetryScope::Side,
        )
        .await
        .map_err(|error| match error {
            HostError::Cancelled(message) => RpcError::service("cancelled", message),
            error => RpcError::service("failed", error.to_string()),
        })?;
        let text = text.trim();
        if text.is_empty() {
            return Err(RpcError::service(
                "no_answer",
                "The model did not answer the side question.",
            ));
        }
        Ok(text.to_owned())
    }
}

/// The reply's text. A tool call ends the reading: the question asks for none,
/// and what was said before it is the answer.
async fn read_answer(
    mut stream: ModelStream,
    cancel: CancellationToken,
) -> Result<String, HostError> {
    let mut text = String::new();
    let mut saw_stop = false;
    loop {
        let chunk = tokio::select! {
            chunk = stream.next() => chunk,
            _ = cancel.cancelled() => {
                return Err(HostError::Cancelled(
                    "The side question was cancelled.".into(),
                ));
            }
        };
        match chunk {
            None => {
                if !saw_stop {
                    return Err(HostError::Failed {
                        message: "Model stream ended without a stop".into(),
                        budget: None,
                        kind: HostErrorKind::Other,
                        model: Some(Box::new(ModelFailureFacts {
                            origin: ModelFailureOrigin::StreamEvent,
                            error_type: Some(ModelFailureFacts::TRUNCATED.to_owned()),
                            message: None,
                            request_id: None,
                            transient: true,
                            retry_after: None,
                        })),
                        presentation: None,
                    });
                }
                break;
            }
            Some(Ok(ModelChunk::MessageStop { .. })) => {
                saw_stop = true;
            }
            Some(Ok(ModelChunk::Text(delta))) => text.push_str(&delta),
            Some(Ok(ModelChunk::ToolStart { .. } | ModelChunk::ToolUse(_))) => {
                saw_stop = true;
            }
            Some(Ok(_)) => {}
            Some(Err(error)) => return Err(error),
        }
        if saw_stop {
            break;
        }
    }
    Ok(text)
}
