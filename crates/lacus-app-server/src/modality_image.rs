//! Built-in image modality adapter (`image.generate`, `image.edit`, `image.enhance`)
//! and Session tools (`image_generate`, `image_edit`, `image_enhance`, `image_understand`).
use crate::{
    modality::{
        AdapterOperation, BuiltinModalityAdapterService, ImageOperation, ModalityAdapter,
        ModalityRuntime,
    },
    provider::{ModalityModelDescriptor, ProviderService},
};
use base64::Engine as _;
use lacus_agent_aimux::image::{
    ImageConnection, ImageEnhanceMode, ImageExecutionOperation, ImageExecutionRequest,
    ImageExecutionResult, ImageInputFile, execute_image,
};
use lacus_agent_capabilities::{
    host::{AuxiliaryModelHost, AuxiliaryRequest, HostFuture, ToolExecutionContext},
    images::scale_image,
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry},
};
use lacus_agent_runtime::{Names, PartRegistry, PartScope, SessionConfig, SessionIdentity};
use lacus_agent_types::{
    ContentBlock, ImageSource, ImageSourceType, Message, MessageContent, MessagePart, ModelId,
    Role, ToolCall, ToolContent, ToolDefinition, ToolResult, ToolSource,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::Cursor,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

/// Maximum source image file size accepted for editing, enhancement, or understanding (25 MiB).
const MAX_INPUT_IMAGE_BYTES: u64 = 25 * 1024 * 1024;
/// Maximum number of images returned per generate/edit call.
const MAX_OUTPUT_IMAGES: u32 = 4;
/// Maximum number of images analyzed in a single `image_understand` call.
const MAX_UNDERSTAND_IMAGES: usize = 4;

const UNDERSTAND_SYSTEM_PROMPT: &str = "You are a precise visual analysis assistant. Inspect the supplied image(s) carefully and answer the user's question accurately and concisely. Transcribe visible text, labels, numbers, UI elements, code, and error messages verbatim when relevant. Never invent details that are not visible in the image.";

/// Built-in image modality adapter backed by `lacus_agent_aimux::image` and
/// `ProviderService::resolve_modality_connection`.
pub struct AimuxModalityAdapter {
    provider: Arc<ProviderService>,
}

impl AimuxModalityAdapter {
    pub fn new(provider: Arc<ProviderService>) -> Self {
        Self { provider }
    }
}

impl ModalityAdapter for AimuxModalityAdapter {
    fn available(&self) -> bool {
        true
    }

    fn operations(&self, model: &ModelId) -> Vec<AdapterOperation> {
        classify_image_operations(
            &model.provider_id,
            &model.model_id,
            "",
            None,
            &[],
            &[],
        )
    }

    fn operations_for_descriptor(&self, model: &ModalityModelDescriptor) -> Vec<AdapterOperation> {
        classify_image_operations(
            &model.target.provider_id,
            &model.target.model_id,
            &model.driver_kind,
            model.model_kind.as_deref(),
            &model.modality_capabilities,
            &model.output_modalities,
        )
    }

    fn execute_image<'a>(
        &'a self,
        model: &'a ModelId,
        request: ImageExecutionRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ImageExecutionResult, String>> {
        let provider = self.provider.clone();
        let target = model.clone();
        Box::pin(async move {
            let resolved = provider
                .resolve_modality_connection(&target, &cancel)
                .await
                .map_err(|error| error.to_string())?;
            let _lease = resolved._lease;
            let connection = ImageConnection {
                provider_id: resolved.provider_id,
                model_id: resolved.model_id,
                driver_kind: resolved.driver_kind,
                base_url: resolved.base_url,
                bearer: resolved.bearer,
                headers: resolved.headers,
                network: resolved.network,
                bedrock: resolved.bedrock,
            };
            execute_image(&connection, &request, cancel).await
        })
    }
}

/// Classifies which image operations (`generate`, `edit`, `enhance`) a model
/// serves based on catalog metadata, output modalities, provider kind, and
/// well-known image model families.
pub(crate) fn classify_image_operations(
    provider_id: &str,
    model_id: &str,
    driver_kind: &str,
    model_kind: Option<&str>,
    modality_capabilities: &[String],
    output_modalities: &[String],
) -> Vec<AdapterOperation> {
    let provider_lower = provider_id.to_ascii_lowercase();
    let driver_lower = driver_kind.to_ascii_lowercase();
    let base_id = model_id
        .rsplit('/')
        .next()
        .unwrap_or(model_id)
        .to_ascii_lowercase();

    let explicit_generate = modality_capabilities
        .iter()
        .any(|cap| cap.eq_ignore_ascii_case("image.generate"));
    let explicit_edit = modality_capabilities
        .iter()
        .any(|cap| cap.eq_ignore_ascii_case("image.edit"));
    let explicit_enhance = modality_capabilities
        .iter()
        .any(|cap| cap.eq_ignore_ascii_case("image.enhance"));
    let has_explicit = explicit_generate || explicit_edit || explicit_enhance;

    // Guard against non-image utility/media models unless explicitly declared.
    if !has_explicit && is_non_image_media_id(&base_id) {
        return Vec::new();
    }

    let kind_is_image = model_kind.is_some_and(|kind| {
        matches!(
            kind.to_ascii_lowercase().as_str(),
            "image" | "image-generation" | "image-edit" | "image-enhance"
        )
    });
    let outputs_image = output_modalities
        .iter()
        .any(|modality| modality.eq_ignore_ascii_case("image"));
    let dedicated_image_provider = matches!(
        driver_lower.as_str(),
        "black-forest-labs" | "bfl" | "fal" | "stability" | "recraft" | "luma"
    ) || matches!(
        provider_lower.as_str(),
        "black-forest-labs" | "bfl" | "fal" | "stability" | "recraft" | "luma"
    );
    let known_image_model = is_known_image_model_id(&base_id);

    let is_image_model =
        has_explicit || kind_is_image || outputs_image || dedicated_image_provider || known_image_model;
    if !is_image_model {
        return Vec::new();
    }

    let edit_only = model_kind.is_some_and(|kind| kind.eq_ignore_ascii_case("image-edit"))
        || base_id.contains("seededit")
        || base_id.ends_with("-image-edit")
        || base_id.contains("qwen-image-edit");

    let generate_only = is_generate_only_model(&provider_lower, &driver_lower, &base_id);

    let supports_generate = explicit_generate || (!edit_only && (!has_explicit || !explicit_edit));
    let supports_edit = explicit_edit || (!generate_only && !is_strictly_generate_only_explicit(modality_capabilities));
    let supports_enhance = explicit_enhance || supports_edit;

    let mut ops = Vec::with_capacity(3);
    if supports_generate {
        ops.push(AdapterOperation {
            category: "image".into(),
            operation: "generate".into(),
        });
    }
    if supports_edit {
        ops.push(AdapterOperation {
            category: "image".into(),
            operation: "edit".into(),
        });
    }
    if supports_enhance {
        ops.push(AdapterOperation {
            category: "image".into(),
            operation: "enhance".into(),
        });
    }
    ops
}

fn is_strictly_generate_only_explicit(modality_capabilities: &[String]) -> bool {
    let has_generate = modality_capabilities
        .iter()
        .any(|cap| cap.eq_ignore_ascii_case("image.generate"));
    let has_edit_or_enhance = modality_capabilities
        .iter()
        .any(|cap| cap.eq_ignore_ascii_case("image.edit") || cap.eq_ignore_ascii_case("image.enhance"));
    // Many bundled catalog entries declare only `["image.generate"]` even for
    // edit-capable models (e.g. gpt-image-1 / flux-kontext); rely on known
    // generate-only exclusions rather than blocking them here.
    let _ = (has_generate, has_edit_or_enhance);
    false
}

fn is_non_image_media_id(base_id: &str) -> bool {
    [
        "embedding",
        "embed-",
        "-embed",
        "whisper",
        "transcribe",
        "moderation",
        "rerank",
        "tts-",
        "-tts",
        "speech-",
        "audio-",
        "realtime",
        "sora",
        "veo-",
        "veo2",
        "veo3",
        "ray-2",
        "ray-flash",
        "kling-v",
        "runway",
        "wan-video",
        "t2v",
        "i2v",
        "text-to-video",
        "image-to-video",
        "music-",
    ]
    .iter()
    .any(|needle| base_id.contains(needle))
}

fn is_known_image_model_id(base_id: &str) -> bool {
    let prefixes = [
        "gpt-image",
        "chatgpt-image",
        "dall-e",
        "imagen",
        "grok-2-image",
        "grok-imagine-image",
        "flux",
        "stable-image",
        "stable-diffusion",
        "sd3",
        "sdxl",
        "recraft",
        "photon",
        "cogview",
        "glm-image",
        "seedream",
        "seededit",
        "doubao-seedream",
        "qwen-image",
        "wanx",
        "ideogram",
        "kolors",
        "hunyuan-image",
        "hidream",
        "nano-banana",
        "bria-",
        "playground-v",
        "janus-pro",
        "ernie-irag",
        "irag-",
        "jimeng",
        "midjourney",
    ];
    if prefixes.iter().any(|prefix| base_id.starts_with(prefix)) {
        return true;
    }
    (base_id.contains("gemini") && base_id.contains("image"))
        || base_id.contains("nova-canvas")
        || base_id.contains("titan-image")
        || base_id.contains("image-generation")
        || base_id.contains("-t2i")
        || base_id.contains("-i2i")
}

fn is_generate_only_model(provider_lower: &str, driver_lower: &str, base_id: &str) -> bool {
    if matches!(
        driver_lower,
        "stability" | "recraft" | "prodia"
    ) || matches!(provider_lower, "stability" | "recraft" | "prodia")
    {
        return true;
    }
    if base_id.starts_with("dall-e-3")
        || base_id.starts_with("imagen")
        || base_id.starts_with("grok-2-image")
        || base_id.starts_with("cogview-3")
        || base_id.starts_with("cogview-4")
        || base_id.starts_with("stable-image")
        || base_id.starts_with("stable-diffusion")
        || base_id.starts_with("sd3")
        || base_id.starts_with("sdxl")
        || base_id.starts_with("recraft")
    {
        return true;
    }
    if base_id.starts_with("flux")
        && (base_id.contains("schnell") || base_id.starts_with("flux-pro-1.1"))
        && !base_id.contains("kontext")
        && !base_id.contains("fill")
        && !base_id.contains("redux")
        && !base_id.contains("canny")
        && !base_id.contains("depth")
        && !base_id.starts_with("flux-2")
    {
        return true;
    }
    false
}

/// Process plugin that installs the built-in image adapter and registers the
/// four image modality tools (`image_generate`, `image_edit`, `image_enhance`,
/// `image_understand`) into every Session.
pub struct ModalityImagePlugin {
    provider: Key<ProviderService>,
    parts: Key<PartRegistry>,
}

impl ModalityImagePlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            provider: names.key()?,
            parts: names.key()?,
        })
    }
}

