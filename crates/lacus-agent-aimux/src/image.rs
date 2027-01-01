//! Multi-provider image generation, editing, and enhancement powered by `aimux`.
use crate::driver::{fetch, no_credential, split_query};
use aimux_core::{
    AbortSignal, ImageModel,
    image_model::{
        ImageCallOptions, ImageFile, ImageFileData, ImageOutputs, ImageResult, generate_image,
    },
    shared::{AspectRatio, SharedProviderOptions, Size},
};
use aimux_provider_utils::{
    Fetch, FetchFunction, FetchRequest, PinnedFetch, ProxyConfig, ReqwestFetch, Resolvable,
    multipart::{MultipartForm, media_type_to_extension},
    uint8_utils::{convert_base64_to_uint8_array, convert_uint8_array_to_base64},
};
use aimux_providers::{
    bedrock::{AmazonBedrockProviderSettings, create_amazon_bedrock},
    black_forest_labs::{BlackForestLabsProviderSettings, create_black_forest_labs},
    fal::{FalProviderSettings, create_fal},
    google::{GoogleProviderSettings, create_google},
    luma::{LumaProviderSettings, create_luma},
    openai::{OpenAIProviderSettings, create_openai},
    recraft::{RecraftProviderSettings, create_recraft},
    replicate::{ReplicateProviderSettings, create_replicate},
    stability::{StabilityProviderSettings, create_stability},
};
use futures_util::StreamExt;
use lacus_agent_capabilities::host::{BedrockAuth, BedrockModelConnection, ModelNetwork};
use std::{collections::HashMap, sync::Arc};
use tokio_util::sync::CancellationToken;

/// Maximum downloaded image payload size (32 MiB) when a provider returns URLs.
const MAX_DOWNLOAD_BYTES: usize = 32 * 1024 * 1024;
/// Maximum HTTP redirect hops followed when downloading an image URL.
const MAX_IMAGE_DOWNLOAD_REDIRECTS: usize = 5;
/// Default request timeout for image operations (180 seconds).
const DEFAULT_IMAGE_TIMEOUT_MS: u64 = 180_000;

/// Connection parameters for executing an image modality call.
#[derive(Clone)]
pub struct ImageConnection {
    pub provider_id: String,
    pub model_id: String,
    pub driver_kind: String,
    pub base_url: String,
    pub bearer: Option<String>,
    pub headers: HashMap<String, String>,
    pub network: ModelNetwork,
    pub bedrock: Option<BedrockModelConnection>,
}

/// Binary input image for editing or enhancement.
#[derive(Clone, Debug)]
pub struct ImageInputFile {
    pub media_type: String,
    pub bytes: Vec<u8>,
}

/// Supported image enhancement modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageEnhanceMode {
    Upscale,
    Restore,
    Denoise,
    Sharpen,
    RemoveBackground,
    Colorize,
}

impl ImageEnhanceMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "upscale" => Some(Self::Upscale),
            "restore" => Some(Self::Restore),
            "denoise" => Some(Self::Denoise),
            "sharpen" => Some(Self::Sharpen),
            "remove_background" | "remove-background" | "removebackground" => {
                Some(Self::RemoveBackground)
            }
            "colorize" | "colourise" => Some(Self::Colorize),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Upscale => "upscale",
            Self::Restore => "restore",
            Self::Denoise => "denoise",
            Self::Sharpen => "sharpen",
            Self::RemoveBackground => "remove_background",
            Self::Colorize => "colorize",
        }
    }

    /// Precision preservation-focused instruction for edit-capable models.
    pub fn default_prompt(self) -> &'static str {
        match self {
            Self::Upscale => {
                "Upscale this image to higher resolution with crisp, natural detail. Preserve the exact composition, subject identity, colors, lighting, and all readable text without inventing new objects."
            }
            Self::Restore => {
                "Restore this image by repairing scratches, compression artifacts, blur, and fading while faithfully preserving the original subjects, composition, and authentic appearance."
            }
            Self::Denoise => {
                "Remove digital noise and grain from this image while keeping sharp edges, natural textures, colors, and fine details intact. Do not alter the composition."
            }
            Self::Sharpen => {
                "Enhance clarity, micro-contrast, and edge sharpness of this image naturally without halos or over-sharpening artifacts. Preserve the exact composition and colors."
            }
            Self::RemoveBackground => {
                "Remove the background cleanly and leave only the main foreground subject isolated on a transparent background (or clean solid pure white if transparency is unsupported), preserving crisp hair and edge details."
            }
            Self::Colorize => {
                "Colorize this image with realistic, historically and naturally accurate colors, balanced lighting, and subtle skin and material tones while preserving every original detail and composition."
            }
        }
    }
}

/// Which image operation to execute.
#[derive(Clone, Debug)]
pub enum ImageExecutionOperation {
    Generate,
    Edit {
        files: Vec<ImageInputFile>,
        mask: Option<ImageInputFile>,
    },
    Enhance {
        file: ImageInputFile,
        mode: ImageEnhanceMode,
    },
}

/// Full execution request passed to [`execute_image`].
#[derive(Clone, Debug)]
pub struct ImageExecutionRequest {
    pub operation: ImageExecutionOperation,
    pub prompt: Option<String>,
    pub n: u32,
    pub size: Option<String>,
    pub aspect_ratio: Option<String>,
    pub seed: Option<u64>,
}

/// One generated or edited image payload.
#[derive(Clone, Debug)]
pub struct GeneratedImage {
    pub bytes: Vec<u8>,
    pub media_type: String,
    pub revised_prompt: Option<String>,
}

