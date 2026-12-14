//! Axum `0.8.9` HTTP & WebSocket routes (`/{id}` syntax only) and embedded Mobile PWA assets.

use std::collections::HashMap;
use std::path::{Component, Path as StdPath, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{
    DefaultBodyLimit, FromRequestParts, Multipart, Path, Query, Request, State, WebSocketUpgrade,
};
use axum::http::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, COOKIE, HOST, ORIGIN,
    REFERRER_POLICY, SET_COOKIE, USER_AGENT,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rust_embed::Embed;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

use crate::ws::{handle_ws_connection, AudioHealthSnapshot, ServerState};

/// Cookie name issued on successful `POST /api/pair/verify`.
pub const SESSION_COOKIE_NAME: &str = "klipdeck_session";

/// Strict offline CSP header enforced on embedded Mobile PWA responses (PR1).
pub const MOBILE_PWA_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self' ws: wss:; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'";

/// Allowed audio upload extensions (lowercase, without leading dot).
pub const ALLOWED_AUDIO_EXTENSIONS: &[&str] = &["mp3", "wav", "ogg", "flac", "opus", "m4a"];

/// Embedded production bundle from `apps/mobile-pwa/dist`.
/// `allow_missing = true` ensures debug/test builds compile cleanly even if `dist` hasn't been built.
#[derive(Embed)]
#[folder = "../../apps/mobile-pwa/dist"]
#[allow_missing = true]
struct MobilePwaAssets;

#[derive(Debug, Serialize)]
pub struct ErrorResponse {
    pub error: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub port: u16,
    pub active_clients: usize,
    pub vpn_detected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vpn_warning: Option<String>,
    pub audio: AudioHealthSnapshot,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MinimalHealthResponse {
    pub status: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PairVerifyRequest {
    pub token: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PairVerifyResponse {
    pub verified: bool,
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UploadResponse {
    pub filename: String,
    pub stored_name: String,
    pub bytes: usize,
    pub extension: String,
}

#[derive(Debug, Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

/// Extractor enforcing constant-time per-device or pairing token authentication BEFORE
/// running subsequent extractors (including `WebSocketUpgrade` and `Multipart`).
struct RequireAllowedOrigin;

impl FromRequestParts<Arc<ServerState>> for RequireAllowedOrigin {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        if let Some(origin_val) = parts.headers.get(ORIGIN).and_then(|v| v.to_str().ok()) {
            let Some(origin_host) = extract_origin_host_only(origin_val) else {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(ErrorResponse {
                        error: "invalid WebSocket Origin header".to_string(),
                    }),
                )
                    .into_response());
            };
            if !state.is_allowed_host(&origin_host) {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(ErrorResponse {
                        error: "cross-origin WebSocket rejected".to_string(),
                    }),
                )
                    .into_response());
            }
            if let Some(req_host) = parts
                .headers
                .get(HOST)
                .and_then(|v| v.to_str().ok())
                .and_then(extract_host_only)
            {
                if origin_host != req_host {
                    return Err((
                        StatusCode::FORBIDDEN,
                        Json(ErrorResponse {
                            error: "WebSocket Origin does not match Host".to_string(),
                        }),
                    )
                        .into_response());
                }
            }
        }
        Ok(RequireAllowedOrigin)
    }
}

pub struct RequireSessionAuth {
    pub token: String,
}

impl FromRequestParts<Arc<ServerState>> for RequireSessionAuth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let candidate = extract_token_from_parts(parts);
        match candidate {
            Some(tok) if state.is_token_valid(&tok) => Ok(RequireSessionAuth { token: tok }),
            _ => Err((
                StatusCode::UNAUTHORIZED,
                Json(ErrorResponse {
                    error: "invalid or missing session token".to_string(),
                }),
            )
                .into_response()),
        }
    }
}

fn extract_host_only(raw_host: &str) -> Option<String> {
    let trimmed = raw_host.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('[') {
        let end = trimmed.find(']')?;
        return Some(trimmed[1..end].to_string());
    }
    if let Some((host, port)) = trimmed.rsplit_once(':') {
        if !host.contains(':') && port.chars().all(|c| c.is_ascii_digit()) {
            return Some(host.to_string());
        }
    }
    Some(trimmed)
}

fn extract_origin_host_only(origin: &str) -> Option<String> {
    let trimmed = origin.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?.trim();
    extract_host_only(authority)
}