impl DynPlugin for ModalityImagePlugin {
    fn name(&self) -> &str {
        "ModalityImage"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.provider.erase(), self.parts.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let provider = ctx.require_at(&self.provider)?;
            let parts = ctx.require_at(&self.parts)?;
            let adapter = Arc::new(AimuxModalityAdapter::new(provider));
            ctx.provide(BuiltinModalityAdapterService(adapter))?;
            PartRegistry::register(
                &parts,
                ctx,
                PartScope::Session,
                "ModalityImageTools",
                |mount| Ok(Some(Box::new(ModalityToolsSessionPlugin::new(mount.names)?))),
            )?;
            Ok(Effect::Done)
        })
    }
}

struct ModalityToolsSessionPlugin {
    tools: Key<ToolRegistry>,
    config: Key<SessionConfig>,
    identity: Key<SessionIdentity>,
    runtime: Key<ModalityRuntime>,
    auxiliary: Key<AuxiliaryModelHost>,
}

impl ModalityToolsSessionPlugin {
    fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            tools: names.key()?,
            config: names.key()?,
            identity: names.key()?,
            runtime: names.key()?,
            auxiliary: names.key()?,
        })
    }
}

impl DynPlugin for ModalityToolsSessionPlugin {
    fn name(&self) -> &str {
        "ModalityImageTools"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.tools.erase(),
            self.config.erase(),
            self.identity.erase(),
            self.runtime.erase(),
            self.auxiliary.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let tools = ctx.require_at(&self.tools)?;
            let config = ctx.require_at(&self.config)?;
            let identity = ctx.require_at(&self.identity)?;
            let runtime = ctx.require_at(&self.runtime)?;
            let auxiliary = ctx.require_at(&self.auxiliary)?;
            let state = Arc::new(SessionImageTools {
                cwd: PathBuf::from(&config.cwd),
                additional_directories: config
                    .additional_directories
                    .iter()
                    .map(PathBuf::from)
                    .collect(),
                session_id: identity.session_id.clone(),
                runtime,
                auxiliary,
            });
            for (name, description, schema, risk) in [
                (
                    "image_generate",
                    "Generate one or more images from a text prompt using the configured image generation model (Settings → Modality → Image generation). Saves full-resolution image(s) to disk and returns an inline preview.",
                    generate_schema(),
                    Some("network"),
                ),
                (
                    "image_edit",
                    "Edit an existing image (or combine reference images) using instructions and an optional mask via the configured image editing model (Settings → Modality → Image editing). Saves full-resolution image(s) to disk and returns an inline preview.",
                    edit_schema(),
                    Some("network"),
                ),
                (
                    "image_enhance",
                    "Enhance an existing image (upscale, restore, denoise, sharpen, remove_background, or colorize) using the configured image enhancement model (Settings → Modality → Image enhancement). Saves the enhanced image to disk and returns an inline preview.",
                    enhance_schema(),
                    Some("network"),
                ),
                (
                    "image_understand",
                    "Analyze and answer questions about one or more local image files using the configured image understanding (vision) model (Settings → Modality → Image understanding). Ideal for OCR, screenshot review, diagram reading, and visual inspection.",
                    understand_schema(),
                    Some("read_workspace"),
                ),
            ] {
                tools.register(
                    ctx,
                    ToolContribution {
                        definition: ToolDefinition {
                            name: name.into(),
                            description: description.into(),
                            input_schema: serde_json::from_value(schema)
                                .expect("valid image tool schema"),
                            source: ToolSource::Extension,
                            risk: risk.map(str::to_owned),
                            file_changes: None,
                            metadata: None,
                        },
                        handler: Arc::new(ImageToolHandler {
                            name,
                            state: state.clone(),
                        }),
                    },
                )?;
            }
            Ok(Effect::Done)
        })
    }
}