/// Result of an image execution call.
#[derive(Clone, Debug)]
pub struct ImageExecutionResult {
    pub images: Vec<GeneratedImage>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BackendRoute {
    Bedrock,
    Google,
    BlackForestLabs,
    Fal,
    Replicate,
    Stability,
    Recraft,
    Luma,
    OpenAI,
    OpenRouter,
    OpenAICompatible,
}

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

fn route_for(connection: &ImageConnection) -> BackendRoute {
    if connection.bedrock.is_some() || connection.driver_kind == "amazon-bedrock" {
        return BackendRoute::Bedrock;
    }
    if connection.driver_kind == "gemini" {
        return BackendRoute::Google;
    }
    let pid = connection.provider_id.to_ascii_lowercase();
    let host = url::Url::parse(&connection.base_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase()))
        .unwrap_or_default();

    if pid == "openrouter" || host_matches(&host, "openrouter.ai") {
        return BackendRoute::OpenRouter;
    }
    if pid == "black-forest-labs" || pid == "bfl" || host_matches(&host, "bfl.ai") {
        return BackendRoute::BlackForestLabs;
    }
    if pid == "fal" || pid == "fal-ai" || host_matches(&host, "fal.run") || host_matches(&host, "fal.ai") {
        return BackendRoute::Fal;
    }
    if pid == "replicate" || host_matches(&host, "replicate.com") {
        return BackendRoute::Replicate;
    }
    if pid == "stability" || pid == "stability-ai" || host_matches(&host, "stability.ai") {
        return BackendRoute::Stability;
    }
    if pid == "recraft" || host_matches(&host, "recraft.ai") {
        return BackendRoute::Recraft;
    }
    if pid == "luma" || pid == "luma-ai" || host_matches(&host, "lumalabs.ai") {
        return BackendRoute::Luma;
    }
    if matches!(
        connection.driver_kind.as_str(),
        "openai-responses" | "openai-codex" | "azure-openai"
    ) {
        return BackendRoute::OpenAI;
    }
    BackendRoute::OpenAICompatible
}

/// Sniffs PNG/JPEG/WebP/GIF from magic bytes, falling back to `image/png`.
pub fn sniff_image_media_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else {
        "image/png"
    }
}

fn build_transport(network: &ModelNetwork) -> ReqwestFetch {
    match &network.proxy {
        Some(proxy) => ReqwestFetch::new(ProxyConfig {
            all_url: Some(proxy.clone()),
            ..ProxyConfig::default()
        }),
        None => ReqwestFetch::default(),
    }
}

fn effective_network(network: &ModelNetwork) -> ModelNetwork {
    let mut next = network.clone();
    if next.timeout_ms.is_none() {
        next.timeout_ms = Some(DEFAULT_IMAGE_TIMEOUT_MS);
    }
    next
}

fn build_headers_for_route(
    connection: &ImageConnection,
    route: BackendRoute,
) -> HashMap<String, String> {
    let mut headers = connection.headers.clone();
    let Some(token) = &connection.bearer else {
        return headers;
    };
    match route {
        BackendRoute::Bedrock => {}
        BackendRoute::Google => {
            if !headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("x-goog-api-key"))
                && !headers
                    .keys()
                    .any(|name| name.eq_ignore_ascii_case("authorization"))
            {
                headers.insert("x-goog-api-key".into(), token.clone());
            }
        }
        BackendRoute::BlackForestLabs => {
            if !headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("x-key"))
            {
                headers.insert("x-key".into(), token.clone());
            }
        }
        BackendRoute::Fal => {
            if !headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("authorization"))
            {
                headers.insert("Authorization".into(), format!("Key {token}"));
            }
        }
        _ => {
            if !headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("authorization"))
            {
                headers.insert("Authorization".into(), format!("Bearer {token}"));
            }
        }
    }
    headers
}

fn build_abort_signal(cancel: &CancellationToken) -> (AbortSignal, tokio::task::JoinHandle<()>) {
    let signal = AbortSignal::new();
    let abort = signal.clone();
    let token = cancel.clone();
    let bridge = tokio::spawn(async move {
        token.cancelled().await;
        abort.abort();
    });
    (signal, bridge)
}

fn effective_prompt(request: &ImageExecutionRequest) -> Option<String> {
    match &request.operation {
        ImageExecutionOperation::Generate | ImageExecutionOperation::Edit { .. } => {
            request.prompt.clone().filter(|p| !p.trim().is_empty())
        }
        ImageExecutionOperation::Enhance { mode, .. } => {
            let base = mode.default_prompt();
            match request.prompt.as_deref().map(str::trim) {
                Some(extra) if !extra.is_empty() => Some(format!("{base} Additional guidance: {extra}")),
                _ => Some(base.to_owned()),
            }
        }
    }
}

fn to_aimux_file(file: &ImageInputFile) -> ImageFile {
    ImageFile::File {
        media_type: file.media_type.clone(),
        data: ImageFileData::Binary(file.bytes.clone()),
    }
}

fn build_call_options(
    connection: &ImageConnection,
    request: &ImageExecutionRequest,
    route: BackendRoute,
    signal: aimux_core::AbortSignal,
) -> Result<ImageCallOptions, String> {
    let size = request
        .size
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Size::parse)
        .transpose()
        .map_err(|e| format!("Invalid image size: {e}"))?;
    let aspect_ratio = request
        .aspect_ratio
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(AspectRatio::parse)
        .transpose()
        .map_err(|e| format!("Invalid aspect ratio: {e}"))?;

    let mut provider_options = SharedProviderOptions::new();
    let (prompt, files, mask) = match &request.operation {
        ImageExecutionOperation::Generate => (effective_prompt(request), None, None),
        ImageExecutionOperation::Edit { files, mask } => {
            if files.is_empty() {
                return Err("Image editing requires at least one source image".into());
            }
            (
                effective_prompt(request),
                Some(files.iter().map(to_aimux_file).collect()),
                mask.as_ref().map(to_aimux_file),
            )
        }
        ImageExecutionOperation::Enhance { file, mode } => {
            if route == BackendRoute::Bedrock && *mode == ImageEnhanceMode::RemoveBackground {
                let mut bedrock_opts = serde_json::Map::new();
                bedrock_opts.insert(
                    "taskType".into(),
                    serde_json::Value::String("BACKGROUND_REMOVAL".into()),
                );
                provider_options.insert("bedrock".into(), bedrock_opts);
                (None, Some(vec![to_aimux_file(file)]), None)
            } else {
                (effective_prompt(request), Some(vec![to_aimux_file(file)]), None)
            }
        }
    };

    let headers = build_headers_for_route(connection, route);
    Ok(ImageCallOptions {
        prompt,
        n: request.n.clamp(1, 4),
        size,
        aspect_ratio,
        seed: request.seed,
        files,
        mask,
        provider_options,
        abort_signal: Some(signal),
        max_retries: Some(1),
        timeout: None,
        headers: if headers.is_empty() {
            None
        } else {
            Some(headers)
        },
    })
}

