//! The `auxiliary-model` Settings source: the model auxiliary tasks use
//! instead of the Session's model ([AuxiliaryModel](../../docs/design/appserver/auxiliary-model.md)).
//! The App Server owns the source; each consumer reads it when it runs.
use crate::settings::{SettingsScope, SettingsService, SourceDeclaration};
use lacus_agent_capabilities::host::{
    AuxiliaryModelResolverHost, HostFuture, ResolveAuxiliaryModel,
};
use lacus_agent_runtime::Names;
use lacus_agent_types::ModelId;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const SOURCE: &str = "auxiliary-model";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    model: Option<ModelId>,
}

/// The configured auxiliary model; `None` when the user follows the Session's
/// model or the source cannot be read.
pub async fn configured(settings: &SettingsService, cancel: &CancellationToken) -> Option<ModelId> {
    let snapshot = settings
        .read_declared(SOURCE, SettingsScope::User, cancel)
        .await
        .ok()?;
    serde_json::from_value::<Document>(snapshot.document)
        .ok()?
        .model
}

pub struct AuxiliaryModelSettingsPlugin {
    settings: Key<SettingsService>,
}

struct SettingsAuxiliaryModel {
    settings: Arc<SettingsService>,
}

impl ResolveAuxiliaryModel for SettingsAuxiliaryModel {
    fn configured(&self, cancel: CancellationToken) -> HostFuture<'_, Option<ModelId>> {
        Box::pin(async move { Ok(configured(&self.settings, &cancel).await) })
    }
}

impl AuxiliaryModelSettingsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
        })
    }
}

impl DynPlugin for AuxiliaryModelSettingsPlugin {
    fn name(&self) -> &str {
        "AuxiliaryModelSettings"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            settings.register_declared(
                ctx,
                SourceDeclaration {
                    source: SOURCE.into(),
                    user_file: "auxiliary-model.json".into(),
                    project_file: None,
                    schema: json!({
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "model": {"default": null, "anyOf": [{"type": "null"}, {
                                "type": "object",
                                "required": ["providerId", "modelId"],
                                "additionalProperties": false,
                                "properties": {
                                    "providerId": {"type": "string", "minLength": 1},
                                    "modelId": {"type": "string", "minLength": 1}
                                }
                            }]}
                        }
                    }),
                    user_only: Vec::new(),
                },
            )?;
            ctx.provide(AuxiliaryModelResolverHost(Arc::new(
                SettingsAuxiliaryModel { settings },
            )))?;
            Ok(Effect::Done)
        })
    }
}