fn generate_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "prompt": {
                "type": "string",
                "minLength": 1,
                "description": "Detailed text description of the image to generate."
            },
            "output_path": {
                "type": "string",
                "description": "Optional output file path inside the workspace. Defaults to generated-images/generate-<timestamp>.<ext>."
            },
            "size": {
                "type": "string",
                "description": "Optional pixel dimensions in WIDTHxHEIGHT form (e.g. 1024x1024, 1536x1024)."
            },
            "aspect_ratio": {
                "type": "string",
                "description": "Optional aspect ratio in W:H form (e.g. 1:1, 16:9, 9:16, 4:3, 3:2)."
            },
            "n": {
                "type": "integer",
                "minimum": 1,
                "maximum": 4,
                "description": "Number of images to generate (1-4, default 1)."
            },
            "seed": {
                "type": "integer",
                "description": "Optional deterministic seed for providers that support it."
            },
            "model": {
                "type": "string",
                "description": "Optional explicit model override as providerId/modelId."
            }
        },
        "required": ["prompt"],
        "additionalProperties": false
    })
}

fn edit_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "image_path": {
                "type": "string",
                "minLength": 1,
                "description": "Path to the primary source image file to edit."
            },
            "prompt": {
                "type": "string",
                "minLength": 1,
                "description": "Editing instructions describing what to change, add, remove, or restyle."
            },
            "reference_image_paths": {
                "type": "array",
                "items": { "type": "string", "minLength": 1 },
                "maxItems": 3,
                "description": "Optional additional reference image paths for multi-image editing."
            },
            "mask_path": {
                "type": "string",
                "description": "Optional PNG mask file path marking editable regions."
            },
            "output_path": {
                "type": "string",
                "description": "Optional output file path inside the workspace."
            },
            "size": {
                "type": "string",
                "description": "Optional output dimensions in WIDTHxHEIGHT form."
            },
            "aspect_ratio": {
                "type": "string",
                "description": "Optional output aspect ratio in W:H form."
            },
            "n": {
                "type": "integer",
                "minimum": 1,
                "maximum": 4,
                "description": "Number of edited variants to produce (1-4, default 1)."
            },
            "seed": {
                "type": "integer",
                "description": "Optional deterministic seed."
            },
            "model": {
                "type": "string",
                "description": "Optional explicit model override as providerId/modelId."
            }
        },
        "required": ["image_path", "prompt"],
        "additionalProperties": false
    })
}