fn decode_aimux_result(result: ImageResult) -> Result<ImageExecutionResult, String> {
    let revised_prompts: Vec<Option<String>> = result
        .provider_metadata
        .as_ref()
        .and_then(|meta| meta.get("openai"))
        .and_then(|openai| openai.get("images"))
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    item.get("revisedPrompt")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();

    let raw_images: Vec<Vec<u8>> = match result.images {
        ImageOutputs::Binary(list) => list,
        ImageOutputs::Base64(list) => list
            .into_iter()
            .map(|b64| {
                let cleaned = strip_data_url_prefix(&b64);
                convert_base64_to_uint8_array(cleaned)
                    .map_err(|_| "Provider returned invalid base64 image data".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?,
    };
    if raw_images.is_empty() {
        return Err("Provider returned no images".into());
    }
    let images = raw_images
        .into_iter()
        .enumerate()
        .map(|(index, bytes)| {
            let media_type = sniff_image_media_type(&bytes).to_owned();
            let revised_prompt = revised_prompts.get(index).cloned().flatten();
            GeneratedImage {
                bytes,
                media_type,
                revised_prompt,
            }
        })
        .collect();
    let warnings = result
        .warnings
        .into_iter()
        .map(|warning| format!("{warning:?}"))
        .collect();
    Ok(ImageExecutionResult { images, warnings })
}

fn strip_data_url_prefix(value: &str) -> &str {
    let trimmed = value.trim();
    if let Some(rest) = trimmed.strip_prefix("data:")
        && let Some((_, payload)) = rest.split_once(";base64,")
    {
        return payload;
    }
    trimmed
}

/// Executes an image generation, editing, or enhancement request against the
/// resolved provider connection.
pub async fn execute_image(
    connection: &ImageConnection,
    request: &ImageExecutionRequest,
    cancel: CancellationToken,
) -> Result<ImageExecutionResult, String> {
    if cancel.is_cancelled() {
        return Err("Image request was cancelled".into());
    }
    struct AbortGuard {
        signal: AbortSignal,
        bridge: tokio::task::JoinHandle<()>,
    }
    impl Drop for AbortGuard {
        fn drop(&mut self) {
            self.signal.abort();
            self.bridge.abort();
        }
    }
    let route = route_for(connection);
    let network = effective_network(&connection.network);
    let transport = build_transport(&network);
    let download_transport = transport.clone();
    let (base_url, query) = split_query(&connection.base_url);
    let fetch_fn = fetch(transport, &network, query);
    let (signal, bridge) = build_abort_signal(&cancel);
    let _abort_guard = AbortGuard {
        signal: signal.clone(),
        bridge,
    };

    match route {
        BackendRoute::OpenRouter => {
            execute_openrouter(
                &base_url,
                connection,
                request,
                fetch_fn,
                &download_transport,
                &network,
                signal,
            )
            .await
        }
        BackendRoute::OpenAICompatible => {
            execute_openai_compatible(
                &base_url,
                connection,
                request,
                fetch_fn,
                &download_transport,
                &network,
                signal,
            )
            .await
        }
        BackendRoute::Google
            if !normalize_google_model_id(&connection.model_id).starts_with("gemini-") =>
        {
            execute_google_imagen(&base_url, connection, request, fetch_fn, signal).await
        }
        _ => {
            let model = build_aimux_image_model(route, &base_url, connection, fetch_fn)?;
            let options = build_call_options(connection, request, route, signal)?;
            let result = generate_image(model.as_ref(), options)
                .await
                .map_err(|error| error.to_string())?;
            decode_aimux_result(result)
        }
    }
}

fn normalize_google_model_id(model_id: &str) -> String {
    model_id
        .rsplit('/')
        .next()
        .unwrap_or(model_id)
        .to_ascii_lowercase()
}

fn build_aimux_image_model(
    route: BackendRoute,
    base_url: &str,
    connection: &ImageConnection,
    fetch_fn: FetchFunction,
) -> Result<Arc<dyn ImageModel>, String> {
    let base = base_url.trim_end_matches('/').to_owned();
    let non_empty_base = (!base.is_empty()).then_some(base);
    let token = connection.bearer.clone().unwrap_or_default();
    let model_id = connection.model_id.as_str();
    match route {
        BackendRoute::OpenAI => {
            let provider = create_openai(OpenAIProviderSettings {
                base_url: non_empty_base,
                api_key: Some(String::new()),
                headers: Some(no_credential("authorization")),
                fetch: Some(fetch_fn),
                ..OpenAIProviderSettings::default()
            })
            .map_err(|e| e.to_string())?;
            Ok(Arc::new(provider.image(model_id)))
        }
        BackendRoute::Google => {
            let provider = create_google(GoogleProviderSettings {
                base_url: non_empty_base,
                api_key: Some(String::new()),
                headers: Some(no_credential("x-goog-api-key")),
                fetch: Some(fetch_fn),
                ..GoogleProviderSettings::default()
            })
            .map_err(|e| e.to_string())?;
            let normalized = normalize_google_model_id(model_id);
            Ok(Arc::new(provider.image(normalized.as_str())))
        }
        BackendRoute::Bedrock => {
            let bedrock = connection
                .bedrock
                .as_ref()
                .ok_or_else(|| "Amazon Bedrock connection details are missing".to_owned())?;
            let (api_key, access_key_id, secret_access_key, session_token, region) =
                match &bedrock.auth {
                    BedrockAuth::Bearer(value) => (
                        Some(Resolvable::Value(value.clone())),
                        None,
                        None,
                        None,
                        None,
                    ),
                    BedrockAuth::SigV4 {
                        credentials,
                        region,
                    } => (
                        Some(Resolvable::Value(String::new())),
                        Some(credentials.access_key_id.clone()),
                        Some(credentials.secret_access_key.clone()),
                        credentials.session_token.clone(),
                        Some(region.clone()),
                    ),
                };
            let provider = create_amazon_bedrock(AmazonBedrockProviderSettings {
                region,
                api_key,
                access_key_id,
                secret_access_key,
                session_token,
                base_url: non_empty_base,
                fetch: Some(fetch_fn),
                ..AmazonBedrockProviderSettings::default()
            })
            .map_err(|e| e.to_string())?;
            Ok(Arc::new(provider.image(model_id)))
        }
        BackendRoute::BlackForestLabs => {
            let provider = create_black_forest_labs(BlackForestLabsProviderSettings {
                base_url: non_empty_base,
                api_key: Some(Resolvable::Value(String::new())),
                headers: Some(no_credential("x-key")),
                fetch: Some(fetch_fn),
                ..BlackForestLabsProviderSettings::default()
            })
            .map_err(|e| e.to_string())?;
            Ok(Arc::new(provider.image(model_id)))
        }
        BackendRoute::Fal => {
            // FalImageModel uses synchronous endpoints on `fal.run`, whereas the
            // bundled catalog default URL is `https://queue.fal.run` for async
            // video/audio models. Rewrite `queue.fal.run` -> `fal.run` so image
            // requests do not hit the async queue envelope and fail with no images.
            let fal_base = non_empty_base.map(|base| {
                if let Ok(mut parsed) = url::Url::parse(&base)
                    && parsed
                        .host_str()
                        .is_some_and(|h| h.eq_ignore_ascii_case("queue.fal.run"))
                    && parsed.set_host(Some("fal.run")).is_ok()
                {
                    parsed.as_str().trim_end_matches('/').to_owned()
                } else {
                    base
                }
            });
            let provider = create_fal(FalProviderSettings {
                base_url: fal_base,
                api_key: Some(Resolvable::Value(token)),
                headers: Some(no_credential("authorization")),
                fetch: Some(fetch_fn),
                ..FalProviderSettings::default()
            })
            .map_err(|e| e.to_string())?;
            Ok(Arc::new(provider.image(model_id)))
        }
        BackendRoute::Replicate => {
            let provider = create_replicate(ReplicateProviderSettings {
                base_url: non_empty_base,
                api_key: Some(Resolvable::Value(token)),
                headers: Some(no_credential("authorization")),
                fetch: Some(fetch_fn),
                ..ReplicateProviderSettings::default()
            })
            .map_err(|e| e.to_string())?;
            Ok(Arc::new(provider.image(model_id)))
        }
        BackendRoute::Stability => {
            // StabilityImageModel appends `/v2beta/stable-image/generate/...`
            // itself; strip a trailing `/v2beta` from catalog/user base URLs.
            let stability_base = non_empty_base.map(|base| {
                base.strip_suffix("/v2beta")
                    .unwrap_or(&base)
                    .trim_end_matches('/')
                    .to_owned()
            });
            let provider = create_stability(StabilityProviderSettings {
                base_url: stability_base,
                api_key: Some(Resolvable::Value(token)),
                headers: Some(no_credential("authorization")),
                fetch: Some(fetch_fn),
                ..StabilityProviderSettings::default()
            })
            .map_err(|e| e.to_string())?;
            Ok(Arc::new(provider.image(model_id)))
        }
        BackendRoute::Recraft => {
            // RecraftImageModel appends `/images/generations` and expects `/v1`
            // in the base URL, whereas the bundled catalog sets the bare origin.
            let recraft_base = non_empty_base.map(|base| {
                if let Ok(parsed) = url::Url::parse(&base)
                    && (parsed.path().is_empty() || parsed.path() == "/")
                {
                    format!("{base}/v1")
                } else {
                    base
                }
            });
            let provider = create_recraft(RecraftProviderSettings {
                base_url: recraft_base,
                api_key: Some(Resolvable::Value(token)),
                headers: Some(no_credential("authorization")),
                fetch: Some(fetch_fn),
                ..RecraftProviderSettings::default()
            })
            .map_err(|e| e.to_string())?;
            Ok(Arc::new(provider.image(model_id)))
        }
        BackendRoute::Luma => {
            let provider = create_luma(LumaProviderSettings {
                base_url: non_empty_base,
                api_key: Some(Resolvable::Value(token)),
                headers: Some(no_credential("authorization")),
                fetch: Some(fetch_fn),
                ..LumaProviderSettings::default()
            })
            .map_err(|e| e.to_string())?;
            Ok(Arc::new(provider.image(model_id)))
        }
        BackendRoute::OpenRouter | BackendRoute::OpenAICompatible => {
            unreachable!("handled directly")
        }
    }
}

async fn race_abort<T>(
    signal: &AbortSignal,
    fut: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    if signal.is_aborted() {
        return Err("Image request was cancelled".into());
    }
    tokio::select! {
        biased;
        () = signal.cancelled() => Err("Image request was cancelled".into()),
        result = fut => result,
    }
}

async fn read_response_bytes(
    response: aimux_provider_utils::FetchResponse,
    limit: usize,
    signal: &AbortSignal,
) -> Result<(http::StatusCode, Vec<u8>), String> {
    race_abort(signal, async move {
        let status = response.status();
        let mut stream = response.bytes_stream();
        let mut out = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| format!("Failed reading image response: {e}"))?;
            if out.len().saturating_add(chunk.len()) > limit {
                return Err(format!(
                    "Image response exceeded safety size limit ({limit} bytes)"
                ));
            }
            out.extend_from_slice(&chunk);
        }
        Ok((status, out))
    })
    .await
}

fn build_http_headers_for_route(
    connection: &ImageConnection,
    route: BackendRoute,
    content_type: Option<&str>,
) -> Result<http::HeaderMap, String> {
    let mut map = http::HeaderMap::new();
    for (name, value) in build_headers_for_route(connection, route) {
        if let (Ok(k), Ok(v)) = (
            http::header::HeaderName::from_bytes(name.as_bytes()),
            http::header::HeaderValue::from_str(&value),
        ) {
            map.insert(k, v);
        }
    }
    if let Some(ct) = content_type {
        let value = http::header::HeaderValue::from_str(ct)
            .map_err(|e| format!("Invalid Content-Type header: {e}"))?;
        map.insert(http::header::CONTENT_TYPE, value);
    }
    Ok(map)
}

fn build_http_headers(
    connection: &ImageConnection,
    content_type: Option<&str>,
) -> Result<http::HeaderMap, String> {
    build_http_headers_for_route(connection, BackendRoute::OpenAICompatible, content_type)
}

fn has_ambient_proxy_for(url: &url::Url) -> bool {
    let env_non_empty = |keys: &[&str]| {
        keys.iter().any(|key| {
            std::env::var(key)
                .ok()
                .is_some_and(|val| !val.trim().is_empty())
        })
    };
    let configured = match url.scheme() {
        "https" => env_non_empty(&["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]),
        "http" => env_non_empty(&["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]),
        _ => false,
    };
    if !configured {
        return false;
    }
    let Some(host) = url.host_str() else {
        return true;
    };
    let host_lower = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let url_port = url.port_or_known_default();
    for key in ["NO_PROXY", "no_proxy"] {
        if let Ok(no_proxy) = std::env::var(key) {
            for raw in no_proxy.split(',') {
                let entry = raw.trim().to_ascii_lowercase();
                if entry.is_empty() {
                    continue;
                }
                if entry == "*" {
                    return false;
                }
                let (entry_host, entry_port) = if let Some(rest) = entry.strip_prefix('[') {
                    let Some((ipv6, after)) = rest.split_once(']') else {
                        continue;
                    };
                    let port = match after.strip_prefix(':') {
                        Some(p) => match p.parse::<u16>() {
                            Ok(port) => Some(port),
                            Err(_) => continue,
                        },
                        None if after.is_empty() => None,
                        None => continue,
                    };
                    (ipv6, port)
                } else if entry.matches(':').count() == 1 {
                    let (h, p) = entry.split_once(':').unwrap();
                    match p.parse::<u16>() {
                        Ok(port) => (h, Some(port)),
                        Err(_) => continue,
                    }
                } else {
                    (entry.as_str(), None)
                };
                if let Some(port) = entry_port
                    && url_port != Some(port)
                {
                    continue;
                }
                let bare = entry_host.trim_start_matches('.').trim_end_matches('.');
                if bare.is_empty() {
                    continue;
                }
                if host_lower == bare || host_lower.ends_with(&format!(".{bare}")) {
                    return false;
                }
            }
        }
    }
    true
}

fn is_benchmark_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a == 198 && (b == 18 || b == 19)
        }
        std::net::IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .is_some_and(|v4| is_benchmark_ip(std::net::IpAddr::V4(v4))),
    }
}

async fn validate_download_url(
    url: &url::Url,
    trusted_origin: Option<&str>,
    has_proxy: bool,
) -> Result<Vec<std::net::IpAddr>, String> {
    if !matches!(url.scheme(), "https" | "http") {
        return Err(format!("Unsupported image URL scheme: {}", url.scheme()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Image URL must not include userinfo credentials".into());
    }
    if trusted_origin
        .is_some_and(|origin| aimux_core::download_guard::same_origin(url.as_str(), origin))
    {
        return Ok(Vec::new());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "Image URL is missing a host".to_owned())?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
        || host == "metadata.google.internal"
        || host == "metadata.goog"
        || host == "instance-data"
    {
        return Err(format!("Refusing to download image from restricted host {host:?}"));
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        if !aimux_core::download_guard::is_public_download_address(ip) {
            return Err(format!("Refusing to download image from private address {ip}"));
        }
        return Ok(if has_proxy { Vec::new() } else { vec![ip] });
    }
    let port = url.port_or_known_default().unwrap_or(443);
    match tokio::net::lookup_host((host.as_str(), port)).await {
        Ok(iter) => {
            let addrs: Vec<std::net::IpAddr> = iter.map(|addr| addr.ip()).collect();
            if addrs.is_empty() {
                if has_proxy {
                    return Ok(Vec::new());
                }
                return Err(format!("Image host {host:?} did not resolve to any address"));
            }
            if addrs.iter().all(|ip| is_benchmark_ip(*ip)) {
                // Fake-IP DNS proxies (e.g. Clash/Mihomo/Surge TUN or proxy)
                // synthesize 198.18.0.0/15 locally: defer to the proxy when one
                // is configured, or pin directly to the TUN Fake-IP otherwise.
                return Ok(if has_proxy { Vec::new() } else { addrs });
            }
            if let Some(bad) = addrs
                .iter()
                .find(|ip| !aimux_core::download_guard::is_public_download_address(**ip))
            {
                return Err(format!(
                    "Refusing to download image from non-public address {bad}"
                ));
            }
            Ok(if has_proxy { Vec::new() } else { addrs })
        }
        Err(_) if has_proxy => Ok(Vec::new()),
        Err(error) => Err(format!("Failed to resolve image host {host:?}: {error}")),
    }
}

/// Downloads a provider-returned image URL using an unauthenticated GET request
/// without appending provider base-URL query parameters, following bounded
/// redirects while guarding against SSRF (with DNS pinning for public hosts
/// and same-origin exemption for the configured provider `trusted_origin`).
async fn download_image_url(
    url_str: &str,
    trusted_origin: Option<&str>,
    transport: &ReqwestFetch,
    network: &ModelNetwork,
    signal: aimux_core::AbortSignal,
) -> Result<Vec<u8>, String> {
    if let Some(rest) = url_str.trim().strip_prefix("data:")
        && let Some((_, payload)) = rest.split_once(";base64,")
    {
        return convert_base64_to_uint8_array(payload)
            .map_err(|_| "Invalid base64 data URL returned by provider".to_owned());
    }
    let mut current_url =
        url::Url::parse(url_str).map_err(|e| format!("Invalid image URL from provider: {e}"))?;
    let mut hop_trusted = trusted_origin.filter(|origin| !origin.trim().is_empty());
    let explicit_proxy = network
        .proxy
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let timeout = network.timeout_ms.map(std::time::Duration::from_millis);
    let mut followed = 0usize;
    loop {
        let has_proxy = explicit_proxy || has_ambient_proxy_for(&current_url);
        let validated_ips =
            race_abort(&signal, validate_download_url(&current_url, hop_trusted, has_proxy))
                .await?;
        let mut req = FetchRequest::new(http::Method::GET, current_url.clone());
        req.signal = Some(signal.clone());
        req.timeout = timeout;
        req.credentials = aimux_provider_utils::RequestCredentials::Omit;
        let response = race_abort(&signal, async {
            if validated_ips.is_empty() {
                transport.fetch(req).await
            } else {
                PinnedFetch::new(validated_ips, transport.proxy().clone())
                    .fetch(req)
                    .await
            }
            .map_err(|e| format!("Failed to download generated image: {e}"))
        })
        .await?;
        if matches!(response.status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            let Some(location) = response
                .headers()
                .get(http::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Err(format!(
                    "Image download redirect (HTTP {}) missing Location header",
                    response.status
                ));
            };
            if followed >= MAX_IMAGE_DOWNLOAD_REDIRECTS {
                return Err("Image download exceeded redirect limit".into());
            }
            let next_url = current_url
                .join(location)
                .map_err(|e| format!("Invalid redirect URL during image download: {e}"))?;
            drop(response);
            hop_trusted =
                aimux_core::download_guard::hop_trusted_origin(hop_trusted, current_url.as_str());
            current_url = next_url;
            followed += 1;
            continue;
        }
        let (status, bytes) = read_response_bytes(response, MAX_DOWNLOAD_BYTES, &signal).await?;
        if !status.is_success() {
            return Err(format!("Image download failed with HTTP {status}"));
        }
        if bytes.is_empty() {
            return Err("Downloaded image was empty".into());
        }
        return Ok(bytes);
    }
}

/// OpenAI-compatible image execution supporting BOTH `b64_json` and `url` responses,
/// plus automatic fallback when a provider rejects `response_format`.
async fn execute_openai_compatible(
    base_url: &str,
    connection: &ImageConnection,
    request: &ImageExecutionRequest,
    fetch_fn: FetchFunction,
    download_transport: &ReqwestFetch,
    network: &ModelNetwork,
    signal: aimux_core::AbortSignal,
) -> Result<ImageExecutionResult, String> {
    let base = base_url.trim_end_matches('/');
    if base.is_empty() {
        return Err("Provider base URL is missing".into());
    }
    let prompt = effective_prompt(request)
        .ok_or_else(|| "A non-empty prompt is required for this image model".to_owned())?;
    let n = request.n.clamp(1, 4);

    let (status, body) = match &request.operation {
        ImageExecutionOperation::Generate => {
            let endpoint = format!("{base}/images/generations");
            let url = url::Url::parse(&endpoint)
                .map_err(|e| format!("Invalid provider URL {endpoint}: {e}"))?;
            let mut payload = serde_json::Map::new();
            payload.insert("model".into(), serde_json::json!(connection.model_id));
            payload.insert("prompt".into(), serde_json::json!(prompt));
            payload.insert("n".into(), serde_json::json!(n));
            if let Some(size) = request.size.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                payload.insert("size".into(), serde_json::json!(size));
            }
            payload.insert("response_format".into(), serde_json::json!("b64_json"));

            let first = post_json(&url, connection, &serde_json::Value::Object(payload.clone()), &fetch_fn, signal.clone()).await?;
            if first.0 == http::StatusCode::BAD_REQUEST {
                let text = String::from_utf8_lossy(&first.1);
                if text.to_ascii_lowercase().contains("response_format") {
                    payload.remove("response_format");
                    post_json(&url, connection, &serde_json::Value::Object(payload), &fetch_fn, signal.clone()).await?
                } else {
                    first
                }
            } else {
                first
            }
        }
        ImageExecutionOperation::Edit { files, mask } => {
            let endpoint = format!("{base}/images/edits");
            post_multipart_edit(
                &endpoint,
                connection,
                &prompt,
                n,
                request.size.as_deref(),
                files,
                mask.as_ref(),
                &fetch_fn,
                signal.clone(),
            )
            .await?
        }
        ImageExecutionOperation::Enhance { file, .. } => {
            let endpoint = format!("{base}/images/edits");
            post_multipart_edit(
                &endpoint,
                connection,
                &prompt,
                n,
                request.size.as_deref(),
                std::slice::from_ref(file),
                None,
                &fetch_fn,
                signal.clone(),
            )
            .await?
        }
    };

    if !status.is_success() {
        let preview = String::from_utf8_lossy(&body);
        let snippet: String = preview.chars().take(400).collect();
        return Err(format!("Image API returned HTTP {status}: {snippet}"));
    }

    let parsed: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| format!("Invalid JSON from image API: {e}"))?;
    let items = parsed
        .get("data")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "Image API response missing `data` array".to_owned())?;

    let mut images = Vec::with_capacity(items.len());
    for item in items {
        let revised_prompt = item
            .get("revised_prompt")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let bytes = if let Some(b64) = item.get("b64_json").and_then(serde_json::Value::as_str) {
            convert_base64_to_uint8_array(strip_data_url_prefix(b64))
                .map_err(|_| "Invalid base64 image in `b64_json`".to_owned())?
        } else if let Some(url) = item.get("url").and_then(serde_json::Value::as_str) {
            download_image_url(url, Some(base), download_transport, network, signal.clone()).await?
        } else {
            continue;
        };
        let media_type = sniff_image_media_type(&bytes).to_owned();
        images.push(GeneratedImage {
            bytes,
            media_type,
            revised_prompt,
        });
    }
    if images.is_empty() {
        return Err("Image API returned no image payloads".into());
    }
    Ok(ImageExecutionResult {
        images,
        warnings: Vec::new(),
    })
}

async fn post_json(
    url: &url::Url,
    connection: &ImageConnection,
    payload: &serde_json::Value,
    fetch_fn: &FetchFunction,
    signal: aimux_core::AbortSignal,
) -> Result<(http::StatusCode, Vec<u8>), String> {
    let mut req = FetchRequest::new(http::Method::POST, url.clone());
    req.headers = build_http_headers(connection, Some("application/json"))?;
    req.body = serde_json::to_vec(payload)
        .map_err(|e| format!("Failed encoding JSON body: {e}"))?
        .into();
    req.signal = Some(signal.clone());
    let response = race_abort(&signal, async {
        fetch_fn
            .fetch(req)
            .await
            .map_err(|e| format!("Image API request failed: {e}"))
    })
    .await?;
    read_response_bytes(response, MAX_DOWNLOAD_BYTES, &signal).await
}

#[allow(clippy::too_many_arguments)]
async fn post_multipart_edit(
    endpoint: &str,
    connection: &ImageConnection,
    prompt: &str,
    n: u32,
    size: Option<&str>,
    files: &[ImageInputFile],
    mask: Option<&ImageInputFile>,
    fetch_fn: &FetchFunction,
    signal: aimux_core::AbortSignal,
) -> Result<(http::StatusCode, Vec<u8>), String> {
    if files.is_empty() {
        return Err("Image editing requires at least one source image".into());
    }
    let url = url::Url::parse(endpoint).map_err(|e| format!("Invalid provider URL {endpoint}: {e}"))?;
    let mut form = MultipartForm::new();
    form.text("model", &connection.model_id)
        .map_err(|e| e.to_string())?;
    form.text("prompt", prompt).map_err(|e| e.to_string())?;
    form.text("n", &n.to_string()).map_err(|e| e.to_string())?;
    if let Some(size) = size.map(str::trim).filter(|s| !s.is_empty()) {
        form.text("size", size).map_err(|e| e.to_string())?;
    }
    let field_name = if files.len() > 1 { "image[]" } else { "image" };
    for (idx, file) in files.iter().enumerate() {
        let ext = media_type_to_extension(&file.media_type);
        let filename = format!("image-{idx}.{ext}");
        form.file(field_name, &filename, &file.media_type, &file.bytes)
            .map_err(|e| e.to_string())?;
    }
    if let Some(mask) = mask {
        let ext = media_type_to_extension(&mask.media_type);
        form.file("mask", &format!("mask.{ext}"), &mask.media_type, &mask.bytes)
            .map_err(|e| e.to_string())?;
    }
    let (bytes, content_type) = form.finish();
    let mut req = FetchRequest::new(http::Method::POST, url);
    req.headers = build_http_headers(connection, Some(&content_type))?;
    req.body = bytes.into();
    req.signal = Some(signal.clone());
    let response = race_abort(&signal, async {
        fetch_fn
            .fetch(req)
            .await
            .map_err(|e| format!("Image edit API request failed: {e}"))
    })
    .await?;
    read_response_bytes(response, MAX_DOWNLOAD_BYTES, &signal).await
}

/// OpenRouter image generation/editing via `POST /chat/completions` with `modalities: ["image", "text"]`.
async fn execute_openrouter(
    base_url: &str,
    connection: &ImageConnection,
    request: &ImageExecutionRequest,
    fetch_fn: FetchFunction,
    download_transport: &ReqwestFetch,
    network: &ModelNetwork,
    signal: aimux_core::AbortSignal,
) -> Result<ImageExecutionResult, String> {
    let base = base_url.trim_end_matches('/');
    let endpoint = if base.is_empty() {
        "https://openrouter.ai/api/v1/chat/completions".to_owned()
    } else {
        format!("{base}/chat/completions")
    };
    let url = url::Url::parse(&endpoint).map_err(|e| format!("Invalid OpenRouter URL: {e}"))?;
    let prompt = effective_prompt(request)
        .ok_or_else(|| "A prompt is required for OpenRouter image models".to_owned())?;

    let mut content_parts = Vec::new();
    match &request.operation {
        ImageExecutionOperation::Generate => {}
        ImageExecutionOperation::Edit { files, mask } => {
            if mask.is_some() {
                return Err("OpenRouter image models do not support mask uploads directly".into());
            }
            for file in files {
                let data_url = format!(
                    "data:{};base64,{}",
                    file.media_type,
                    convert_uint8_array_to_base64(&file.bytes)
                );
                content_parts.push(serde_json::json!({
                    "type": "image_url",
                    "image_url": { "url": data_url }
                }));
            }
        }
        ImageExecutionOperation::Enhance { file, .. } => {
            let data_url = format!(
                "data:{};base64,{}",
                file.media_type,
                convert_uint8_array_to_base64(&file.bytes)
            );
            content_parts.push(serde_json::json!({
                "type": "image_url",
                "image_url": { "url": data_url }
            }));
        }
    }
    content_parts.push(serde_json::json!({ "type": "text", "text": prompt }));

    let mut payload = serde_json::json!({
        "model": connection.model_id,
        "modalities": ["image", "text"],
        "messages": [{ "role": "user", "content": content_parts }],
    });
    if let Some(ratio) = request
        .aspect_ratio
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        payload["image_config"] = serde_json::json!({ "aspect_ratio": ratio });
    }

    let (status, body) = post_json(&url, connection, &payload, &fetch_fn, signal.clone()).await?;
    if !status.is_success() {
        let snippet: String = String::from_utf8_lossy(&body).chars().take(400).collect();
        return Err(format!("OpenRouter image API returned HTTP {status}: {snippet}"));
    }

    let parsed: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| format!("Invalid JSON from OpenRouter image API: {e}"))?;
    let mut images = Vec::new();
    if let Some(choices) = parsed.get("choices").and_then(serde_json::Value::as_array) {
        for choice in choices {
            let message = choice.get("message");
            let text_note = message
                .and_then(|m| m.get("content"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(list) = message
                .and_then(|m| m.get("images"))
                .and_then(serde_json::Value::as_array)
            {
                for item in list {
                    let img_url = item
                        .get("image_url")
                        .and_then(|u| u.get("url"))
                        .and_then(serde_json::Value::as_str)
                        .or_else(|| item.get("url").and_then(serde_json::Value::as_str));
                    if let Some(img_url) = img_url {
                        let bytes = download_image_url(
                            img_url,
                            Some(endpoint.as_str()),
                            download_transport,
                            network,
                            signal.clone(),
                        )
                        .await?;
                        let media_type = sniff_image_media_type(&bytes).to_owned();
                        images.push(GeneratedImage {
                            bytes,
                            media_type,
                            revised_prompt: text_note.clone(),
                        });
                    }
                }
            }
            if let Some(parts) = message
                .and_then(|m| m.get("content"))
                .and_then(serde_json::Value::as_array)
            {
                for part in parts {
                    if let Some(img_url) = part
                        .get("image_url")
                        .and_then(|u| u.get("url"))
                        .and_then(serde_json::Value::as_str)
                    {
                        let bytes = download_image_url(
                            img_url,
                            Some(endpoint.as_str()),
                            download_transport,
                            network,
                            signal.clone(),
                        )
                        .await?;
                        let media_type = sniff_image_media_type(&bytes).to_owned();
                        images.push(GeneratedImage {
                            bytes,
                            media_type,
                            revised_prompt: None,
                        });
                    }
                }
            }
        }
    }
    if images.is_empty() {
        return Err("OpenRouter returned no images in the response".into());
    }
    Ok(ImageExecutionResult {
        images,
        warnings: Vec::new(),
    })
}

async fn execute_google_imagen(
    base_url: &str,
    connection: &ImageConnection,
    request: &ImageExecutionRequest,
    fetch_fn: FetchFunction,
    signal: aimux_core::AbortSignal,
) -> Result<ImageExecutionResult, String> {
    if !matches!(request.operation, ImageExecutionOperation::Generate) {
        return Err(format!(
            "Google Imagen model {} supports image generation only; use a Gemini image model (e.g. gemini-2.5-flash-image) for editing or enhancement.",
            connection.model_id
        ));
    }
    let prompt = effective_prompt(request)
        .ok_or_else(|| "Image generation requires a non-empty prompt".to_owned())?;
    let base = if base_url.trim().is_empty() {
        "https://generativelanguage.googleapis.com/v1beta"
    } else {
        base_url.trim_end_matches('/')
    };
    let model_path = normalize_google_model_id(&connection.model_id);
    let url = format!("{base}/models/{model_path}:predict");

    let mut parameters = serde_json::Map::new();
    parameters.insert(
        "sampleCount".into(),
        serde_json::Value::Number(request.n.clamp(1, 4).into()),
    );
    if let Some(ratio) = request
        .aspect_ratio
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parameters.insert(
            "aspectRatio".into(),
            serde_json::Value::String(ratio.to_owned()),
        );
    }
    let payload = serde_json::json!({
        "instances": [{ "prompt": prompt }],
        "parameters": serde_json::Value::Object(parameters),
    });

    let headers = build_http_headers_for_route(
        connection,
        BackendRoute::Google,
        Some("application/json"),
    )?;
    let body_bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    let parsed_url = url::Url::parse(&url).map_err(|e| format!("Invalid URL {url}: {e}"))?;
    let mut req = FetchRequest::new(http::Method::POST, parsed_url);
    req.headers = headers;
    req.body = body_bytes.into();
    req.signal = Some(signal.clone());
    let resp = race_abort(&signal, async {
        fetch_fn
            .fetch(req)
            .await
            .map_err(|e| format!("Google Imagen request failed: {e}"))
    })
    .await?;
    let (status, body) = read_response_bytes(resp, MAX_DOWNLOAD_BYTES, &signal).await?;
    if !status.is_success() {
        let snippet: String = String::from_utf8_lossy(&body).chars().take(400).collect();
        return Err(format!("Google Imagen API returned HTTP {status}: {snippet}"));
    }
    let parsed: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| format!("Invalid JSON from Google Imagen API: {e}"))?;
    let mut images = Vec::new();
    if let Some(predictions) = parsed
        .get("predictions")
        .and_then(serde_json::Value::as_array)
    {
        for item in predictions {
            if let Some(b64) = item
                .get("bytesBase64Encoded")
                .and_then(serde_json::Value::as_str)
            {
                let bytes = convert_base64_to_uint8_array(b64)
                    .map_err(|e| format!("Invalid base64 image from Google Imagen: {e}"))?;
                let media_type = item
                    .get("mimeType")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| sniff_image_media_type(&bytes).to_owned());
                images.push(GeneratedImage {
                    bytes,
                    media_type,
                    revised_prompt: None,
                });
            }
        }
    }
    if images.is_empty() {
        return Err("Google Imagen returned no images in the response".into());
    }
    Ok(ImageExecutionResult {
        images,
        warnings: Vec::new(),
    })
}
