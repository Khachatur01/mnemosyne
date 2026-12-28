//! Optional web UI for the memory service.
//!
//! Serves a static single-page app and passes its `/api/v1/*` calls through
//! to `mnemosyne-server`, so the browser talks to one origin and the server needs
//! no CORS. It keeps no state and holds no secrets: the user's bearer token
//! travels with each request, and `mnemosyne-server` makes every access decision.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::map_response;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use serde_json::json;

const INDEX_HTML: &str = include_str!("../assets/index.html");
const APP_JS: &str = include_str!("../assets/app.js");
const CORE_JS: &str = include_str!("../assets/core.js");
const TODAY_JS: &str = include_str!("../assets/views/today.js");
const ASK_JS: &str = include_str!("../assets/views/ask.js");
const KNOWLEDGE_JS: &str = include_str!("../assets/views/knowledge.js");
const GRAPH_JS: &str = include_str!("../assets/views/graph.js");
const TABLES_JS: &str = include_str!("../assets/views/tables.js");
const JOBS_JS: &str = include_str!("../assets/views/jobs.js");
const EXPORT_JS: &str = include_str!("../assets/views/export.js");
const SETTINGS_JS: &str = include_str!("../assets/views/settings.js");
const STYLE_CSS: &str = include_str!("../assets/style.css");
const ICON_SVG: &str = include_str!("../assets/icon.svg");

/// Scripts and styles come only from this origin; nothing may frame the page.
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; \
     style-src 'self'; img-src 'self' blob:; connect-src 'self'; form-action 'none'; \
     frame-ancestors 'none'; base-uri 'none'";

/// Request headers passed to `mnemosyne-server`; all others are dropped.
const FORWARDED_REQUEST_HEADERS: [header::HeaderName; 3] =
    [header::AUTHORIZATION, header::CONTENT_TYPE, header::ACCEPT];

#[derive(Debug, Clone)]
pub struct WebConfig {
    /// Base URL of `mnemosyne-server`, such as `http://127.0.0.1:8080`.
    pub upstream: String,
    /// How long one API call may take (ingestion waits for the model).
    pub request_timeout: Duration,
    /// Largest request body passed through.
    pub max_body_bytes: usize,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            upstream: "http://127.0.0.1:8080".to_owned(),
            request_timeout: Duration::from_secs(300),
            max_body_bytes: 26 * 1024 * 1024,
        }
    }
}

#[derive(Debug)]
pub enum WebError {
    InvalidUpstream(String),
    HttpClient(reqwest::Error),
}

impl fmt::Display for WebError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUpstream(upstream) => write!(
                formatter,
                "upstream `{upstream}` must be an http:// or https:// URL"
            ),
            Self::HttpClient(error) => write!(formatter, "cannot build the HTTP client: {error}"),
        }
    }
}

impl std::error::Error for WebError {}

struct Upstream {
    base_url: String,
    client: reqwest::Client,
    max_body_bytes: usize,
}

/// Routes: the app at `/`, its assets, `/healthz`, and `/api/...` passed
/// through to `mnemosyne-server`.
pub fn build_router(config: WebConfig) -> Result<Router, WebError> {
    let base_url = config.upstream.trim().trim_end_matches('/').to_owned();
    if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
        return Err(WebError::InvalidUpstream(config.upstream));
    }
    let client = reqwest::Client::builder()
        .timeout(config.request_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(WebError::HttpClient)?;
    let upstream = Arc::new(Upstream {
        base_url,
        client,
        max_body_bytes: config.max_body_bytes,
    });

    Ok(Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_script))
        .route("/core.js", get(core_script))
        .route("/views/today.js", get(today_script))
        .route("/views/ask.js", get(ask_script))
        .route("/views/knowledge.js", get(knowledge_script))
        .route("/views/graph.js", get(graph_script))
        .route("/views/tables.js", get(tables_script))
        .route("/views/jobs.js", get(jobs_script))
        .route("/views/export.js", get(export_script))
        .route("/views/settings.js", get(settings_script))
        .route("/style.css", get(stylesheet))
        .route("/icon.svg", get(icon))
        .route("/healthz", get(health_check))
        .route("/api/{*api_path}", any(forward))
        .layer(DefaultBodyLimit::max(config.max_body_bytes))
        .layer(map_response(add_security_headers))
        .with_state(upstream))
}

async fn index() -> Response {
    asset("text/html; charset=utf-8", INDEX_HTML)
}

async fn app_script() -> Response {
    asset("text/javascript; charset=utf-8", APP_JS)
}

async fn core_script() -> Response {
    asset("text/javascript; charset=utf-8", CORE_JS)
}

async fn today_script() -> Response {
    asset("text/javascript; charset=utf-8", TODAY_JS)
}

async fn ask_script() -> Response {
    asset("text/javascript; charset=utf-8", ASK_JS)
}