fn enhance_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "image_path": {
                "type": "string",
                "minLength": 1,
                "description": "Path to the source image file to enhance."
            },
            "mode": {
                "type": "string",
                "enum": ["upscale", "restore", "denoise", "sharpen", "remove_background", "colorize"],
                "description": "Enhancement operation mode (default: upscale)."
            },
            "prompt": {
                "type": "string",
                "description": "Optional additional guidance while preserving the original subject and composition."
            },
            "output_path": {
                "type": "string",
                "description": "Optional output file path inside the workspace."
            },
            "size": {
                "type": "string",
                "description": "Optional target dimensions in WIDTHxHEIGHT form."
            },
            "aspect_ratio": {
                "type": "string",
                "description": "Optional target aspect ratio in W:H form."
            },
            "seed": {
                "type": "integer",
                "description": "Optional deterministic seed."
            },
            "model": {
                "type": "string",
                "description": "Optional explicit model override as providerId/modelId."
            }
        },
        "required": ["image_path"],
        "additionalProperties": false
    })
}

fn understand_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "image_path": {
                "type": "string",
                "minLength": 1,
                "description": "Path to a local image file to analyze."
            },
            "image_paths": {
                "type": "array",
                "items": { "type": "string", "minLength": 1 },
                "minItems": 1,
                "maxItems": 4,
                "description": "Multiple local image file paths to inspect or compare (up to 4)."
            },
            "question": {
                "type": "string",
                "description": "Question or task to perform on the image(s). Defaults to a detailed visual description and OCR summary."
            },
            "model": {
                "type": "string",
                "description": "Optional explicit vision model override as providerId/modelId."
            }
        },
        "additionalProperties": false
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GenerateArgs {
    prompt: String,
    output_path: Option<String>,
    size: Option<String>,
    aspect_ratio: Option<String>,
    n: Option<u32>,
    seed: Option<u64>,
    model: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    image_path: String,
    prompt: String,
    #[serde(default)]
    reference_image_paths: Vec<String>,
    mask_path: Option<String>,
    output_path: Option<String>,
    size: Option<String>,
    aspect_ratio: Option<String>,
    n: Option<u32>,
    seed: Option<u64>,
    model: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnhanceArgs {
    image_path: String,
    mode: Option<String>,
    prompt: Option<String>,
    output_path: Option<String>,
    size: Option<String>,
    aspect_ratio: Option<String>,
    seed: Option<u64>,
    model: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnderstandArgs {
    image_path: Option<String>,
    #[serde(default)]
    image_paths: Vec<String>,
    question: Option<String>,
    model: Option<String>,
}

struct ImageToolHandler {
    name: &'static str,
    state: Arc<SessionImageTools>,
}

impl ToolHandler for ImageToolHandler {
    fn execute(
        &self,
        call: ToolCall,
        _context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        let name = self.name;
        let state = self.state.clone();
        Box::pin(async move {
            let result = match name {
                "image_generate" => state.run_generate(call.input, cancel).await,
                "image_edit" => state.run_edit(call.input, cancel).await,
                "image_enhance" => state.run_enhance(call.input, cancel).await,
                "image_understand" => state.run_understand(call.input, cancel).await,
                _ => Err(format!("Unknown image modality tool: {name}")),
            };
            Ok(result.unwrap_or_else(ToolResult::error))
        })
    }
}

struct SessionImageTools {
    cwd: PathBuf,
    additional_directories: Vec<PathBuf>,
    session_id: String,
    runtime: Arc<ModalityRuntime>,
    auxiliary: Arc<AuxiliaryModelHost>,
}

impl SessionImageTools {
    async fn run_generate(
        &self,
        input: lacus_agent_types::JsonObject,
        cancel: CancellationToken,
    ) -> Result<ToolResult, String> {
        let args: GenerateArgs = serde_json::from_value(Value::Object(input))
            .map_err(|error| format!("Invalid arguments: {error}"))?;
        let prompt = args.prompt.trim().to_owned();
        if prompt.is_empty() {
            return Err("prompt must not be empty".into());
        }
        let explicit = parse_model_override(args.model.as_deref())?;
        let n = args.n.unwrap_or(1).clamp(1, MAX_OUTPUT_IMAGES);
        if let Some(requested_output) = args.output_path.as_deref() {
            for index in 0..n as usize {
                self.resolve_output_path(
                    Some(requested_output),
                    None,
                    "generated",
                    "png",
                    index,
                    n as usize,
                )?;
            }
        }
        let request = ImageExecutionRequest {
            operation: ImageExecutionOperation::Generate,
            prompt: Some(prompt),
            n,
            size: args.size,
            aspect_ratio: args.aspect_ratio,
            seed: args.seed,
        };
        let (target, outcome) = self
            .runtime
            .execute_image(ImageOperation::Generate, explicit, request, &cancel)
            .await?;
        self.persist_and_format(
            "generate",
            &target,
            outcome,
            args.output_path.as_deref(),
            None,
            "generated",
        )
        .await
    }

    async fn run_edit(
        &self,
        input: lacus_agent_types::JsonObject,
        cancel: CancellationToken,
    ) -> Result<ToolResult, String> {
        let args: EditArgs = serde_json::from_value(Value::Object(input))
            .map_err(|error| format!("Invalid arguments: {error}"))?;
        let prompt = args.prompt.trim().to_owned();
        if prompt.is_empty() {
            return Err("prompt must not be empty".into());
        }
        let explicit = parse_model_override(args.model.as_deref())?;
        let primary_path = self.resolve_read_path(&args.image_path)?;
        let n = args.n.unwrap_or(1).clamp(1, MAX_OUTPUT_IMAGES);
        if let Some(requested_output) = args.output_path.as_deref() {
            for index in 0..n as usize {
                self.resolve_output_path(
                    Some(requested_output),
                    Some(&primary_path),
                    "edited",
                    "png",
                    index,
                    n as usize,
                )?;
            }
        }
        let mut files = vec![read_input_image(&primary_path).await?];
        for extra in args.reference_image_paths.iter().take(3) {
            let path = self.resolve_read_path(extra)?;
            files.push(read_input_image(&path).await?);
        }
        let mask = match args.mask_path.as_deref() {
            Some(path) if !path.trim().is_empty() => {
                let resolved = self.resolve_read_path(path)?;
                Some(read_input_image(&resolved).await?)
            }
            _ => None,
        };
        let request = ImageExecutionRequest {
            operation: ImageExecutionOperation::Edit { files, mask },
            prompt: Some(prompt),
            n,
            size: args.size,
            aspect_ratio: args.aspect_ratio,
            seed: args.seed,
        };
        let (target, outcome) = self
            .runtime
            .execute_image(ImageOperation::Edit, explicit, request, &cancel)
            .await?;
        self.persist_and_format(
            "edit",
            &target,
            outcome,
            args.output_path.as_deref(),
            Some(&primary_path),
            "edited",
        )
        .await
    }

    async fn run_enhance(
        &self,
        input: lacus_agent_types::JsonObject,
        cancel: CancellationToken,
    ) -> Result<ToolResult, String> {
        let args: EnhanceArgs = serde_json::from_value(Value::Object(input))
            .map_err(|error| format!("Invalid arguments: {error}"))?;
        let mode = match args.mode.as_deref() {
            Some(raw) => ImageEnhanceMode::parse(raw).ok_or_else(|| {
                format!(
                    "Unknown enhance mode {raw:?}. Supported modes: upscale, restore, denoise, sharpen, remove_background, colorize."
                )
            })?,
            None => ImageEnhanceMode::Upscale,
        };
        let explicit = parse_model_override(args.model.as_deref())?;
        let source_path = self.resolve_read_path(&args.image_path)?;
        if let Some(requested_output) = args.output_path.as_deref() {
            self.resolve_output_path(
                Some(requested_output),
                Some(&source_path),
                mode.id(),
                "png",
                0,
                1,
            )?;
        }
        let file = read_input_image(&source_path).await?;
        let request = ImageExecutionRequest {
            operation: ImageExecutionOperation::Enhance { file, mode },
            prompt: args.prompt.filter(|p| !p.trim().is_empty()),
            n: 1,
            size: args.size,
            aspect_ratio: args.aspect_ratio,
            seed: args.seed,
        };
        let (target, outcome) = self
            .runtime
            .execute_image(ImageOperation::Enhance, explicit, request, &cancel)
            .await?;
        self.persist_and_format(
            "enhance",
            &target,
            outcome,
            args.output_path.as_deref(),
            Some(&source_path),
            mode.id(),
        )
        .await
    }

    async fn run_understand(
        &self,
        input: lacus_agent_types::JsonObject,
        cancel: CancellationToken,
    ) -> Result<ToolResult, String> {
        let args: UnderstandArgs = serde_json::from_value(Value::Object(input))
            .map_err(|error| format!("Invalid arguments: {error}"))?;
        let mut raw_paths = Vec::new();
        if let Some(single) = args.image_path.filter(|p| !p.trim().is_empty()) {
            raw_paths.push(single);
        }
        for path in args.image_paths {
            if !path.trim().is_empty() && !raw_paths.contains(&path) {
                raw_paths.push(path);
            }
        }
        if raw_paths.is_empty() {
            return Err("Provide image_path or image_paths (at least one image file).".into());
        }
        if raw_paths.len() > MAX_UNDERSTAND_IMAGES {
            return Err(format!(
                "At most {MAX_UNDERSTAND_IMAGES} images may be analyzed in one image_understand call."
            ));
        }

        let target = if let Some(explicit) = parse_model_override(args.model.as_deref())? {
            self.runtime
                .validate_explicit(ImageOperation::Understand, &explicit, &cancel)
                .await?
        } else {
            self.runtime
                .resolve_operation(ImageOperation::Understand, &cancel)
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| {
                    "No vision model is currently available for image understanding. Enable a vision-capable model in Settings → Model Providers and Settings → Modality.".to_owned()
                })?
        };

        let mut parts = Vec::with_capacity(raw_paths.len() + 1);
        let mut resolved_paths = Vec::with_capacity(raw_paths.len());
        for raw in &raw_paths {
            let path = self.resolve_read_path(raw)?;
            let file = read_input_image(&path).await?;
            let (media_type, base64_data) = scale_for_model(file.bytes)
                .await
                .map_err(|error| format!("Cannot prepare {} for vision model: {error}", path.display()))?;
            resolved_paths.push(path.to_string_lossy().into_owned());
            parts.push(MessagePart::Image {
                source: ImageSource {
                    source_type: ImageSourceType::Base64,
                    media_type,
                    data: Some(base64_data),
                    url: None,
                },
            });
        }

        let question = args
            .question
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .unwrap_or("Describe the image(s) clearly and transcribe any important visible text or data.");
        parts.push(MessagePart::Text {
            provider_metadata: None,
            text: question.to_owned(),
            start_time: None,
            end_time: None,
        });

        let aux_request = AuxiliaryRequest {
            system: Some(UNDERSTAND_SYSTEM_PROMPT.to_owned()),
            messages: vec![Message {
                role: Role::User,
                content: MessageContent::Parts(parts),
            }],
            max_output_tokens: Some(4096),
            session_id: Some(self.session_id.clone()),
            reasoning_effort: None,
        };

        let reply = self
            .auxiliary
            .0
            .complete(target.clone(), aux_request, cancel)
            .await
            .map_err(|error| format!("Vision model {}/{} failed: {error}", target.provider_id, target.model_id))?;

        let analysis = reply.text.trim().to_owned();
        let summary = format!(
            "Analyzed {} image(s) with {}/{}:\n\n{}",
            resolved_paths.len(),
            target.provider_id,
            target.model_id,
            if analysis.is_empty() {
                "(The vision model returned an empty response.)"
            } else {
                analysis.as_str()
            }
        );

        Ok(ToolResult {
            content: ToolContent::Text(summary),
            structured_content: json!({
                "operation": "understand",
                "model": {
                    "providerId": target.provider_id,
                    "modelId": target.model_id,
                },
                "files": resolved_paths,
                "analysis": analysis,
            })
            .as_object()
            .cloned(),
            ..ToolResult::text(String::new())
        })
    }

    async fn persist_and_format(
        &self,
        operation: &str,
        target: &ModelId,
        outcome: ImageExecutionResult,
        requested_output: Option<&str>,
        source_path: Option<&Path>,
        tag: &str,
    ) -> Result<ToolResult, String> {
        let total = outcome.images.len();
        let mut blocks = Vec::with_capacity(total + 1);
        let mut lines = vec![format!(
            "Completed image.{operation} with {}/{} ({total} image{}):",
            target.provider_id,
            target.model_id,
            if total == 1 { "" } else { "s" }
        )];
        let mut files_meta = Vec::with_capacity(total);

        for (index, image) in outcome.images.into_iter().enumerate() {
            let ext = extension_for_media_type(&image.media_type);
            let output_path = self.resolve_output_path(
                requested_output,
                source_path,
                tag,
                ext,
                index,
                total,
            )?;
            if let Some(parent) = output_path.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|error| format!("Cannot create directory {}: {error}", parent.display()))?;
                let canonical_parent = parent
                    .canonicalize()
                    .map_err(|error| format!("Cannot verify directory {}: {error}", parent.display()))?;
                if !self.is_allowed_write_root(&canonical_parent) {
                    return Err(format!(
                        "Refusing to write output image outside the workspace, authorized directories, or lacus-images temp directory: {}",
                        output_path.display()
                    ));
                }
            }
            if let Ok(meta) = tokio::fs::symlink_metadata(&output_path).await
                && meta.file_type().is_symlink()
            {
                return Err(format!(
                    "Refusing to overwrite symlink at {}",
                    output_path.display()
                ));
            }
            let byte_len = image.bytes.len();
            tokio::fs::write(&output_path, &image.bytes)
                .await
                .map_err(|error| format!("Cannot write image {}: {error}", output_path.display()))?;

            let display_path = self.display_path(&output_path);
            lines.push(format!(
                "- {} ({}, {} KB)",
                display_path,
                image.media_type,
                (byte_len + 1023) / 1024
            ));
            if let Some(revised) = image.revised_prompt.as_deref()
                && !revised.trim().is_empty()
            {
                lines.push(format!("  Revised prompt: {}", revised.trim()));
            }
            files_meta.push(json!({
                "path": output_path.to_string_lossy(),
                "displayPath": display_path,
                "mediaType": image.media_type,
                "bytes": byte_len,
                "revisedPrompt": image.revised_prompt,
            }));

            match scale_for_model(image.bytes).await {
                Ok((preview_media, preview_b64)) => {
                    blocks.push(ContentBlock::Image {
                        source: ImageSource {
                            source_type: ImageSourceType::Base64,
                            media_type: preview_media,
                            data: Some(preview_b64),
                            url: None,
                        },
                    });
                }
                Err(reason) => {
                    lines.push(format!(
                        "  (Inline preview omitted; open the saved file at {display_path}: {reason})"
                    ));
                }
            }
        }

        if !outcome.warnings.is_empty() {
            lines.push(format!("Warnings: {}", outcome.warnings.join("; ")));
        }

        let mut all_blocks = Vec::with_capacity(blocks.len() + 1);
        all_blocks.push(ContentBlock::Text {
            text: lines.join("\n"),
        });
        all_blocks.extend(blocks);

        Ok(ToolResult {
            content: ToolContent::Blocks(all_blocks),
            structured_content: json!({
                "operation": operation,
                "model": {
                    "providerId": target.provider_id,
                    "modelId": target.model_id,
                },
                "files": files_meta,
                "warnings": outcome.warnings,
            })
            .as_object()
            .cloned(),
            ..ToolResult::text(String::new())
        })
    }

    fn resolve_read_path(&self, raw: &str) -> Result<PathBuf, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("Image path must not be empty".into());
        }
        let candidate = Path::new(trimmed);
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else if !self.cwd.as_os_str().is_empty() {
            self.cwd.join(candidate)
        } else {
            return Err(format!(
                "Relative image path {trimmed:?} cannot be resolved without a workspace folder; provide an absolute path."
            ));
        };
        let canonical = joined
            .canonicalize()
            .map_err(|error| format!("Image file {trimmed:?} not found: {error}"))?;
        if !canonical.is_file() {
            return Err(format!("Path {trimmed:?} is not a regular file"));
        }
        if !self.is_allowed_read_root(&canonical) {
            return Err(format!(
                "Refusing to read image outside the workspace or authorized directories: {}",
                canonical.display()
            ));
        }
        Ok(canonical)
    }

    fn resolve_output_path(
        &self,
        requested: Option<&str>,
        source_path: Option<&Path>,
        tag: &str,
        ext: &str,
        index: usize,
        total: usize,
    ) -> Result<PathBuf, String> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let base_dir = if !self.cwd.as_os_str().is_empty() {
            self.cwd.clone()
        } else {
            ensure_private_temp_images_dir()?
        };

        let raw_target = match requested.map(str::trim).filter(|s| !s.is_empty()) {
            Some(path) => {
                let candidate = Path::new(path);
                let target = if candidate.is_absolute() {
                    candidate.to_path_buf()
                } else {
                    base_dir.join(candidate)
                };
                if total > 1 {
                    append_suffix(&target, &format!("-{}", index + 1), ext)
                } else if target.extension().is_none() {
                    target.with_extension(ext)
                } else {
                    target
                }
            }
            None => {
                let suffix = if total > 1 {
                    format!("-{}", index + 1)
                } else {
                    String::new()
                };
                if let Some(src) = source_path
                    && let Some(parent) = src.parent()
                    && self.is_allowed_write_root(parent)
                {
                    let stem = src
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("image");
                    parent.join(format!("{stem}-{tag}-{stamp}{suffix}.{ext}"))
                } else {
                    base_dir
                        .join("generated-images")
                        .join(format!("{tag}-{stamp}{suffix}.{ext}"))
                }
            }
        };

        let normalized = normalize_lexical(&raw_target);
        if normalized.components().any(|comp| {
            matches!(comp, std::path::Component::Normal(name) if name.to_string_lossy().eq_ignore_ascii_case(".git"))
        }) {
            return Err(format!(
                "Refusing to write output image inside .git metadata directory: {}",
                normalized.display()
            ));
        }
        if let Ok(meta) = std::fs::symlink_metadata(&normalized)
            && meta.file_type().is_symlink()
        {
            return Err(format!(
                "Refusing to write output image through symlink: {}",
                normalized.display()
            ));
        }
        let resolved = canonicalize_with_tail(&normalized)?;
        if resolved.components().any(|comp| {
            matches!(comp, std::path::Component::Normal(name) if name.to_string_lossy().eq_ignore_ascii_case(".git"))
        }) {
            return Err(format!(
                "Refusing to write output image inside .git metadata directory: {}",
                resolved.display()
            ));
        }
        if !self.is_allowed_write_root(&resolved) {
            return Err(format!(
                "Refusing to write output image outside the workspace, authorized directories, or lacus-images temp directory: {}",
                resolved.display()
            ));
        }
        if is_under_private_temp_images_root(&resolved) {
            ensure_private_temp_images_dir()?;
        }
        Ok(resolved)
    }

    fn allowed_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if !self.cwd.as_os_str().is_empty() {
            if let Ok(canon) = self.cwd.canonicalize() {
                roots.push(canon);
            } else {
                roots.push(normalize_lexical(&self.cwd));
            }
        }
        for dir in &self.additional_directories {
            if let Ok(canon) = dir.canonicalize() {
                roots.push(canon);
            } else {
                roots.push(normalize_lexical(dir));
            }
        }
        let temp = std::env::temp_dir();
        let temp_images = private_temp_images_dir();
        match std::fs::symlink_metadata(&temp_images) {
            Ok(meta) => {
                if is_trusted_private_dir(&meta)
                    && let Ok(canon) = temp_images.canonicalize()
                {
                    roots.push(canon);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if let Some(name) = temp_images.file_name() {
                    if let Ok(temp_canon) = temp.canonicalize() {
                        roots.push(temp_canon.join(name));
                    } else {
                        roots.push(normalize_lexical(&temp_images));
                    }
                }
            }
            Err(_) => {}
        }
        roots
    }

    fn is_allowed_read_root(&self, canonical_target: &Path) -> bool {
        self.allowed_roots()
            .iter()
            .any(|root| canonical_target.starts_with(root))
    }

    fn is_allowed_write_root(&self, target: &Path) -> bool {
        let Ok(resolved) = canonicalize_with_tail(target) else {
            return false;
        };
        self.allowed_roots()
            .iter()
            .any(|root| resolved.starts_with(root))
    }

    fn display_path(&self, path: &Path) -> String {
        if !self.cwd.as_os_str().is_empty()
            && let Ok(rel) = path.strip_prefix(&self.cwd)
        {
            return rel.to_string_lossy().into_owned();
        }
        path.to_string_lossy().into_owned()
    }
}

