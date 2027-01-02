//! Attachments ([design](../../../docs/design/plugins/Attachments.md)): the
//! Session method `attachment.put`, which stores a large paste, a PDF or a
//! Word, Excel or PowerPoint file as a Session file through SessionStore's
//! `sessionFiles` and returns its path. The model reads the file with `read`
//! like any file; images need no plugin.
use base64::{Engine, engine::general_purpose::STANDARD};
use lacus_agent_capabilities::{
    host::{SessionFileError, SessionFileErrorCode, SessionFilesHost},
    methods::{self, Interruption, MethodDecl, RpcError, SessionMethods},
    workspace_tools::files::office_extension,
};
use lacus_agent_runtime::{AgentBuilder, Names, SessionIdentity};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use std::{path::PathBuf, sync::Arc};

/// The `sessionMethods` namespace Attachments provides.
const NAMESPACE: &str = "attachment";
/// The content limit of one put (A2); SessionStore's own cap is 16 MiB.
const MAX_BYTES: usize = 10 * 1024 * 1024;

/// Installs Attachments in the profile. A host calls this only where
/// SessionStore provides `sessionFiles` and the model has `read`.
pub fn install(builder: &mut AgentBuilder) {
    builder.require_feature(
        lacus_agent_runtime::Feature::new("Attachments").session("Attachments", |names| {
            Ok(Box::new(AttachmentsPlugin::new(names)?))
        }),
    );
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PutParams {
    /// Read by Rpc to route the call; the provider stores for its own Session.
    #[serde(rename = "sessionId")]
    _session_id: String,
    name: Option<String>,
    text: Option<String>,
    /// A PDF's bytes, in place of `text`.
    pdf_base64: Option<String>,
    /// A Word, Excel or PowerPoint file's bytes, in place of `text`; the file
    /// is named for its kind unless `name` is given.
    office_base64: Option<String>,
}

/// SessionStore's reply passed through, with `attachmentId = fileId`.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct PutReply {
    attachment_id: String,
    path: PathBuf,
    bytes: u64,
}

/// `attachment.put` errors for SessionStore's codes (design A.2).
fn put_error(error: SessionFileError) -> RpcError {
    let code = match error.code {
        SessionFileErrorCode::NotFound => return RpcError::closed(),
        SessionFileErrorCode::Cancelled => return RpcError::reloading(),
        SessionFileErrorCode::Invalid => "attachment_invalid",
        SessionFileErrorCode::TooLarge => "attachment_too_large",
        SessionFileErrorCode::NodeUnavailable => "node_unavailable",
        SessionFileErrorCode::Storage => "storage_failed",
    };
    RpcError::app(-32000, code, error.message)
}

fn too_large() -> RpcError {
    RpcError::app(-32000, "attachment_too_large", "Attachment exceeds 10 MiB")
}

/// Maximum filename byte length accepted by SessionStore.
const MAX_NAME_BYTES: usize = 64;

fn validate_attachment_name(name: &str) -> Result<(), RpcError> {
    if name.is_empty()
        || name.len() > MAX_NAME_BYTES
        || name.starts_with('.')
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        || name.contains("..")
        || name.eq_ignore_ascii_case("auth.json")
        || name.eq_ignore_ascii_case("auth.json.lock")
    {
        return Err(invalid("Attachment name is invalid"));
    }
    Ok(())
}

fn with_bounded_extension(given: String, extension: &str) -> String {
    let has_ext = std::path::Path::new(&given)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension));
    if has_ext {
        return given;
    }
    let suffix = format!(".{extension}");
    let max_stem = MAX_NAME_BYTES.saturating_sub(suffix.len());
    let mut end = given.len().min(max_stem);
    while end > 0 && !given.is_char_boundary(end) {
        end -= 1;
    }
    let stem = given[..end].trim_end_matches('.');
    if stem.is_empty() {
        format!("attachment{suffix}")
    } else {
        format!("{stem}{suffix}")
    }
}

fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::app(-32000, "attachment_invalid", message)
}