async fn knowledge_script() -> Response {
    asset("text/javascript; charset=utf-8", KNOWLEDGE_JS)
}

async fn graph_script() -> Response {
    asset("text/javascript; charset=utf-8", GRAPH_JS)
}

async fn tables_script() -> Response {
    asset("text/javascript; charset=utf-8", TABLES_JS)
}

async fn jobs_script() -> Response {
    asset("text/javascript; charset=utf-8", JOBS_JS)
}

async fn export_script() -> Response {
    asset("text/javascript; charset=utf-8", EXPORT_JS)
}

async fn settings_script() -> Response {
    asset("text/javascript; charset=utf-8", SETTINGS_JS)
}

async fn stylesheet() -> Response {
    asset("text/css; charset=utf-8", STYLE_CSS)
}

async fn icon() -> Response {
    asset("image/svg+xml", ICON_SVG)
}

async fn health_check() -> Response {
    axum::Json(json!({ "status": "ok" })).into_response()
}

fn asset(content_type: &'static str, body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

async fn add_security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

/// Whether `api_path` (after `/api`) may be passed to `mnemosyne-server`: its
/// health check or a `/v1/` path with no dot segments or backslashes, which a
/// URL parser could resolve to somewhere else.
pub fn is_forwardable(api_path: &str) -> bool {
    if api_path == "/healthz" {
        return true;
    }
    if !api_path.starts_with("/v1/") {
        return false;
    }
    let lowered = api_path.to_ascii_lowercase();
    if lowered.contains('\\') || lowered.contains("%5c") {
        return false;
    }
    !lowered.split('/').any(|segment| {
        let decoded_dots = segment.replace("%2e", ".");
        decoded_dots == "." || decoded_dots == ".."
    })
}

async fn forward(State(upstream): State<Arc<Upstream>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let api_path = parts.uri.path().strip_prefix("/api").unwrap_or_default();
    if !is_forwardable(api_path) {
        return error_response(StatusCode::NOT_FOUND, "not_found", "no such API path");
    }
    if !matches!(
        parts.method,
        Method::GET | Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) {
        return error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "only GET, POST, PUT, PATCH and DELETE are passed through",
        );
    }
    let Ok(body) = axum::body::to_bytes(body, upstream.max_body_bytes).await else {
        return error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "the request body is too large",
        );
    };

    let mut url = format!("{}{api_path}", upstream.base_url);
    if let Some(query) = parts.uri.query() {
        url.push('?');
        url.push_str(query);
    }
    let mut upstream_request = upstream.client.request(parts.method, url).body(body);
    for name in FORWARDED_REQUEST_HEADERS {
        if let Some(value) = parts.headers.get(&name) {
            upstream_request = upstream_request.header(name, value.clone());
        }
    }

    let upstream_response = match upstream_request.send().await {
        Ok(response) => response,
        Err(error) if error.is_timeout() => {
            return error_response(
                StatusCode::GATEWAY_TIMEOUT,
                "upstream_timeout",
                "mnemosyne-server did not answer in time",
            );
        }
        Err(error) => {
            return error_response(
                StatusCode::BAD_GATEWAY,
                "upstream_unavailable",
                &format!("mnemosyne-server is unreachable: {}", error.without_url()),
            );
        }
    };
    let status = upstream_response.status();
    let content_type = upstream_response
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned();
    let Ok(response_body) = upstream_response.bytes().await else {
        return error_response(
            StatusCode::BAD_GATEWAY,
            "upstream_unavailable",
            "mnemosyne-server closed the response early",
        );
    };

    let mut response = Response::new(Body::from(response_body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    if let Some(content_type) = content_type {
        headers.insert(header::CONTENT_TYPE, content_type);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Errors in the shape `mnemosyne-server` uses, so the app handles both alike.
fn error_response(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        axum::Json(json!({ "code": code, "error": message })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::is_forwardable;

    #[test]
    fn only_v1_paths_without_dot_segments_are_forwarded() {
        assert!(is_forwardable("/healthz"));
        assert!(is_forwardable("/v1/session"));
        assert!(is_forwardable("/v1/entries/people/sam.md"));
        assert!(is_forwardable("/v1/entries/notes/v1.2.md"));

        assert!(!is_forwardable("/"));
        assert!(!is_forwardable("/v2/session"));
        assert!(!is_forwardable("/v1"));
        assert!(!is_forwardable("/mcp"));
        assert!(!is_forwardable("/v1/../mcp"));
        assert!(!is_forwardable("/v1/%2e%2E/mcp"));
        assert!(!is_forwardable("/v1/entries/./x"));
        assert!(!is_forwardable("/v1/entries/.%2e/x"));
        assert!(!is_forwardable("/v1/entries\\..\\mcp"));
        assert!(!is_forwardable("/v1/entries%5c..%5cmcp"));
    }
}