async fn host_allowlist_middleware(
    State(state): State<Arc<ServerState>>,
    req: Request,
    next: Next,
) -> Response {
    if let Some(host_val) = req.headers().get(HOST).and_then(|v| v.to_str().ok()) {
        let Some(host_only) = extract_host_only(host_val) else {
            return (
                StatusCode::FORBIDDEN,
                Json(ErrorResponse {
                    error: "invalid Host header".to_string(),
                }),
            )
                .into_response();
        };
        if !state.is_allowed_host(&host_only) {
            return (
                StatusCode::FORBIDDEN,
                Json(ErrorResponse {
                    error: "Host header rejected (DNS rebinding protection)".to_string(),
                }),
            )
                .into_response();
        }
    }
    next.run(req).await
}

fn extract_token_from_parts(parts: &Parts) -> Option<String> {
    if let Some(auth_val) = parts.headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(bearer) = auth_val.strip_prefix("Bearer ").or_else(|| auth_val.strip_prefix("bearer ")) {
            let trimmed = bearer.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }

    if let Some(query) = parts.uri.query() {
        if let Ok(Query(q)) = Query::<TokenQuery>::try_from_uri(&parts.uri) {
            if let Some(tok) = q.token {
                if !tok.is_empty() {
                    return Some(tok);
                }
            }
        } else {
            for pair in query.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    if k == "token" && !v.is_empty() {
                        return Some(v.to_string());
                    }
                }
            }
        }
    }

    extract_cookie_token(&parts.headers)
}

fn extract_cookie_token(headers: &HeaderMap) -> Option<String> {
    for val in headers.get_all(COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let trimmed = pair.trim();
            if let Some((name, value)) = trimmed.split_once('=') {
                if name.trim() == SESSION_COOKIE_NAME {
                    let tok = value.trim();
                    if !tok.is_empty() {
                        return Some(tok.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Validates and sanitizes an uploaded audio filename against path traversal and disallowed extensions.
///
/// Rejects `..`, `/` or `\` separators, null bytes, leading dots, Windows drive colons,
/// control characters, and extensions outside `.mp3`, `.wav`, `.ogg`, `.flac`, `.opus`, `.m4a`.
pub fn sanitize_upload_filename(raw_name: &str) -> Result<(String, String), String> {
    if raw_name.is_empty() {
        return Err("missing upload filename".to_string());
    }
    if raw_name.contains('\0')
        || raw_name.contains('/')
        || raw_name.contains('\\')
        || raw_name.contains("..")
        || raw_name.contains(':')
    {
        return Err("filename contains forbidden path traversal or separator characters".to_string());
    }
    if raw_name.chars().any(|c| c.is_control()) {
        return Err("filename contains control characters".to_string());
    }
    if raw_name.starts_with('.') {
        return Err("hidden filenames starting with '.' are not allowed".to_string());
    }

    let path = StdPath::new(raw_name);
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => return Err("filename must be a single normal path component".to_string()),
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .ok_or_else(|| "audio file must have an allowed extension".to_string())?;

    if !ALLOWED_AUDIO_EXTENSIONS.contains(&ext.as_str()) {
        return Err(format!(
            "unsupported extension '.{ext}' (allowed: .mp3, .wav, .ogg, .flac, .opus, .m4a)"
        ));
    }

    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let safe_stem: String = raw_stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else if c.is_whitespace() {
                '_'
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches(['-', '_', '.'])
        .to_string();

    if safe_stem.is_empty() {
        return Err("filename stem is empty after sanitization".to_string());
    }

    let safe_filename = format!("{safe_stem}.{ext}");
    Ok((safe_filename, ext))
}

/// Builds the Axum `0.8.9` router using strict `/{id}` path parameters, Host allowlist,
/// and per-device cookie authentication.
pub fn build_router(state: Arc<ServerState>) -> Router {
    let upload_limit = state.max_upload_bytes.saturating_add(64 * 1024);

    let upload_route = Router::new()
        .route("/api/pads/upload", post(upload_pad_handler))
        .layer(DefaultBodyLimit::max(upload_limit));

    Router::new()
        .route("/api/health", get(health_handler))
        .route("/api/pair/verify", post(pair_verify_handler))
        .route("/api/clips/{id}/waveform", get(clip_waveform_handler))
        .route("/ws", get(ws_upgrade_handler))
        .merge(upload_route)
        .fallback(serve_spa_asset)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            host_allowlist_middleware,
        ))
        .with_state(state)
}

async fn health_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let mut candidate = None;
    if let Some(auth_val) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(bearer) = auth_val
            .strip_prefix("Bearer ")
            .or_else(|| auth_val.strip_prefix("bearer "))
        {
            let trimmed = bearer.trim();
            if !trimmed.is_empty() {
                candidate = Some(trimmed.to_string());
            }
        }
    }
    if candidate.is_none() {
        if let Some(query) = uri.query() {
            for pair in query.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    if k == "token" && !v.is_empty() {
                        candidate = Some(v.to_string());
                        break;
                    }
                }
            }
        }
    }
    if candidate.is_none() {
        candidate = extract_cookie_token(&headers);
    }

    let authed = candidate
        .as_deref()
        .is_some_and(|tok| state.is_token_valid(tok));

    if !authed {
        return (
            StatusCode::OK,
            Json(MinimalHealthResponse {
                status: "ok".to_string(),
            }),
        )
            .into_response();
    }

    let audio = state.current_audio_health();
    let vpn_detected = state
        .vpn_detected
        .load(std::sync::atomic::Ordering::Acquire);
    let vpn_warning = state.vpn_warning.read().ok().and_then(|g| g.clone());

    (
        StatusCode::OK,
        Json(HealthResponse {
            status: "ok".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            port: state.port(),
            active_clients: state.active_client_count(),
            vpn_detected,
            vpn_warning,
            audio,
        }),
    )
        .into_response()
}

fn summarize_user_agent(headers: &HeaderMap) -> String {
    let raw = headers
        .get(USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let lower = raw.to_ascii_lowercase();
    if lower.contains("android") && lower.contains("chrome") {
        "Android Chrome".to_string()
    } else if lower.contains("android") {
        "Android Device".to_string()
    } else if lower.contains("iphone") || lower.contains("ipad") {
        "iOS Safari".to_string()
    } else if lower.contains("chrome") {
        "Chrome Remote".to_string()
    } else if lower.contains("firefox") {
        "Firefox Remote".to_string()
    } else {
        "Paired Browser".to_string()
    }
}

async fn pair_verify_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    payload: Result<Json<PairVerifyRequest>, JsonRejection>,
) -> Response {
    let body_token = match payload {
        Ok(Json(req)) => req.token,
        Err(_) => None,
    };

    let candidate = body_token.or_else(|| {
        headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| {
                s.strip_prefix("Bearer ")
                    .or_else(|| s.strip_prefix("bearer "))
                    .map(|t| t.trim().to_string())
            })
    });

    let Some(token) = candidate else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(ErrorResponse {
                error: "missing pairing token".to_string(),
            }),
        )
            .into_response();
    };

    let label = summarize_user_agent(&headers);
    let Some(session) = state.exchange_pairing_token(&token, &label) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(ErrorResponse {
                error: "invalid or expired pairing token".to_string(),
            }),
        )
            .into_response();
    };

    let cookie_val = format!(
        "{SESSION_COOKIE_NAME}={}; Path=/; HttpOnly; SameSite=Strict",
        session.token
    );
    let mut response = (
        StatusCode::OK,
        Json(PairVerifyResponse {
            verified: true,
            token: session.token,
            device_id: Some(session.device_id),
        }),
    )
        .into_response();

    if let Ok(hv) = HeaderValue::from_str(&cookie_val) {
        response.headers_mut().insert(SET_COOKIE, hv);
    }
    response
}