fn private_temp_images_dir() -> PathBuf {
    #[cfg(unix)]
    {
        let uid = unsafe { libc::geteuid() };
        std::env::temp_dir().join(format!("lacus-images-{uid}"))
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join("lacus-images")
    }
}

fn is_trusted_private_dir(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let uid = unsafe { libc::geteuid() };
        meta.uid() == uid && (meta.permissions().mode() & 0o077) == 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn is_under_private_temp_images_root(resolved: &Path) -> bool {
    let temp = std::env::temp_dir();
    let temp_images = private_temp_images_dir();
    let expected = if let Some(name) = temp_images.file_name() {
        temp.canonicalize()
            .map(|canon| canon.join(name))
            .unwrap_or_else(|_| normalize_lexical(&temp_images))
    } else {
        normalize_lexical(&temp_images)
    };
    resolved.starts_with(&expected)
}

fn ensure_private_temp_images_dir() -> Result<PathBuf, String> {
    let dir = private_temp_images_dir();
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(&dir) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(err) => {
            return Err(format!(
                "Failed to create private temp image directory {}: {err}",
                dir.display()
            ));
        }
    }
    // Always inspect via symlink_metadata after creation to prevent symlink or
    // wide-permission directory TOCTOU races in shared temp directories.
    let meta = std::fs::symlink_metadata(&dir).map_err(|err| {
        format!(
            "Failed to inspect temp image directory {}: {err}",
            dir.display()
        )
    })?;
    if !is_trusted_private_dir(&meta) {
        return Err(format!(
            "Refusing to use untrusted temp image directory: {}",
            dir.display()
        ));
    }
    Ok(dir)
}