pub struct AttachmentsPlugin {
    identity: Key<SessionIdentity>,
    files: Key<SessionFilesHost>,
    methods: Key<SessionMethods>,
}
impl AttachmentsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            identity: names.key()?,
            files: names.key()?,
            methods: names.key()?,
        })
    }
}
impl DynPlugin for AttachmentsPlugin {
    fn name(&self) -> &str {
        "Attachments"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.identity.erase(),
            self.files.erase(),
            self.methods.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let identity = ctx.require_at(&self.identity)?;
            let files = ctx.require_at(&self.files)?;
            let methods = ctx.require_at(&self.methods)?;
            let session_id = identity.session_id.clone();
            methods.register(
                ctx,
                NAMESPACE,
                vec![MethodDecl::new("attachment.put", true, Interruption::Drain)],
                Arc::new(move |_, value, cancel, _| {
                    let (files, session_id) = (files.clone(), session_id.clone());
                    Box::pin(async move {
                        let PutParams {
                            mut name,
                            text,
                            pdf_base64,
                            office_base64,
                            ..
                        } = methods::params(value)?;
                        if let Some(given) = name.as_deref() {
                            validate_attachment_name(given)?;
                        }
                        let (default_name, bytes) = match (text, pdf_base64, office_base64) {
                            (Some(text), None, None) if text.is_empty() => {
                                return Err(invalid("Attachment text is empty"));
                            }
                            (Some(text), None, None) => ("paste.txt".to_owned(), text.into_bytes()),
                            (None, Some(encoded), None) => {
                                if encoded.len() > MAX_BYTES.div_ceil(3) * 4 {
                                    return Err(too_large());
                                }
                                if cancel.is_cancelled() {
                                    return Err(RpcError::app(
                                        -32000,
                                        "service_reloading",
                                        "Attachment request cancelled",
                                    ));
                                }
                                let bytes =
                                    lacus_agent_runtime::spawn_blocking(move || {
                                        STANDARD.decode(encoded)
                                    })
                                    .await
                                    .map_err(|error| {
                                        if cancel.is_cancelled() {
                                            RpcError::app(
                                                -32000,
                                                "service_reloading",
                                                "Attachment request cancelled",
                                            )
                                        } else {
                                            RpcError::wire(-32603, error.to_string())
                                        }
                                    })?
                                    .map_err(|_| invalid("Attachment PDF is not valid base64"))?;
                                if !bytes.starts_with(b"%PDF-") {
                                    return Err(invalid("Attachment is not a PDF"));
                                }
                                let resolved_name = match name.take() {
                                    Some(given) => with_bounded_extension(given, "pdf"),
                                    None => "attachment.pdf".to_owned(),
                                };
                                (resolved_name, bytes)
                            }
                            (None, None, Some(encoded)) => {
                                if encoded.len() > MAX_BYTES.div_ceil(3) * 4 {
                                    return Err(too_large());
                                }
                                if cancel.is_cancelled() {
                                    return Err(RpcError::app(
                                        -32000,
                                        "service_reloading",
                                        "Attachment request cancelled",
                                    ));
                                }
                                let (bytes, extension) =
                                    lacus_agent_runtime::spawn_blocking(move || {
                                        let bytes = STANDARD.decode(encoded).map_err(|_| {
                                            "Attachment Office file is not valid base64"
                                        })?;
                                        let extension = office_extension(&bytes);
                                        Ok::<_, &'static str>((bytes, extension))
                                    })
                                    .await
                                    .map_err(|error| {
                                        if cancel.is_cancelled() {
                                            RpcError::app(
                                                -32000,
                                                "service_reloading",
                                                "Attachment request cancelled",
                                            )
                                        } else {
                                            RpcError::wire(-32603, error.to_string())
                                        }
                                    })?
                                    .map_err(invalid)?;
                                let Some(extension) = extension else {
                                    return Err(invalid(
                                        "Attachment is not a Word, Excel or PowerPoint file",
                                    ));
                                };
                                let resolved_name = match name.take() {
                                    Some(given) => with_bounded_extension(given, extension),
                                    None => format!("attachment.{extension}"),
                                };
                                (resolved_name, bytes)
                            }
                            _ => {
                                return Err(RpcError::invalid(
                                    "attachment.put takes exactly one of text, pdfBase64 and officeBase64",
                                ));
                            }
                        };
                        if bytes.len() > MAX_BYTES {
                            return Err(too_large());
                        }
                        let stored = files
                            .0
                            .put(
                                session_id,
                                name.unwrap_or(default_name),
                                bytes,
                                cancel,
                            )
                            .await
                            .map_err(put_error)?;
                        methods::reply(PutReply {
                            attachment_id: stored.file_id,
                            path: stored.path,
                            bytes: stored.bytes,
                        })
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