async fn clip_waveform_handler(
    _auth: RequireSessionAuth,
    Path(id): Path<String>,
    State(state): State<Arc<ServerState>>,
) -> Response {
    let found = state
        .clip_waveforms
        .read()
        .ok()
        .and_then(|map| map.get(&id).cloned());

    match found {
        Some(snapshot) => (StatusCode::OK, Json(snapshot)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!("clip snapshot '{id}' not found"),
            }),
        )
            .into_response(),
    }
}

async fn upload_pad_handler(
    _auth: RequireSessionAuth,
    State(state): State<Arc<ServerState>>,
    mut multipart: Multipart,
) -> Response {
    let mut uploaded: Option<(String, String, Vec<u8>)> = None;

    while let Some(mut field) = match multipart.next_field().await {
        Ok(f) => f,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: format!("invalid multipart payload: {err}"),
                }),
            )
                .into_response();
        }
    } {
        let Some(raw_filename) = field.file_name().map(str::to_string) else {
            continue;
        };

        let (safe_name, ext) = match sanitize_upload_filename(&raw_filename) {
            Ok(pair) => pair,
            Err(reason) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse { error: reason }),
                )
                    .into_response();
            }
        };

        let mut buf = Vec::new();
        while let Some(chunk) = match field.chunk().await {
            Ok(c) => c,
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse {
                        error: format!("failed reading multipart stream: {err}"),
                    }),
                )
                    .into_response();
            }
        } {
            if buf.len().saturating_add(chunk.len()) > state.max_upload_bytes {
                return (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Json(ErrorResponse {
                        error: format!(
                            "uploaded file exceeds {} byte cap",
                            state.max_upload_bytes
                        ),
                    }),
                )
                    .into_response();
            }
            buf.extend_from_slice(&chunk);
        }

        if buf.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: "uploaded audio file is empty".to_string(),
                }),
            )
                .into_response();
        }

        uploaded = Some((safe_name, ext, buf));
        break;
    }

    let Some((safe_name, ext, bytes)) = uploaded else {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: "multipart request did not include a file field".to_string(),
            }),
        )
            .into_response();
    };

    if let Err(err) = tokio::fs::create_dir_all(&state.upload_dir).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: format!("failed to prepare upload directory: {err}"),
            }),
        )
            .into_response();
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let stored_name = format!("{nanos}_{safe_name}");
    let dest_path: PathBuf = state.upload_dir.join(&stored_name);

    match tokio::fs::File::create(&dest_path).await {
        Ok(mut file) => {
            if let Err(err) = file.write_all(&bytes).await {
                let _ = tokio::fs::remove_file(&dest_path).await;
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse {
                        error: format!("failed to persist uploaded audio: {err}"),
                    }),
                )
                    .into_response();
            }
        }
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("failed to create upload file: {err}"),
                }),
            )
                .into_response();
        }
    }

    (
        StatusCode::CREATED,
        Json(UploadResponse {
            filename: safe_name,
            stored_name,
            bytes: bytes.len(),
            extension: ext,
        }),
    )
        .into_response()
}