fn parse_model_override(raw: Option<&str>) -> Result<Option<ModelId>, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let Some((provider_id, model_id)) = raw.split_once('/') else {
        return Err(format!(
            "Invalid model override {raw:?}; expected \"providerId/modelId\"."
        ));
    };
    if provider_id.trim().is_empty() || model_id.trim().is_empty() {
        return Err(format!(
            "Invalid model override {raw:?}; both providerId and modelId are required."
        ));
    }
    Ok(Some(ModelId {
        provider_id: provider_id.trim().to_owned(),
        model_id: model_id.trim().to_owned(),
    }))
}

async fn read_input_image(path: &Path) -> Result<ImageInputFile, String> {
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|error| format!("Cannot read {}: {error}", path.display()))?;
    if meta.len() == 0 {
        return Err(format!("Image file {} is empty", path.display()));
    }
    if meta.len() > MAX_INPUT_IMAGE_BYTES {
        return Err(format!(
            "Image file {} exceeds the 25 MiB limit ({} bytes)",
            path.display(),
            meta.len()
        ));
    }
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|error| format!("Cannot read {}: {error}", path.display()))?;
    let media_type = detect_supported_image_media_type(&bytes)
        .ok_or_else(|| format!("File {} is not a supported image format", path.display()))?
        .to_owned();
    Ok(ImageInputFile { media_type, bytes })
}