async fn ws_upgrade_handler(
    auth: RequireSessionAuth,
    _origin: RequireAllowedOrigin,
    ws: WebSocketUpgrade,
    State(state): State<Arc<ServerState>>,
) -> Response {

    let tok = auth.token;
    ws.on_upgrade(move |socket| handle_ws_connection(socket, state, Some(tok)))
}

async fn serve_spa_asset(uri: Uri) -> Response {
    let raw_path = uri.path().trim_start_matches('/');

    // Never shadow API or WebSocket paths with SPA index.html fallback.
    if raw_path == "api" || raw_path.starts_with("api/") || raw_path == "ws" {
        return (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: "endpoint not found".to_string(),
            }),
        )
            .into_response();
    }

    let requested = if raw_path.is_empty() {
        "index.html"
    } else {
        raw_path
    };

    // Guard against encoded/literal traversal in asset lookups.
    if requested.contains("..") || requested.contains('\\') {
        return (StatusCode::BAD_REQUEST, "invalid asset path").into_response();
    }

    if let Some(asset) = MobilePwaAssets::get(requested) {
        return build_asset_response(requested, asset.data.into_owned());
    }

    // SPA fallback to `index.html` for client-side routes (ignoring missing files with extensions).
    let has_extension = StdPath::new(requested).extension().is_some();
    if !has_extension {
        if let Some(index) = MobilePwaAssets::get("index.html") {
            return build_asset_response("index.html", index.data.into_owned());
        }
    }

    if MobilePwaAssets::get("index.html").is_none() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(CONTENT_TYPE, "text/html; charset=utf-8")],
            "<!doctype html><html><body><h1>KlipDeck Mobile PWA</h1><p>Build apps/mobile-pwa to populate dist assets.</p></body></html>",
        )
            .into_response();
    }

    (StatusCode::NOT_FOUND, "asset not found").into_response()
}

fn apply_security_headers(resp: &mut Response) {
    resp.headers_mut().insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(MOBILE_PWA_CSP),
    );
    resp.headers_mut().insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    resp.headers_mut()
        .insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
}

fn build_asset_response(path: &str, data: Vec<u8>) -> Response {
    let mime = mime_type_for_path(path);
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };

    let mut resp = Response::new(Body::from(data));
    *resp.status_mut() = StatusCode::OK;
    if let Ok(ct) = HeaderValue::from_str(mime) {
        resp.headers_mut().insert(CONTENT_TYPE, ct);
    }
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(cache));
    apply_security_headers(&mut resp);
    resp
}

/// Deterministic MIME type lookup for embedded Mobile PWA assets.
pub fn mime_type_for_path(path: &str) -> &'static str {
    let ext = StdPath::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());

    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("webmanifest") => "application/manifest+json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Helper to build default clip waveform map for initial state.
pub fn empty_clip_map() -> HashMap<String, crate::ws::ClipWaveformSnapshot> {
    HashMap::new()
}