fn detect_supported_image_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else {
        None
    }
}

/// Canonicalizes the deepest existing ancestor of `path` and re-appends any
/// not-yet-created suffix components so symlinked or dangling-symlink ancestors
/// cannot escape roots.
fn canonicalize_with_tail(path: &Path) -> Result<PathBuf, String> {
    let normalized = normalize_lexical(path);
    let mut cursor = normalized.as_path();
    let mut missing = Vec::new();
    loop {
        match std::fs::symlink_metadata(cursor) {
            Ok(meta) => {
                let mut canonical = cursor.canonicalize().map_err(|error| {
                    if meta.file_type().is_symlink() {
                        format!(
                            "Refusing to resolve dangling symlink {}: {error}",
                            cursor.display()
                        )
                    } else {
                        format!("Cannot resolve {}: {error}", cursor.display())
                    }
                })?;
                for segment in missing.into_iter().rev() {
                    canonical.push(segment);
                }
                return Ok(canonical);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!("Cannot inspect {}: {error}", cursor.display()));
            }
        }
        let Some(name) = cursor.file_name() else {
            return Ok(normalized);
        };
        missing.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            return Ok(normalized);
        };
        cursor = parent;
    }
}

/// Dedicated one-shot `image_understand` calls use a higher payload budget than
/// recurring inline tool images so retina screenshots and small code text stay legible.
const UNDERSTAND_IMAGE_BASE64_BYTES: u64 = 2 * 1024 * 1024;

async fn scale_for_model(bytes: Vec<u8>) -> Result<(String, String), String> {
    tokio::task::spawn_blocking(move || {
        let scaled = scale_image(Cursor::new(&bytes), UNDERSTAND_IMAGE_BASE64_BYTES)
            .map_err(|error| format!("Image could not be prepared for model preview: {error:?}"))?;
        Ok((
            scaled.media_type.to_owned(),
            base64::engine::general_purpose::STANDARD.encode(&scaled.bytes),
        ))
    })
    .await
    .map_err(|error| format!("Image scaling worker failed: {error}"))?
}

fn extension_for_media_type(media_type: &str) -> &'static str {
    match media_type.to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    }
}

fn append_suffix(path: &Path, suffix: &str, default_ext: &str) -> PathBuf {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(default_ext);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("image");
    let file_name = format!("{stem}{suffix}.{ext}");
    match path.parent() {
        Some(parent) => parent.join(file_name),
        None => PathBuf::from(file_name),
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
