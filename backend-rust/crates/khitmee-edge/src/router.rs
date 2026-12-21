//! Axum HTTP router, dual-format Frappe parameter parser, Frappe error envelopes,
//! streaming CSV download handler, fail-closed reverse-proxy fallback, and loopback
//! internal parity endpoints for `khitmee-edge`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use khitmee_profit::authz::{
    ProfitAuthOutcome, authorize_profit_request_for_report, collect_link_filters
};
use khitmee_profit::fallback_budget::{
    GROSS_PROFIT_FALLBACK_SYNC_ROW_BUDGET, GrossProfitFallbackPreflight,
    preflight_gross_profit_fallback,
};
use khitmee_profit::summary::{get_filter_str, normalize_filter_map};
use khitmee_proto::{
    AuthContext, EngineError, EngineOutcome, FallbackReason, FrappeEnvelope, FrappeErrorEnvelope,
    LedgerEngine, PrinterType, ProfitEngine, ReadEngine, TransferMode,
    wire::{
        EnqueueExportRequest, ExportDownloadMeta, PurchaseRecoveryQuery, QueryReportRequest,
        QueryReportSpool, SearchCustomersRequest, SearchItemsRequest, SubmitSaleRequest,
        SubmitTransferRequest,
        SyncCatalogRequest, VoucherItemInput,
    },
};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::MySqlPool;
use tokio_util::io::ReaderStream;

use crate::auth::{AuthResolution, extract_raw_sid, load_auth_context_for_user, resolve_auth_context};
use crate::config::EdgeConfig;
use crate::metrics::EdgeMetrics;
use crate::oracle_admission::{
    AdmissionRejection, OracleAdmission, OracleAdmissionClass,
    fallback_admission_class_for_request,
};
use crate::proxy::forward_to_oracle;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<EdgeConfig>,
    pub pool: MySqlPool,
    pub scan_pool: MySqlPool,
    pub ledger: Arc<dyn LedgerEngine>,
    pub read: Arc<dyn ReadEngine>,
    pub profit: Arc<dyn ProfitEngine>,
    pub http_client: reqwest::Client,
    pub metrics: Arc<EdgeMetrics>,
    pub oracle_admission: Arc<OracleAdmission>,
    pub db_transport: &'static str,
}

pub fn build_router(state: AppState) -> Router {
    let router = Router::new()
        .route("/livez", get(livez))
        .route("/healthz", get(healthz))
        .route("/metrics", get(metrics_handler));

    if state.config.search_only {
        return router
            .route(
                "/api/method/khitmee_ops.api.search.search_items",
                get(dispatch_request).head(|| async { StatusCode::METHOD_NOT_ALLOWED }),
            )
            .with_state(state);
    }

    let mut router = router;
    if state.config.parity_internal_enabled {
        router = router.route("/internal/parity/{op}", post(internal_parity_handler));
    }

    router
        .fallback(any(dispatch_request))
        .with_state(state)
}

async fn livez() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "service": "khitmee-edge",
    }))
}

async fn healthz(State(state): State<AppState>) -> Json<Value> {
    let db_ok = sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.pool)
        .await
        .is_ok();
    let snap = state.metrics.snapshot();
    Json(json!({
        "status": if db_ok { "ok" } else { "degraded" },
        "service": "khitmee-edge",
        "site": state.config.site_name,
        "db_ok": db_ok,
        "search_only": state.config.search_only,
        "db_transport": state.db_transport,
        "edge_socket": state.config.edge_socket,
        "handled_fastpath_total": snap.handled_fastpath_total,
        "fallback_proxy_total": snap.fallback_proxy_total,
        "direct_proxy_total": snap.direct_proxy_total,
    }))
}

async fn metrics_handler(State(state): State<AppState>) -> Json<Value> {
    let mut value = serde_json::to_value(state.metrics.snapshot()).unwrap_or_else(|_| json!({}));
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "oracle_admission".to_string(),
            serde_json::to_value(state.oracle_admission.snapshot()).unwrap_or_else(|_| json!({})),
        );
    }
    Json(value)
}

// ---------------------------------------------------------------------------
// Frappe HTTP Envelope & Error Serializers
// ---------------------------------------------------------------------------

fn ok_frappe_json<T: serde::Serialize>(status: StatusCode, payload: &T, extra_no_store: bool) -> Response {
    let body = serde_json::to_vec(&FrappeEnvelope::new(payload)).unwrap_or_else(|_| b"{}".to_vec());
    let mut builder = Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "application/json")
        .header("X-Khitmee-Handled-By", "khitmee-edge")
        .header("X-Khitmee-Edge-Handler", "rust");
    if extra_no_store {
        builder = builder.header(http::header::CACHE_CONTROL, "private, no-store");
    }
    builder.body(Body::from(body)).unwrap()
}

fn ok_query_report_json<T: serde::Serialize>(status: StatusCode, payload: &T) -> Response {
    let mut envelope = Map::new();
    envelope.insert("_link_titles".to_string(), Value::Object(Map::new()));
    envelope.insert(
        "message".to_string(),
        serde_json::to_value(payload).unwrap_or(Value::Null),
    );
    let body = serde_json::to_vec(&Value::Object(envelope)).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "application/json")
        .header("X-Khitmee-Handled-By", "khitmee-edge")
        .header("X-Khitmee-Edge-Handler", "rust")
        .body(Body::from(body))
        .unwrap()
}

fn server_messages_json(msg: &str) -> String {
    let inner = json!({
        "message": msg,
        "title": "Message",
        "indicator": "red",
        "raise_exception": 1,
    })
    .to_string();
    serde_json::to_string(&vec![inner]).unwrap_or_else(|_| "[]".into())
}

pub fn csrf_error_response() -> Response {
    let env = FrappeErrorEnvelope {
        exc_type: "CSRFTokenError".to_string(),
        exception: Some("frappe.exceptions.CSRFTokenError: Invalid Request".to_string()),
        _server_messages: Some(server_messages_json("Invalid Request")),
    };
    Response::builder()
        .status(StatusCode::BAD_REQUEST)
        .header(http::header::CONTENT_TYPE, "application/json")
        .header("X-Khitmee-Handled-By", "khitmee-edge")
        .header("X-Khitmee-Edge-Handler", "rust")
        .body(Body::from(serde_json::to_string(&env).unwrap_or_default()))
        .unwrap()
}

pub fn engine_error_to_response(err: EngineError) -> Response {
    match err {
        EngineError::Permission(msg) => {
            let env = FrappeErrorEnvelope {
                exc_type: "PermissionError".to_string(),
                exception: Some(format!("frappe.exceptions.PermissionError: {msg}")),
                _server_messages: Some(server_messages_json(&msg)),
            };
            Response::builder()
                .status(StatusCode::FORBIDDEN)
                .header(http::header::CONTENT_TYPE, "application/json")
                .header("X-Khitmee-Handled-By", "khitmee-edge")
                .header("X-Khitmee-Edge-Handler", "rust")
                .body(Body::from(serde_json::to_string(&env).unwrap_or_default()))
                .unwrap()
        }
        EngineError::Validation(msg) => {
            let env = FrappeErrorEnvelope {
                exc_type: "ValidationError".to_string(),
                exception: Some(format!("frappe.exceptions.ValidationError: {msg}")),
                _server_messages: Some(server_messages_json(&msg)),
            };
            Response::builder()
                .status(StatusCode::EXPECTATION_FAILED) // HTTP 417 matches Frappe ValidationError
                .header(http::header::CONTENT_TYPE, "application/json")
                .header("X-Khitmee-Handled-By", "khitmee-edge")
                .header("X-Khitmee-Edge-Handler", "rust")
                .body(Body::from(serde_json::to_string(&env).unwrap_or_default()))
                .unwrap()
        }
        EngineError::NotFound(msg) => {
            let body = json!({"message": {"error": {"code": "not_found", "message": msg}}});
            Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header(http::header::CONTENT_TYPE, "application/json")
                .header(http::header::CACHE_CONTROL, "private, no-store")
                .header("X-Khitmee-Handled-By", "khitmee-edge")
                .header("X-Khitmee-Edge-Handler", "rust")
                .body(Body::from(body.to_string()))
                .unwrap()
        }
        EngineError::Conflict { code, message } => {
            let body = json!({"message": {"error": {"code": code, "message": message}}});
            Response::builder()
                .status(StatusCode::CONFLICT)
                .header(http::header::CONTENT_TYPE, "application/json")
                .header("X-Khitmee-Handled-By", "khitmee-edge")
                .header("X-Khitmee-Edge-Handler", "rust")
                .body(Body::from(body.to_string()))
                .unwrap()
        }
        EngineError::Gone(msg) => Response::builder()
            .status(StatusCode::GONE)
            .header(http::header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .header("X-Khitmee-Handled-By", "khitmee-edge")
            .header("X-Khitmee-Edge-Handler", "rust")
            .body(Body::from(msg))
            .unwrap(),
        EngineError::RateLimited {
            code,
            message,
            retry_after_seconds,
        } => {
            let body = json!({
                "message": {
                    "error": {
                        "code": code,
                        "message": message,
                        "retry_after_seconds": retry_after_seconds
                    }
                }
            });
            Response::builder()
                .status(StatusCode::TOO_MANY_REQUESTS)
                .header(http::header::CONTENT_TYPE, "application/json")
                .header(http::header::RETRY_AFTER, retry_after_seconds.to_string())
                .header("X-Khitmee-Handled-By", "khitmee-edge")
                .header("X-Khitmee-Edge-Handler", "rust")
                .body(Body::from(body.to_string()))
                .unwrap()
        }
        EngineError::Deadlock(msg) | EngineError::Internal(msg) => {
            let env = FrappeErrorEnvelope {
                exc_type: "OperationalError".to_string(),
                exception: Some(msg.clone()),
                _server_messages: Some(server_messages_json(&msg)),
            };
            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .header(http::header::CONTENT_TYPE, "application/json")
                .header("X-Khitmee-Handled-By", "khitmee-edge")
                .header("X-Khitmee-Edge-Handler", "rust")
                .body(Body::from(serde_json::to_string(&env).unwrap_or_default()))
                .unwrap()
        }
        EngineError::Db(err) => {
            tracing::error!(error = %err, "database error in khitmee-edge");
            let env = FrappeErrorEnvelope {
                exc_type: "OperationalError".to_string(),
                exception: Some("Database error".to_string()),
                _server_messages: None,
            };
            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .header(http::header::CONTENT_TYPE, "application/json")
                .header("X-Khitmee-Handled-By", "khitmee-edge")
                .header("X-Khitmee-Edge-Handler", "rust")
                .body(Body::from(serde_json::to_string(&env).unwrap_or_default()))
                .unwrap()
        }
    }
}

async fn stream_query_report_spool(spool: QueryReportSpool) -> Result<Response, EngineError> {
    let file = match tokio::fs::File::open(&spool.file_path).await {
        Ok(file) => file,
        Err(error) => {
            let _ = tokio::fs::remove_file(&spool.file_path).await;
            return Err(EngineError::Internal(format!(
                "open query-report spool failed: {error}"
            )));
        }
    };
    if let Err(error) = tokio::fs::remove_file(&spool.file_path).await {
        tracing::warn!(error = %error, path = %spool.file_path, "query-report spool unlink failed");
    }
    let stream = ReaderStream::with_capacity(file, 65_536);
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "application/json")
        .header("X-Khitmee-Handled-By", "khitmee-edge")
        .header("X-Khitmee-Edge-Handler", "rust")
        .body(Body::from_stream(stream))
        .unwrap())
}

async fn stream_csv_download(meta: ExportDownloadMeta) -> Response {
    let file = match tokio::fs::File::open(&meta.file_path).await {
        Ok(f) => f,
        Err(_) => {
            return Response::builder()
                .status(StatusCode::CONFLICT)
                .body(Body::from("Conflict"))
                .unwrap();
        }
    };
    let stream = ReaderStream::with_capacity(file, 65_536);
    let safe_filename: String = meta
        .filename
        .chars()
        .filter(|c| c.is_ascii() && !c.is_ascii_control() && *c != '"' && *c != '\\')
        .collect();
    let filename = if safe_filename.is_empty() {
        "profit_export.csv".to_string()
    } else {
        safe_filename
    };
    let disp = format!("attachment; filename=\"{filename}\"");
    let content_type = http::HeaderValue::from_str(&meta.content_type)
        .unwrap_or_else(|_| http::HeaderValue::from_static("text/csv; charset=utf-8"));
    Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, content_type)
        .header(http::header::CONTENT_DISPOSITION, disp)
        .header(http::header::CACHE_CONTROL, "private, no-store")
        .header("X-Content-Type-Options", "nosniff")
        .header("X-Khitmee-Handled-By", "khitmee-edge")
        .header("X-Khitmee-Edge-Handler", "rust")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| {
            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .body(Body::from("Failed to build download response"))
                .expect("static 500 response")
        })
}

// ---------------------------------------------------------------------------
// Dual-Format Frappe Parameter Parser (JSON + Form + Query)
// ---------------------------------------------------------------------------

fn is_multipart_form_data(headers: &HeaderMap) -> bool {
    headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|content_type| {
            content_type
                .to_ascii_lowercase()
                .contains("multipart/form-data")
        })
}

fn extract_multipart_boundary(content_type: &str) -> Option<String> {
    let mut parts = content_type.split(';');
    let media_type = parts.next()?.trim();
    if !media_type.eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    let mut boundary: Option<String> = None;
    for param in parts {
        let param = param.trim();
        if param.is_empty() {
            return None;
        }
        let Some((k, v)) = param.split_once('=') else {
            return None;
        };
        if !k.trim().eq_ignore_ascii_case("boundary") {
            return None;
        }
        if boundary.is_some() {
            return None;
        }
        let raw = v.trim();
        let unquoted = if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
            &raw[1..raw.len() - 1]
        } else {
            raw
        };
        if unquoted.is_empty()
            || unquoted.len() > 128
            || !unquoted
                .bytes()
                .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
        {
            return None;
        }
        boundary = Some(unquoted.to_string());
    }
    boundary
}

fn parse_multipart_form_fields(content_type: &str, body: &[u8]) -> Option<Map<String, Value>> {
    let boundary = extract_multipart_boundary(content_type)?;
    let text = std::str::from_utf8(body).ok()?;
    if text.as_bytes().windows(2).any(|w| w[0] == b'\r' && w[1] != b'\n') || text.ends_with('\r') {
        return None;
    }
    let dash_boundary = format!("--{boundary}");
    let closing = format!("--{boundary}--");

    let mut rest = text.strip_prefix(&dash_boundary)?;
    let mut out = Map::new();

    loop {
        if let Some(after_close) = rest.strip_prefix("--") {
            if after_close.trim().is_empty() {
                return Some(out);
            }
            return None;
        }
        rest = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n'))?;
        let (header_block, after_headers) = match (rest.find("\r\n\r\n"), rest.find("\n\n")) {
            (Some(c), Some(l)) if c <= l => (&rest[..c], &rest[c + 4..]),
            (Some(_), Some(l)) => (&rest[..l], &rest[l + 2..]),
            (Some(c), None) => (&rest[..c], &rest[c + 4..]),
            (None, Some(l)) => (&rest[..l], &rest[l + 2..]),
            (None, None) => return None,
        };

        let mut field_name: Option<String> = None;
        let mut saw_disposition = false;
        for line in header_block.lines() {
            let line = line.trim_end_matches('\r');
            if line.starts_with(' ') || line.starts_with('\t') {
                return None;
            }
            let Some((hname, hval)) = line.split_once(':') else {
                return None;
            };
            let hname_lc = hname.trim().to_ascii_lowercase();
            let hval = hval.trim();
            if hname_lc == "content-transfer-encoding" {
                let enc = hval.to_ascii_lowercase();
                if !matches!(enc.as_str(), "7bit" | "8bit" | "binary") {
                    return None;
                }
            } else if hname_lc == "content-type" {
                let ct_lc = hval.to_ascii_lowercase();
                if !matches!(
                    ct_lc.as_str(),
                    "text/plain" | "text/plain; charset=utf-8" | "text/plain; charset=\"utf-8\""
                ) {
                    return None;
                }
            } else if hname_lc == "content-disposition" {
                if saw_disposition {
                    return None;
                }
                saw_disposition = true;
                let mut disp_parts = hval.split(';');
                if !disp_parts
                    .next()
                    .is_some_and(|d| d.trim().eq_ignore_ascii_case("form-data"))
                {
                    return None;
                }
                for dp in disp_parts {
                    let dp = dp.trim();
                    if dp.is_empty() {
                        return None;
                    }
                    let Some((dk, dv)) = dp.split_once('=') else {
                        return None;
                    };
                    if !dk.trim().eq_ignore_ascii_case("name") {
                        return None;
                    }
                    let raw = dv.trim();
                    let val = if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
                        &raw[1..raw.len() - 1]
                    } else {
                        raw
                    };
                    if val.is_empty()
                        || field_name.is_some()
                        || !val
                            .bytes()
                            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\' && b != b';')
                    {
                        return None;
                    }
                    field_name = Some(val.to_string());
                }
            } else {
                return None;
            }
        }
        let field_name = field_name?;

        let crlf_delim = format!("\r\n{dash_boundary}");
        let lf_delim = format!("\n{dash_boundary}");
        let (part_value, next_rest) =
            match (after_headers.find(&crlf_delim), after_headers.find(&lf_delim)) {
                (Some(c), Some(l)) if c < l => {
                    (&after_headers[..c], &after_headers[c + 2 + dash_boundary.len()..])
                }
                (Some(_), Some(l)) => {
                    (&after_headers[..l], &after_headers[l + 1 + dash_boundary.len()..])
                }
                (Some(c), None) => {
                    (&after_headers[..c], &after_headers[c + 2 + dash_boundary.len()..])
                }
                (None, Some(l)) => {
                    (&after_headers[..l], &after_headers[l + 1 + dash_boundary.len()..])
                }
                (None, None) if after_headers.starts_with(&closing) => {
                    ("", &after_headers[dash_boundary.len()..])
                }
                (None, None) => return None,
            };
        if part_value.contains(&dash_boundary) {
            return None;
        }
        if out.contains_key(&field_name) {
            return None;
        }
        out.insert(field_name, Value::String(part_value.to_string()));
        rest = next_rest;
    }
}

fn report_body_is_uninspectable(headers: &HeaderMap, body: &Bytes) -> bool {
    if body.is_empty() {
        return false;
    }
    let mut content_types = headers.get_all(http::header::CONTENT_TYPE).iter();
    let raw_content_type = match (content_types.next(), content_types.next()) {
        (Some(value), None) => match value.to_str() {
            Ok(content_type) => content_type,
            Err(_) => return true,
        },
        (None, None) => "",
        _ => return true,
    };
    let content_type = raw_content_type.to_ascii_lowercase();
    if content_type.contains("multipart/form-data") {
        return parse_multipart_form_fields(raw_content_type, body).is_none();
    }
    if content_type.contains("application/json") {
        return !matches!(
            serde_json::from_slice::<Value>(body),
            Ok(Value::Object(_))
        );
    }
    if content_type.contains("application/x-www-form-urlencoded") || content_type.is_empty() {
        return std::str::from_utf8(body).is_err();
    }
    true
}

pub fn extract_frappe_params(uri: &Uri, headers: &HeaderMap, body: &Bytes) -> Map<String, Value> {
    let mut params = Map::new();

    if let Some(q) = uri.query() {
        insert_urlencoded_params(q, &mut params);
    }

    if body.is_empty() {
        return params;
    }

    let raw_content_type = headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let content_type = if raw_content_type.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(raw_content_type.to_ascii_lowercase())
    } else {
        Cow::Borrowed(raw_content_type)
    };

    if content_type.contains("application/json") || body.first().is_some_and(|&b| b == b'{') {
        if let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(body) {
            for (k, v) in obj {
                params.insert(k, v);
            }
            return params;
        }
    }

    if content_type.contains("application/x-www-form-urlencoded") || content_type.is_empty() {
        if let Ok(text) = std::str::from_utf8(body) {
            let mut form_params = Map::new();
            insert_urlencoded_params(text, &mut form_params);
            params.extend(form_params);
        }
    }

    params
}

fn insert_urlencoded_params(input: &str, params: &mut Map<String, Value>) {
    for pair in input.split('&').filter(|s| !s.is_empty()) {
        let mut kv = pair.splitn(2, '=');
        let Some(raw_key) = kv.next() else {
            continue;
        };
        let key = url_decode(raw_key);
        let value = url_decode(kv.next().unwrap_or(""));
        params.entry(key).or_insert(Value::String(value));
    }
}

fn url_decode(input: &str) -> String {
    if !input.bytes().any(|b| matches!(b, b'%' | b'+')) {
        return input.to_owned();
    }

    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
                    && let Ok(val) = u8::from_str_radix(hex_str, 16)
                {
                    out.push(val);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    match String::from_utf8(out) {
        Ok(s) => s,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    }
}

fn param_str_cow<'a>(params: &'a Map<String, Value>, key: &str) -> Option<Cow<'a, str>> {
    match params.get(key) {
        Some(Value::String(s)) => Some(Cow::Borrowed(s.as_str())),
        Some(Value::Number(n)) => Some(Cow::Owned(n.to_string())),
        Some(Value::Bool(b)) => Some(Cow::Borrowed(if *b { "1" } else { "0" })),
        _ => None,
    }
}

fn param_str(params: &Map<String, Value>, key: &str) -> Option<String> {
    param_str_cow(params, key).map(Cow::into_owned)
}

fn param_nonempty_str(params: &Map<String, Value>, key: &str) -> Option<String> {
    match param_str_cow(params, key)? {
        Cow::Borrowed(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Cow::Owned(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.len() == s.len() {
                Some(s)
            } else {
                Some(trimmed.to_owned())
            }
        }
    }
}

fn param_truthy(params: &Map<String, Value>, key: &str) -> bool {
    match params.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) == 1,
        Some(Value::String(s)) => matches!(s.as_str(), "1" | "true" | "True"),
        _ => false,
    }
}

fn param_sbool_truthy(params: &Map<String, Value>, key: &str) -> bool {
    match params.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
        Some(Value::String(s)) => match s.to_ascii_lowercase().as_str() {
            "true" | "1" => true,
            "false" | "0" | "" => false,
            _ => true,
        },
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn param_include_rates(params: &Map<String, Value>) -> bool {
    match params.get("include_rates") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(1) != 0,
        Some(Value::String(s)) => {
            !matches!(s.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off")
        }
        _ => true,
    }
}

fn param_usize(params: &Map<String, Value>, key: &str, default: usize) -> usize {
    match params.get(key) {
        Some(Value::Number(n)) => n.as_u64().map(|v| v as usize).unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse::<usize>().unwrap_or(default),
        _ => default,
    }
}

/// Mirrors Frappe `cint()`: trim, parse as integer, fall back to truncated finite float,
/// invalid/missing -> 0. 0 maps to `default`; any other value is clamped to `1..=max`.
fn frappe_page_size(params: &Map<String, Value>, key: &str, default: usize, max: usize) -> usize {
    let raw = param_str_cow(params, key).unwrap_or(Cow::Borrowed(""));
    let trimmed = raw.trim();
    let value: i128 = match trimmed.parse::<i128>() {
        Ok(v) => v,
        Err(_) => match trimmed.parse::<f64>() {
            Ok(f) if f.is_finite() => f.trunc() as i128,
            _ => 0,
        },
    };
    if value == 0 {
        return default;
    }
    value.clamp(1, max as i128) as usize
}

/// True when a raw parameter value is a non-empty string/number/bool WITHOUT trimming,
/// since the catalog cache cannot reproduce SQL `LIKE`/collation semantics for any value.
fn param_nonempty_untrimmed(params: &Map<String, Value>, key: &str) -> bool {
    param_str_cow(params, key).is_some_and(|s| !s.is_empty())
}

/// True when any voucher identifier param is a string carrying leading/trailing whitespace.
fn has_noncanonical_voucher_identifier(params: &Map<String, Value>) -> bool {
    [
        "warehouse",
        "customer",
        "price_list",
        "payment_mode",
        "source_warehouse",
        "target_warehouse",
        "outgoing_stock_entry",
    ]
    .iter()
    .any(|key| {
        params
            .get(*key)
            .and_then(Value::as_str)
            .is_some_and(|s| s != s.trim())
    })
}

/// Mirrors `frappe.parse_json()`: accepts already-parsed JSON Value OR JSON-encoded string.
fn parse_json_value_cow(val: Option<&Value>) -> Result<Cow<'_, Value>, EngineError> {
    match val {
        None | Some(Value::Null) => Ok(Cow::Owned(Value::Null)),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(Cow::Owned(Value::Null))
            } else {
                serde_json::from_str(trimmed)
                    .map(Cow::Owned)
                    .map_err(|e| EngineError::Validation(format!("Invalid JSON parameter: {e}")))
            }
        }
        Some(other) => Ok(Cow::Borrowed(other)),
    }
}

fn parse_json_value(val: Option<&Value>) -> Result<Value, EngineError> {
    match parse_json_value_cow(val)? {
        Cow::Borrowed(v) => Ok(v.clone()),
        Cow::Owned(v) => Ok(v),
    }
}

const MAX_CLIENT_VOUCHER_ID_LENGTH: usize = 140;

fn parse_decimal(val: &Value) -> Option<Decimal> {
    match val {
        Value::Number(n) => {
            let s = n.to_string();
            Decimal::from_str_exact(&s)
                .or_else(|_| Decimal::from_scientific(&s))
                .ok()
        }
        Value::String(s) => {
            let trimmed = s.trim();
            Decimal::from_str_exact(trimmed)
                .or_else(|_| Decimal::from_scientific(trimmed))
                .ok()
        }
        _ => None,
    }
}

fn validate_client_voucher_id(raw: &str) -> Result<String, EngineError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(EngineError::Validation(
            "client_voucher_id is required".to_string(),
        ));
    }
    if trimmed.chars().count() > MAX_CLIENT_VOUCHER_ID_LENGTH {
        return Err(EngineError::Validation(format!(
            "client_voucher_id must be at most {MAX_CLIENT_VOUCHER_ID_LENGTH} characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn parse_voucher_items(val: Option<&Value>) -> Result<Vec<VoucherItemInput>, EngineError> {
    let parsed = parse_json_value_cow(val)?;
    let arr = parsed
        .as_array()
        .ok_or_else(|| EngineError::Validation("At least one item is required".to_string()))?;
    if arr.is_empty() {
        return Err(EngineError::Validation(
            "At least one item is required".to_string(),
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let obj = entry
            .as_object()
            .ok_or_else(|| EngineError::Validation("Every item row must be an object".to_string()))?;
        let item_code = obj
            .get("item_code")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if item_code.is_empty() {
            return Err(EngineError::Validation(
                "Item Code is required in every row".to_string(),
            ));
        }
        let qty = obj
            .get("qty")
            .and_then(parse_decimal)
            .unwrap_or(Decimal::ZERO);
        if qty <= Decimal::ZERO {
            return Err(EngineError::Validation(format!(
                "Qty must be positive for item {item_code}"
            )));
        }
        let uom = obj
            .get("uom")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let rate = match obj.get("rate") {
            None | Some(Value::Null) => None,
            Some(v) => Some(parse_decimal(v).ok_or_else(|| {
                EngineError::Validation(format!("Invalid rate for item {item_code}"))
            })?),
        };
        out.push(VoucherItemInput {
            item_code,
            qty,
            uom,
            rate,
        });
    }
    Ok(out)
}

pub(crate) fn parse_submit_sale(
    params: &Map<String, Value>,
) -> Result<SubmitSaleRequest, EngineError> {
    let client_voucher_id = validate_client_voucher_id(
        &param_nonempty_str(params, "client_voucher_id")
            .ok_or_else(|| EngineError::Validation("client_voucher_id is required".to_string()))?,
    )?;
    let corrects_client_voucher_id = match param_nonempty_str(params, "corrects_client_voucher_id") {
        Some(raw) => Some(validate_client_voucher_id(&raw)?),
        None => None,
    };
    let warehouse = param_nonempty_str(params, "warehouse")
        .ok_or_else(|| EngineError::Validation("Warehouse is required".to_string()))?;
    let customer = param_nonempty_str(params, "customer")
        .ok_or_else(|| EngineError::Validation("A valid Customer is required".to_string()))?;
    let price_list = param_nonempty_str(params, "price_list")
        .ok_or_else(|| EngineError::Validation("A valid enabled selling Price List is required".to_string()))?;
    let printer_str = param_nonempty_str(params, "printer_type").unwrap_or_else(|| "voucher".into());
    let printer_type = PrinterType::from_wire_str(&printer_str).map_err(EngineError::Validation)?;
    let items = parse_voucher_items(params.get("items"))?;
    let displayed_terms = match parse_json_value(params.get("displayed_terms"))? {
        Value::Null => None,
        v => Some(v),
    };
    Ok(SubmitSaleRequest {
        client_voucher_id,
        warehouse,
        customer,
        price_list,
        items,
        payment_mode: param_nonempty_str(params, "payment_mode"),
        printer_type,
        override_rate: param_truthy(params, "override_rate"),
        displayed_terms,
        corrects_client_voucher_id,
    })
}

fn parse_submit_transfer(params: &Map<String, Value>) -> Result<SubmitTransferRequest, EngineError> {
    let client_voucher_id = validate_client_voucher_id(
        &param_nonempty_str(params, "client_voucher_id")
            .ok_or_else(|| EngineError::Validation("client_voucher_id is required".to_string()))?,
    )?;
    let source_warehouse = param_nonempty_str(params, "source_warehouse")
        .ok_or_else(|| EngineError::Validation("Source Warehouse is required".to_string()))?;
    let target_warehouse = param_nonempty_str(params, "target_warehouse")
        .ok_or_else(|| EngineError::Validation("Target Warehouse is required".to_string()))?;
    let mode_str = param_nonempty_str(params, "transfer_mode")
        .ok_or_else(|| EngineError::Validation("transfer_mode must be direct, dispatch, or receive".to_string()))?;
    let transfer_mode = TransferMode::from_wire_str(&mode_str).map_err(EngineError::Validation)?;
    let printer_str = param_nonempty_str(params, "printer_type").unwrap_or_else(|| "voucher".into());
    let printer_type = PrinterType::from_wire_str(&printer_str).map_err(EngineError::Validation)?;
    let items = parse_voucher_items(params.get("items"))?;
    Ok(SubmitTransferRequest {
        client_voucher_id,
        source_warehouse,
        target_warehouse,
        transfer_mode,
        outgoing_stock_entry: param_nonempty_str(params, "outgoing_stock_entry"),
        items,
        printer_type,
    })
}

// ---------------------------------------------------------------------------
// Hot Route Classification & Main Dispatcher
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotRoute {
    SubmitSale,
    SubmitTransfer,
    GetSaleStatus,
    ListOpenSales,
    SearchItems,
    SearchCustomers,
    GetCounterContext,
    SyncCatalog,
    QueryReportRun,
    EnqueueExport,
    DownloadExport,
    PurchaseRecovery,
    DirectProxy,
}

fn classify_route(method: &Method, path: &str) -> HotRoute {
    match (method, path) {
        (&Method::POST, "/api/method/khitmee_ops.api.vouchers.submit_sale") => HotRoute::SubmitSale,
        (&Method::POST, "/api/method/khitmee_ops.api.vouchers.submit_transfer") => {
            HotRoute::SubmitTransfer
        }
        (&Method::GET, "/api/method/khitmee_ops.api.vouchers.get_sale_status") => {
            HotRoute::GetSaleStatus
        }
        (&Method::GET, "/api/method/khitmee_ops.api.sale_posting.list_open_sales") => {
            HotRoute::ListOpenSales
        }
        (&Method::GET | &Method::POST, "/api/method/khitmee_ops.api.search.search_items") => {
            HotRoute::SearchItems
        }
        (&Method::GET | &Method::POST, "/api/method/khitmee_ops.api.search.search_customers") => {
            HotRoute::SearchCustomers
        }
        (
            &Method::GET | &Method::POST,
            "/api/method/khitmee_ops.api.search.get_counter_context",
        ) => HotRoute::GetCounterContext,
        (&Method::GET | &Method::POST, "/api/method/khitmee_ops.api.catalog.sync_catalog") => {
            HotRoute::SyncCatalog
        }
        (&Method::GET | &Method::POST, "/api/method/frappe.desk.query_report.run") => {
            HotRoute::QueryReportRun
        }
        (
            &Method::POST,
            "/api/method/khitmee_ops.api.profit_export.enqueue_export"
            | "/api/method/khitmee_ops.profit_summary.export_service.enqueue_profit_csv_export",
        ) => HotRoute::EnqueueExport,
        (
            &Method::GET,
            "/api/method/khitmee_ops.api.profit_export.download_export"
            | "/api/method/khitmee_ops.profit_summary.export_service.download_profit_csv_export",
        ) => HotRoute::DownloadExport,
        (&Method::GET, p)
            if matches_resource_doctype(p, "/api/resource/Purchase%20Receipt")
                || matches_resource_doctype(p, "/api/resource/Purchase Receipt")
                || matches_resource_doctype(p, "/api/resource/Purchase%20Invoice")
                || matches_resource_doctype(p, "/api/resource/Purchase Invoice") =>
        {
            HotRoute::PurchaseRecovery
        }
        _ => HotRoute::DirectProxy,
    }
}

fn matches_resource_doctype(path: &str, prefix: &str) -> bool {
    match path.strip_prefix(prefix) {
        Some("") => true,
        Some(rest) => rest.starts_with('/'),
        None => false,
    }
}

fn route_name(route: HotRoute) -> &'static str {
    match route {
        HotRoute::SubmitSale => "submit_sale",
        HotRoute::SubmitTransfer => "submit_transfer",
        HotRoute::GetSaleStatus => "get_sale_status",
        HotRoute::ListOpenSales => "list_open_sales",
        HotRoute::SearchItems => "search_items",
        HotRoute::SearchCustomers => "search_customers",
        HotRoute::GetCounterContext => "get_counter_context",
        HotRoute::SyncCatalog => "sync_catalog",
        HotRoute::QueryReportRun => "query_report",
        HotRoute::EnqueueExport => "enqueue_export",
        HotRoute::DownloadExport => "download_export",
        HotRoute::PurchaseRecovery => "purchase_recovery",
        HotRoute::DirectProxy => "direct_proxy",
    }
}

async fn dispatch_request(State(state): State<AppState>, req: Request) -> Response {
    let started = Instant::now();
    state.metrics.in_flight.fetch_add(1, Ordering::Relaxed);

    let (parts, body) = req.into_parts();
    let method = parts.method;
    let uri = parts.uri;
    let headers = parts.headers;
    let path = uri.path();

    let request_id = headers
        .get("x-k6-request-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let endpoint_class = headers
        .get("x-k6-endpoint-class")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let route = classify_route(&method, path);
    if has_forbidden_site_header(&headers) {
        state.metrics.in_flight.fetch_sub(1, Ordering::Relaxed);
        state
            .metrics
            .record_error(started.elapsed().as_micros() as u64);
        return engine_error_to_response(EngineError::Permission(
            "Refusing forbidden site khitmee.localhost".to_string(),
        ));
    }
    let body_bytes = match to_bytes(body, state.config.max_body_bytes).await {
        Ok(b) => b,
        Err(_) => {
            state.metrics.in_flight.fetch_sub(1, Ordering::Relaxed);
            state
                .metrics
                .record_error(started.elapsed().as_micros() as u64);
            return Response::builder()
                .status(StatusCode::PAYLOAD_TOO_LARGE)
                .body(Body::from("Request body too large"))
                .unwrap();
        }
    };

    let (resp, handled_by, fallback_reason) = if route == HotRoute::DirectProxy {
        let mut response_permit = None;
        let mut admission_rejection = None;
        if let Some(class) =
            fallback_admission_class_for_request(&method, &uri, &headers, &body_bytes)
            && state.oracle_admission.is_enabled(class)
        {
            let authenticated =
                verified_stock_write_auth(&state, &method, &uri, &headers, &body_bytes, None);
            match state.oracle_admission.acquire(class, authenticated).await {
                Ok(permit) => response_permit = Some(permit),
                Err(rejection) => {
                    admission_rejection = Some((class, rejection));
                }
            }
        }
        if let Some((class, rejection)) = admission_rejection {
            let resp = oracle_admission_rejection_response(
                class,
                &rejection,
                state.oracle_admission.retry_after_seconds(),
            );
            state
                .metrics
                .record_error(started.elapsed().as_micros() as u64);
            (resp, "edge-admission", Some(rejection_as_static(&rejection)))
        } else {
            let r = forward_to_oracle(
                &state.http_client,
                &state.config.oracle_url,
                &state.config.site_name,
                method.clone(),
                &uri,
                &headers,
                body_bytes,
                response_permit,
            )
            .await;
            state
                .metrics
                .record_direct_proxy(started.elapsed().as_micros() as u64);
            (r, "oracle-proxy", None)
        }
    } else {
        execute_hot_route(&state, route, &method, &uri, &headers, body_bytes, started).await
    };

    state.metrics.in_flight.fetch_sub(1, Ordering::Relaxed);
    let duration_ms = started.elapsed().as_secs_f64() * 1000.0;

    tracing::info!(
        request_id = %request_id,
        endpoint_class = %endpoint_class,
        method = %method,
        path = %path,
        status = resp.status().as_u16(),
        handled_by = handled_by,
        fallback_reason = fallback_reason.unwrap_or(""),
        duration_ms = ((duration_ms * 1000.0).round() / 1000.0),
        "request_complete"
    );

    resp
}

async fn execute_hot_route(
    state: &AppState,
    route: HotRoute,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body_bytes: Bytes,
    started: Instant,
) -> (Response, &'static str, Option<&'static str>) {
    if has_site_mismatch_header(&headers, &state.config.site_name) {
        return proxy_fallback(
            state,
            FallbackReason::UnknownEdgeCase("site_mismatch".to_string()),
            method,
            uri,
            headers,
            body_bytes,
            None,
            started,
        )
        .await;
    }

    if is_multipart_form_data(headers) {
        return proxy_fallback(
            state,
            FallbackReason::UnknownEdgeCase("multipart_form_data".to_string()),
            method,
            uri,
            headers,
            body_bytes,
            None,
            started,
        )
        .await;
    }

    let params = extract_frappe_params(uri, headers, &body_bytes);
    if route == HotRoute::SearchItems
        && param_include_rates(&params)
        && param_str(&params, "include_packing_rates").as_deref() == Some("1")
    {
        return proxy_fallback(
            state,
            FallbackReason::UnsupportedEndpoint,
            method,
            uri,
            headers,
            body_bytes,
            None,
            started,
        )
        .await;
    }
    let site = state.config.site_name.as_str();

    let param_sid = param_nonempty_str(&params, "sid");
    let param_csrf = param_nonempty_str(&params, "csrf_token");

    let auth = match resolve_auth_context(
        &state.pool,
        headers,
        method,
        site,
        param_sid.as_deref(),
        param_csrf.as_deref(),
        state.config.ignore_csrf,
    )
    .await
    {
        AuthResolution::Authenticated(ctx) => ctx,
        AuthResolution::CsrfMismatch => {
            state
                .metrics
                .record_error(started.elapsed().as_micros() as u64);
            return (csrf_error_response(), "khitmee-edge", None);
        }
        AuthResolution::Error(err) => {
            state
                .metrics
                .record_error(started.elapsed().as_micros() as u64);
            return (engine_error_to_response(err), "khitmee-edge", None);
        }
        AuthResolution::Fallback(reason) => {
            return proxy_fallback(state, reason, method, uri, headers, body_bytes, None, started).await;
        }
    };

    // Fail closed on voucher identifiers carrying leading/trailing whitespace: Frappe would
    // use the raw string as-is while every Rust lookup trims/canonicalizes, so byte parity
    // cannot be guaranteed post-auth/pre-parse for such non-canonical input.
    if matches!(route, HotRoute::SubmitSale | HotRoute::SubmitTransfer)
        && has_noncanonical_voucher_identifier(&params)
    {
        return proxy_fallback(
            state,
            FallbackReason::UnknownEdgeCase("noncanonical voucher identifier".into()),
            method,
            uri,
            headers,
            body_bytes,
            None,
            started,
        )
        .await;
    }

    let stock_turn = match &state.oracle_admission.stock_coordination {
        Some(order) if matches!(route, HotRoute::SubmitSale | HotRoute::SubmitTransfer) => {
            match order.native_turn().await {
                Some(turn) => Some(turn),
                None => {
                    return proxy_fallback(
                        state,
                        FallbackReason::StockCoordinationBusy,
                        method,
                        uri,
                        headers,
                        body_bytes,
                        Some(&auth),
                        started,
                    )
                    .await
                }
            }
        }
        _ => None,
    };
    let outcome: Result<EngineOutcome<Response>, EngineError> = match route {
        HotRoute::SubmitSale => match parse_submit_sale(&params) {
            Ok(req) => state
                .ledger
                .submit_sale(&auth, &req)
                .await
                .map(|o| map_outcome(o, |res| ok_frappe_json(StatusCode::OK, &res, false))),
            Err(e) => Err(e),
        },
        HotRoute::SubmitTransfer => match parse_submit_transfer(&params) {
            Ok(req) => state
                .ledger
                .submit_transfer(&auth, &req)
                .await
                .map(|o| map_outcome(o, |res| ok_frappe_json(StatusCode::OK, &res, false))),
            Err(e) => Err(e),
        },
        HotRoute::GetSaleStatus => {
            let cid = param_nonempty_str(&params, "client_voucher_id").unwrap_or_default();
            state
                .ledger
                .get_sale_status(&auth, &cid)
                .await
                .map(|o| map_outcome(o, |res| ok_frappe_json(StatusCode::OK, &res, true)))
        }
        HotRoute::ListOpenSales => state
            .ledger
            .list_open_sales(&auth)
            .await
            .map(|o| map_outcome(o, |res| ok_frappe_json(StatusCode::OK, &res, true))),
        HotRoute::SearchItems if param_nonempty_untrimmed(&params, "match_barcode_uom") => {
            Ok(EngineOutcome::Fallback(FallbackReason::UnsupportedEndpoint))
        }
        HotRoute::SearchItems => {
            let req = SearchItemsRequest {
                q: param_str(&params, "q").unwrap_or_default(),
                warehouse: param_nonempty_str(&params, "warehouse").unwrap_or_default(),
                price_list: param_nonempty_str(&params, "price_list"),
                limit: frappe_page_size(&params, "limit", 15, 25),
                customer: param_nonempty_str(&params, "customer"),
                uom: param_nonempty_str(&params, "uom"),
                include_rates: param_include_rates(&params),
            };
            state
                .read
                .search_items(&auth, &req)
                .await
                .map(|o| map_outcome(o, |res| ok_frappe_json(StatusCode::OK, &res, false)))
        }
        HotRoute::SearchCustomers => {
            // The customer cache cannot reproduce SQL `LIKE`/collation filtering for arbitrary
            // values, so any non-empty query fails closed to Oracle; unfiltered stays fast.
            if param_nonempty_untrimmed(&params, "query") || param_nonempty_untrimmed(&params, "q")
            {
                Ok(EngineOutcome::Fallback(FallbackReason::UnsupportedEndpoint))
            } else {
                let req = SearchCustomersRequest {
                    q: None,
                    start: param_usize(&params, "start", 0),
                    page_length: frappe_page_size(&params, "page_length", 50, 100),
                };
                state
                    .read
                    .search_customers(&auth, &req)
                    .await
                    .map(|o| map_outcome(o, |res| ok_frappe_json(StatusCode::OK, &res, false)))
            }
        }
        HotRoute::GetCounterContext => {
            // Fail closed to Oracle if non-default mode/query/start params are supplied (#32 §5b).
            // Any non-empty customer query (untrimmed) falls back since the cache cannot
            // reproduce SQL `LIKE`/collation filtering for arbitrary values.
            let mode = param_nonempty_str(&params, "mode").unwrap_or_else(|| "sales".to_string());
            let customer_start = param_usize(&params, "customer_start", 0);
            if mode != "sales"
                || param_nonempty_untrimmed(&params, "query")
                || param_nonempty_untrimmed(&params, "customer_query")
                || customer_start > 0
            {
                Ok(EngineOutcome::Fallback(FallbackReason::UnsupportedEndpoint))
            } else {
                state
                    .read
                    .get_counter_context(&auth)
                    .await
                    .map(|o| map_outcome(o, |res| ok_frappe_json(StatusCode::OK, &res, false)))
            }
        }
        HotRoute::SyncCatalog => {
            let state_val = match parse_json_value(params.get("state")) {
                Ok(Value::Null) => None,
                Ok(v) => Some(v),
                Err(_) => None,
            };
            let req = SyncCatalogRequest {
                warehouse: param_nonempty_str(&params, "warehouse").unwrap_or_default(),
                price_list: param_nonempty_str(&params, "price_list").unwrap_or_default(),
                state: state_val,
                customer: param_nonempty_str(&params, "customer"),
            };
            state
                .read
                .sync_catalog(&auth, &req)
                .await
                .map(|o| map_outcome(o, |res| ok_frappe_json(StatusCode::OK, &res, false)))
        }
        HotRoute::QueryReportRun => {
            let report_name = param_nonempty_str(&params, "report_name").unwrap_or_default();
            let is_fs = matches!(
                report_name.as_str(),
                "Profit and Loss Statement" | "Balance Sheet" | "Cash Flow"
            );
            let stock_shape_supported = report_name != "Stock Balance"
                || (!param_sbool_truthy(&params, "custom_columns")
                    && !param_sbool_truthy(&params, "is_tree")
                    && !param_sbool_truthy(&params, "parent_field")
                    && !param_sbool_truthy(&params, "user")
                    && !param_sbool_truthy(&params, "js_filters"));
            let fs_shape_supported = !is_fs
                || (!param_sbool_truthy(&params, "custom_columns")
                    && !param_sbool_truthy(&params, "user"));
            let is_profit = matches!(report_name.as_str(), "Fast Gross Profit" | "Gross Profit");
            let profit_shape_supported = !is_profit
                || (!param_sbool_truthy(&params, "custom_columns")
                    && !param_sbool_truthy(&params, "user")
                    && !param_sbool_truthy(&params, "js_filters"));
            if (!matches!(
                report_name.as_str(),
                "Fast Gross Profit" | "Gross Profit" | "Stock Balance"
            ) && !is_fs)
                || !stock_shape_supported
                || !fs_shape_supported
                || !profit_shape_supported
            {
                Ok(EngineOutcome::Fallback(FallbackReason::UnsupportedEndpoint))
            } else {
                let parsed_js_filters = if is_fs && param_sbool_truthy(&params, "js_filters") {
                    match parse_json_value(params.get("js_filters")) {
                        Ok(Value::Null) => Ok(None),
                        Ok(val) => Ok(Some(val)),
                        Err(_) => Err(FallbackReason::UnsupportedEndpoint),
                    }
                } else {
                    Ok(None)
                };
                match (parse_json_value(params.get("filters")), parsed_js_filters) {
                    (_, Err(reason)) => Ok(EngineOutcome::Fallback(reason)),
                    (Ok(filters), Ok(js_filters)) => {
                        let req = QueryReportRequest {
                            report_name,
                            filters: if filters.is_null() { json!({}) } else { filters },
                            ignore_prepared_report: param_truthy(&params, "ignore_prepared_report"),
                            are_default_filters: param_truthy(&params, "are_default_filters"),
                            js_filters,
                        };
                        match state.profit.run_query_report_spooled(&auth, &req).await {
                            Err(e) => Err(e),
                            Ok(EngineOutcome::Fallback(reason)) => {
                                Ok(EngineOutcome::Fallback(reason))
                            }
                            Ok(EngineOutcome::Handled(Some(spool))) => {
                                stream_query_report_spool(spool)
                                    .await
                                    .map(EngineOutcome::Handled)
                            }
                            Ok(EngineOutcome::Handled(None)) => {
                                state.profit.run_query_report(&auth, &req).await.map(|o| {
                                    map_outcome(o, |res| {
                                        ok_query_report_json(StatusCode::OK, &res)
                                    })
                                })
                            }
                        }
                    }
                    (Err(e), _) => Err(e),
                }
            }
        }
        HotRoute::EnqueueExport => match parse_json_value(params.get("filters")) {
            Ok(filters) => {
                let req = EnqueueExportRequest {
                    filters: if filters.is_null() { json!({}) } else { filters },
                };
                state
                    .profit
                    .enqueue_export(&auth, &req)
                    .await
                    .map(|o| map_outcome(o, |res| ok_frappe_json(StatusCode::OK, &res, false)))
            }
            Err(e) => Err(e),
        },
        HotRoute::DownloadExport => {
            let export_log_name =
                param_nonempty_str(&params, "export_log_name").unwrap_or_default();
            match state
                .profit
                .prepare_export_download(&auth, &export_log_name)
                .await
            {
                Ok(EngineOutcome::Handled(meta)) => {
                    Ok(EngineOutcome::Handled(stream_csv_download(meta).await))
                }
                Ok(EngineOutcome::Fallback(reason)) => Ok(EngineOutcome::Fallback(reason)),
                Err(e) => Err(e),
            }
        }
        HotRoute::PurchaseRecovery => {
            if uri.path().contains('+') || purchase_recovery_has_unsupported_params(&params) {
                Ok(EngineOutcome::Fallback(FallbackReason::UnsupportedEndpoint))
            } else {
                match parse_purchase_recovery_query(uri.path(), &params) {
                    Some(query) => state.read.purchase_recovery(&auth, &query).await.map(|o| {
                        map_outcome(o, |data| {
                            let body = json!({"data": data}).to_string();
                            Response::builder()
                                .status(StatusCode::OK)
                                .header(http::header::CONTENT_TYPE, "application/json")
                                .header("X-Khitmee-Handled-By", "khitmee-edge")
                                .header("X-Khitmee-Edge-Handler", "rust")
                                .body(Body::from(body))
                                .unwrap()
                        })
                    }),
                    None => Ok(EngineOutcome::Fallback(FallbackReason::UnsupportedEndpoint)),
                }
            }
        }
        HotRoute::DirectProxy => Ok(EngineOutcome::Fallback(FallbackReason::UnsupportedEndpoint)),
    };

    drop(stock_turn);
    match outcome {
        Ok(EngineOutcome::Handled(resp)) => {
            state
                .metrics
                .record_handled(route_name(route), started.elapsed().as_micros() as u64);
            (resp, "khitmee-edge", None)
        }
        Ok(EngineOutcome::Fallback(reason)) => {
            proxy_fallback(state, reason, method, uri, headers, body_bytes, Some(&auth), started).await
        }
        Err(err) => {
            state
                .metrics
                .record_error(started.elapsed().as_micros() as u64);
            (engine_error_to_response(err), "khitmee-edge", None)
        }
    }
}

fn map_outcome<T, F>(outcome: EngineOutcome<T>, f: F) -> EngineOutcome<Response>
where
    F: FnOnce(T) -> Response,
{
    match outcome {
        EngineOutcome::Handled(v) => EngineOutcome::Handled(f(v)),
        EngineOutcome::Fallback(r) => EngineOutcome::Fallback(r),
    }
}

async fn verified_stock_write_auth(
    state: &AppState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body_bytes: &Bytes,
    authenticated_auth: Option<&AuthContext>,
) -> bool {
    if authenticated_auth.is_some() {
        return true;
    }
    let site = &state.config.site_name;
    if headers.get("x-frappe-site-name").is_some_and(|value| {
        !value
            .to_str()
            .is_ok_and(|name| name.trim().eq_ignore_ascii_case(site))
    }) {
        return false;
    }
    let mut params = extract_frappe_params(uri, headers, body_bytes);
    if is_multipart_form_data(headers)
        && let Some(raw_ct) = headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
        && let Some(mp_fields) = parse_multipart_form_fields(raw_ct, body_bytes)
    {
        for (k, v) in mp_fields {
            params.insert(k, v);
        }
    }
    let param_sid = param_nonempty_str(&params, "sid");
    let param_csrf = param_nonempty_str(&params, "csrf_token");
    if matches!(
        resolve_auth_context(
            &state.pool,
            headers,
            method,
            site,
            param_sid.as_deref(),
            param_csrf.as_deref(),
            state.config.ignore_csrf,
        )
        .await,
        AuthResolution::Authenticated(_)
    ) {
        return true;
    }
    if has_non_session_auth_credentials(headers) {
        return matches!(
            oracle_logged_user(state, headers, param_sid.as_deref()).await,
            OracleLoggedUser::User(_)
        );
    }
    if is_multipart_form_data(headers)
        && extract_raw_sid(headers, param_sid.as_deref()).is_some_and(|sid| sid != "Guest")
    {
        return matches!(
            oracle_logged_user(state, headers, param_sid.as_deref()).await,
            OracleLoggedUser::User(_)
        );
    }
    false
}

async fn proxy_fallback(
    state: &AppState,
    reason: FallbackReason,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body_bytes: Bytes,
    authenticated_auth: Option<&AuthContext>,
    started: Instant,
) -> (Response, &'static str, Option<&'static str>) {
    let code = reason.code();
    if state.config.search_only {
        let mut resp = Response::builder()
            .status(StatusCode::SERVICE_UNAVAILABLE)
            .body(Body::empty())
            .unwrap();
        if let Ok(hv) = HeaderValue::from_str(code) {
            resp.headers_mut().insert("X-Khitmee-Fallback-Reason", hv.clone());
            resp.headers_mut().insert("X-Khitmee-Edge-Fallback-Reason", hv);
        }
        resp.headers_mut().insert(
            "X-Khitmee-Edge-Handler",
            HeaderValue::from_static("fallback"),
        );
        state
            .metrics
            .record_fallback(code, started.elapsed().as_micros() as u64);
        return (resp, "oracle-proxy", Some(code));
    }
    tracing::info!(
        native_fallback_reason = code,
        native_fallback_detail = ?reason,
        path = %uri.path(),
        "native engine requested oracle fallback"
    );
    if let Some((response, reason)) =
        gross_profit_fallback_capacity(state, uri, headers, &body_bytes, authenticated_auth).await
    {
        state
            .metrics
            .record_error(started.elapsed().as_micros() as u64);
        return (response, "edge-capacity", Some(reason));
    }
    let mut response_permit = None;
    if let Some(class) = fallback_admission_class_for_request(method, uri, headers, &body_bytes)
        && state.oracle_admission.is_enabled(class)
    {
        let authenticated = verified_stock_write_auth(
            state,
            method,
            uri,
            headers,
            &body_bytes,
            authenticated_auth,
        );
        match state.oracle_admission.acquire(class, authenticated).await {
            Ok(permit) => response_permit = Some(permit),
            Err(rejection) => {
                let resp = oracle_admission_rejection_response(
                    class,
                    &rejection,
                    state.oracle_admission.retry_after_seconds(),
                );
                state
                    .metrics
                    .record_error(started.elapsed().as_micros() as u64);
                return (resp, "edge-admission", Some(rejection_as_static(&rejection)));
            }
        }
    }
    let mut resp = forward_to_oracle(
        &state.http_client,
        &state.config.oracle_url,
        &state.config.site_name,
        method.clone(),
        uri,
        headers,
        body_bytes,
        response_permit,
    )
    .await;
    if let Ok(hv) = HeaderValue::from_str(code) {
        resp.headers_mut().insert("X-Khitmee-Fallback-Reason", hv.clone());
        resp.headers_mut().insert("X-Khitmee-Edge-Fallback-Reason", hv);
    }
    resp.headers_mut().insert(
        "X-Khitmee-Edge-Handler",
        HeaderValue::from_static("fallback"),
    );
    state
        .metrics
        .record_fallback(code, started.elapsed().as_micros() as u64);
    (resp, "oracle-proxy", Some(code))
}

const GROSS_PROFIT_INPUT_CAPACITY_REASON: &str =
    "gross_profit_input_rows_exceeds_sync_row_budget";
const GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON: &str = "gross_profit_preflight_unavailable";
fn gross_profit_capacity_response(
    retry_after_seconds: u64,
    preflight_unavailable: bool,
) -> Response {
    let rejection = if preflight_unavailable {
        GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON
    } else {
        GROSS_PROFIT_INPUT_CAPACITY_REASON
    };
    let exception = if preflight_unavailable {
        "Gross Profit fallback input rows could not be bounded safely; narrow the report filters or retry later"
    } else {
        "Gross Profit fallback exceeds the synchronous input-row budget; narrow the report filters or retry later"
    };
    let body = json!({
        "exc_type": "ServiceUnavailable",
        "exception": exception,
        "retry_after_seconds": retry_after_seconds,
        "input_row_budget": GROSS_PROFIT_FALLBACK_SYNC_ROW_BUDGET,
    });
    Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::CACHE_CONTROL, "private, no-store")
        .header(http::header::RETRY_AFTER, retry_after_seconds.to_string())
        .header("X-Khitmee-Capacity-Rejection", rejection)
        .header("X-Khitmee-Handled-By", "khitmee-edge")
        .header("X-Khitmee-Edge-Handler", "edge-capacity")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn has_forbidden_site_header(headers: &HeaderMap) -> bool {
    headers.get_all("x-frappe-site-name").iter().any(|v| {
        v.to_str()
            .ok()
            .map(str::trim)
            .is_some_and(|s| s.eq_ignore_ascii_case("khitmee.localhost"))
    })
}

fn has_site_mismatch_header(headers: &HeaderMap, configured_site: &str) -> bool {
    headers.get_all("x-frappe-site-name").iter().any(|v| {
        match v.to_str() {
            Ok(raw) => {
                let s = raw.trim();
                !s.is_empty() && !s.eq_ignore_ascii_case(configured_site)
            }
            Err(_) => true,
        }
    })
}

fn has_non_session_auth_credentials(headers: &HeaderMap) -> bool {
    headers
        .get_all(http::header::AUTHORIZATION)
        .iter()
        .any(|val| {
            let Ok(value) = val.to_str() else {
                return true;
            };
            let mut parts = value.split(' ');
            let scheme = parts.next().unwrap_or_default();
            let credential = parts.next().unwrap_or_default();
            matches!(
                scheme.to_ascii_lowercase().as_str(),
                "basic" | "bearer" | "token"
            ) && !credential.is_empty()
                && parts.next().is_none()
        })
}

fn is_bounded_fast_invoice_page(report_name: &str, filter_map: &Map<String, Value>) -> bool {
    report_name == "Fast Gross Profit"
        && filter_map.get("group_by").and_then(Value::as_str) == Some("Invoice")
        && filter_map
            .get("invoice_page")
            .is_some_and(|value| !value.is_null() && value.as_str() != Some(""))
}

fn gross_profit_detail_input_preflight_required(
    report_name: &str,
    filter_map: &Map<String, Value>,
) -> bool {
    match report_name {
        "Gross Profit" => true,
        "Fast Gross Profit" => match filter_map.get("group_by").and_then(Value::as_str) {
            Some("Warehouse" | "Monthly") => false,
            Some("Invoice") => !is_bounded_fast_invoice_page(report_name, filter_map),
            _ => true,
        },
        _ => false,
    }
}

enum OracleLoggedUser {
    User(String),
    Rejected,
    Unavailable,
}

enum OracleValidatedAuthContext {
    Authenticated(AuthContext),
    Rejected,
    Unavailable,
}

async fn oracle_logged_user(
    state: &AppState,
    headers: &HeaderMap,
    param_sid: Option<&str>,
) -> OracleLoggedUser {
    let mut request = state.http_client.get(format!(
        "{}/api/method/frappe.auth.get_logged_user",
        state.config.oracle_url
    ));
    if let Some(sid) = param_sid.filter(|sid| !sid.trim().is_empty()) {
        request = request.query(&[("sid", sid)]);
    }
    if let Some(authorization) = headers.get(http::header::AUTHORIZATION) {
        request = request.header(http::header::AUTHORIZATION, authorization.clone());
    }
    for cookie in headers.get_all(http::header::COOKIE).iter() {
        request = request.header(http::header::COOKIE, cookie.clone());
    }
    if let Some(source) = headers.get("frappe-authorization-source") {
        request = request.header("frappe-authorization-source", source.clone());
    }
    request = match headers.get("x-frappe-site-name") {
        Some(site) => request.header("x-frappe-site-name", site.clone()),
        None => request.header("x-frappe-site-name", state.config.site_name.as_str()),
    };
    let outcome = tokio::time::timeout(Duration::from_secs(3), async {
        match request.send().await {
            Err(_) => OracleLoggedUser::Unavailable,
            Ok(response) => {
                let status = response.status();
                if matches!(
                    status,
                    StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
                ) {
                    OracleLoggedUser::Rejected
                } else if !status.is_success() {
                    OracleLoggedUser::Unavailable
                } else {
                    match response.json::<Value>().await {
                        Err(_) => OracleLoggedUser::Unavailable,
                        Ok(value) => {
                            match value.get("message").unwrap_or(&value).as_str().map(str::trim) {
                                Some(user) if !user.is_empty() && !user.eq_ignore_ascii_case("guest") => {
                                    OracleLoggedUser::User(user.to_string())
                                }
                                Some(_) => OracleLoggedUser::Rejected,
                                None => OracleLoggedUser::Unavailable,
                            }
                        }
                    }
                }
            }
        }
    })
    .await;
    outcome.unwrap_or(OracleLoggedUser::Unavailable)
}

async fn oracle_validated_auth_context(
    state: &AppState,
    headers: &HeaderMap,
    param_sid: Option<&str>,
) -> OracleValidatedAuthContext {
    let user = match oracle_logged_user(state, headers, param_sid).await {
        OracleLoggedUser::User(user) => user,
        OracleLoggedUser::Rejected => return OracleValidatedAuthContext::Rejected,
        OracleLoggedUser::Unavailable => return OracleValidatedAuthContext::Unavailable,
    };
    match load_auth_context_for_user(
        &state.pool,
        &user,
        &state.config.site_name,
        "api-token",
        None,
    )
    .await
    {
        Ok(auth) => OracleValidatedAuthContext::Authenticated(auth),
        Err(error) => {
            tracing::warn!(error = %error, "oracle-validated report principal could not be loaded");
            OracleValidatedAuthContext::Unavailable
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProfitPreflightAuthorization {
    ProvenInScope,
    UnprovenScope,
    Denied,
    Unavailable,
}

fn classify_profit_preflight_authorization(
    outcome: Result<ProfitAuthOutcome, EngineError>,
) -> ProfitPreflightAuthorization {
    match outcome {
        Ok(ProfitAuthOutcome::Unrestricted | ProfitAuthOutcome::CompanyOnlySafe) => {
            ProfitPreflightAuthorization::ProvenInScope
        }
        Ok(ProfitAuthOutcome::Fallback(_)) => ProfitPreflightAuthorization::UnprovenScope,
        Err(EngineError::Permission(_) | EngineError::Validation(_)) => {
            ProfitPreflightAuthorization::Denied
        }
        Err(_) => ProfitPreflightAuthorization::Unavailable,
    }
}

async fn gross_profit_preflight_authorized(
    state: &AppState,
    auth: &AuthContext,
    report_name: &str,
    filter_map: &Map<String, Value>,
) -> ProfitPreflightAuthorization {
    let company = get_filter_str(filter_map, "company").unwrap_or_default();
    let from_date = get_filter_str(filter_map, "from_date").unwrap_or_default();
    let to_date = get_filter_str(filter_map, "to_date").unwrap_or_default();
    let link_filters = collect_link_filters(filter_map);
    classify_profit_preflight_authorization(
        authorize_profit_request_for_report(
            &state.pool,
            auth,
            report_name,
            &company,
            &from_date,
            &to_date,
            &link_filters,
            false,
        )
        .await,
    )
}

async fn gross_profit_fallback_capacity(
    state: &AppState,
    uri: &Uri,
    headers: &HeaderMap,
    body_bytes: &Bytes,
    authenticated_auth: Option<&AuthContext>,
) -> Option<(Response, &'static str)> {
    if uri.path() != "/api/method/frappe.desk.query_report.run" {
        return None;
    }
    if headers
        .get("x-frappe-site-name")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|site| !site.is_empty())
        .is_some_and(|site| !site.eq_ignore_ascii_case(&state.config.site_name))
    {
        return None;
    }
    if report_body_is_uninspectable(headers, body_bytes) {
        return Some((
            gross_profit_capacity_response(state.oracle_admission.retry_after_seconds(), true),
            GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON,
        ));
    }
    let mut params = extract_frappe_params(uri, headers, body_bytes);
    if is_multipart_form_data(headers) && !body_bytes.is_empty() {
        let Some(raw_ct) = headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
        else {
            return Some((
                gross_profit_capacity_response(state.oracle_admission.retry_after_seconds(), true),
                GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON,
            ));
        };
        let Some(mp_fields) = parse_multipart_form_fields(raw_ct, body_bytes) else {
            return Some((
                gross_profit_capacity_response(state.oracle_admission.retry_after_seconds(), true),
                GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON,
            ));
        };
        for (k, v) in mp_fields {
            params.insert(k, v);
        }
    }
    let report_name = params.get("report_name").and_then(Value::as_str)?;
    if !matches!(report_name, "Gross Profit" | "Fast Gross Profit") {
        return None;
    }
    let filters = parse_json_value(params.get("filters")).ok()?;
    let filter_map = normalize_filter_map(&filters).ok()?;
    if !gross_profit_detail_input_preflight_required(report_name, &filter_map) {
        return None;
    }

    let param_sid = param_str(&params, "sid");
    let has_oracle_checkable_credentials = extract_raw_sid(headers, param_sid.as_deref()).is_some()
        || has_non_session_auth_credentials(headers);
    let oracle_validation = if authenticated_auth.is_none() && has_oracle_checkable_credentials {
        Some(oracle_validated_auth_context(state, headers, param_sid.as_deref()).await)
    } else {
        None
    };
    let auth = if let Some(auth) = authenticated_auth {
        auth
    } else {
        match oracle_validation.as_ref() {
            Some(OracleValidatedAuthContext::Authenticated(auth)) => auth,
            Some(OracleValidatedAuthContext::Unavailable) => {
                return Some((
                    gross_profit_capacity_response(
                        state.oracle_admission.retry_after_seconds(),
                        true,
                    ),
                    GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON,
                ));
            }
            _ => return None,
        }
    };
    match gross_profit_preflight_authorized(state, auth, report_name, &filter_map).await {
        ProfitPreflightAuthorization::ProvenInScope => {}
        ProfitPreflightAuthorization::Denied => return None,
        ProfitPreflightAuthorization::UnprovenScope | ProfitPreflightAuthorization::Unavailable => {
            return Some((
                gross_profit_capacity_response(
                    state.oracle_admission.retry_after_seconds(),
                    true,
                ),
                GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON,
            ));
        }
    }

    match preflight_gross_profit_fallback(&state.scan_pool, report_name, &filter_map).await {
        Ok(GrossProfitFallbackPreflight::ExceedsBudget { .. }) => Some((
            gross_profit_capacity_response(state.oracle_admission.retry_after_seconds(), false),
            GROSS_PROFIT_INPUT_CAPACITY_REASON,
        )),
        Ok(GrossProfitFallbackPreflight::NotApplicable) => Some((
            gross_profit_capacity_response(state.oracle_admission.retry_after_seconds(), true),
            GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON,
        )),
        Ok(GrossProfitFallbackPreflight::WithinBudget { .. }) => None,
        Err(error) => {
            tracing::warn!(error = %error, "gross-profit fallback preflight failed");
            Some((
                gross_profit_capacity_response(state.oracle_admission.retry_after_seconds(), true),
                GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON,
            ))
        }
    }
}

fn rejection_as_static(rejection: &AdmissionRejection) -> &'static str {
    match rejection {
        AdmissionRejection::QueueFull => "oracle_admission_queue_full",
        AdmissionRejection::QueueTimeout => "oracle_admission_queue_timeout",
        AdmissionRejection::Closed => "oracle_admission_closed",
    }
}

fn oracle_admission_rejection_response(
    class: OracleAdmissionClass,
    rejection: &AdmissionRejection,
    retry_after_seconds: u64,
) -> Response {
    let retry_after = retry_after_seconds.to_string();
    let exception = match class {
        OracleAdmissionClass::PythonReport => "Python fallback report capacity is busy; retry later",
        OracleAdmissionClass::PythonStockWrite => "Python stock-write capacity is busy; retry later",
    };
    let body = serde_json::json!({
        "exc_type": "ServiceUnavailable",
        "exception": exception,
        "retry_after_seconds": retry_after_seconds,
        "admission_class": class.as_str(),
    });
    Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::RETRY_AFTER, retry_after.as_str())
        .header("X-Khitmee-Admission-Class", class.as_str())
        .header("X-Khitmee-Admission-Rejection", rejection.as_str())
        .header("X-Khitmee-Edge-Handler", "edge-admission")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn purchase_recovery_has_unsupported_params(params: &Map<String, Value>) -> bool {
    const UNSUPPORTED_KEYS: &[&str] = &[
        "limit_start",
        "order_by",
        "or_filters",
        "limit",
        "as_dict",
        "group_by",
        "expand",
        "debug",
        "parent",
    ];
    UNSUPPORTED_KEYS.iter().any(|k| params.contains_key(*k))
}

fn parse_purchase_recovery_query(
    path: &str,
    params: &Map<String, Value>,
) -> Option<PurchaseRecoveryQuery> {
    let decoded = url_decode(path);
    let trimmed = decoded.trim_end_matches('/');
    let rest = trimmed.strip_prefix("/api/resource/").unwrap_or("");
    let mut parts = rest.splitn(2, '/');
    let doctype = parts.next().unwrap_or("").to_string();
    let name = parts
        .next()
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let filters = match params.get("filters") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(v) => {
            let parsed = parse_json_value(Some(v)).ok()?;
            if parsed.is_null() { None } else { Some(parsed) }
        }
    };
    let fields = match params.get("fields") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(v) => {
            let parsed = parse_json_value(Some(v)).ok()?;
            let arr = parsed.as_array()?;
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(item.as_str()?.to_string());
            }
            Some(out)
        }
    };
    let limit_page_length = params
        .get("limit_page_length")
        .map(|_| param_usize(params, "limit_page_length", 20));
    Some(PurchaseRecoveryQuery {
        doctype,
        name,
        filters,
        fields,
        limit_page_length,
    })
}

// ---------------------------------------------------------------------------
// Loopback-Only Internal Parity API (`/internal/parity/{op}`)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ParityEnvelope {
    #[serde(default = "default_admin")]
    user: String,
    #[serde(default)]
    rollback: bool,
    #[serde(default)]
    payload: Value,
}

fn default_admin() -> String {
    "Administrator".to_string()
}

fn parity_authorized(
    config: &EdgeConfig,
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
) -> bool {
    if let Some(expected) = config.parity_token.as_deref() {
        return headers
            .get("x-khitmee-parity-token")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|tok| crate::auth::constant_time_eq(tok, expected));
    }
    peer.is_some_and(|addr| addr.ip().is_loopback())
}

async fn internal_parity_handler(
    State(state): State<AppState>,
    Path(op): Path<String>,
    req: Request,
) -> Response {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let headers = req.headers().clone();
    let uri = req.uri().clone();

    if !parity_authorized(&state.config, peer, &headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "internal parity endpoint requires loopback or valid token"})),
        )
            .into_response();
    }

    let body_bytes = match to_bytes(req.into_body(), state.config.max_body_bytes).await {
        Ok(b) => b,
        Err(_) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({"error": "body too large"})),
            )
                .into_response();
        }
    };
    let raw_val: Value = match serde_json::from_slice(&body_bytes) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": format!("invalid JSON: {e}")})),
            )
                .into_response();
        }
    };

    // Accept either wrapped `{user, rollback, payload}` OR flat request JSON with optional `user`/`rollback`.
    let (user, body_rollback, payload) = if raw_val.get("payload").is_some() {
        match serde_json::from_value::<ParityEnvelope>(raw_val) {
            Ok(env) => (env.user, env.rollback, env.payload),
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": e.to_string()})),
                )
                    .into_response();
            }
        }
    } else {
        let user = raw_val
            .get("user")
            .and_then(Value::as_str)
            .unwrap_or("Administrator")
            .to_string();
        let rb = raw_val
            .get("rollback")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        (user, rb, raw_val)
    };

    let header_rollback = headers
        .get("x-khitmee-parity-rollback")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let query_rollback = uri
        .query()
        .is_some_and(|q| q.split('&').any(|p| p == "rollback=1" || p == "rollback=true"));
    let rollback = body_rollback || header_rollback || query_rollback;

    if matches!(op.as_str(), "submit_sale" | "submit_transfer") && !rollback {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "internal voucher parity requires rollback"}))).into_response();
    }

    let auth: AuthContext = match load_auth_context_for_user(
        &state.pool,
        &user,
        &state.config.site_name,
        "internal-parity",
        None,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };

    let out = match op.as_str() {
        "submit_sale" => {
            let parsed: SubmitSaleRequest = match serde_json::from_value(payload) {
                Ok(v) => v,
                Err(e) => {
                    return (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()})))
                        .into_response();
                }
            };
            parity_snapshot_result(state.ledger.submit_sale_parity_rollback(&auth, &parsed).await)
        }
        "submit_transfer" => {
            let parsed: SubmitTransferRequest = match serde_json::from_value(payload) {
                Ok(v) => v,
                Err(e) => {
                    return (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()})))
                        .into_response();
                }
            };
            parity_snapshot_result(
                state
                    .ledger
                    .submit_transfer_parity_rollback(&auth, &parsed)
                    .await,
            )
        }
        "search_items" => {
            let parsed: SearchItemsRequest = match serde_json::from_value(payload) {
                Ok(v) => v,
                Err(e) => {
                    return (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()})))
                        .into_response();
                }
            };
            parity_json_result(state.read.search_items(&auth, &parsed).await)
        }
        "query_report" => {
            let parsed: QueryReportRequest = match serde_json::from_value(payload) {
                Ok(v) => v,
                Err(e) => {
                    return (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()})))
                        .into_response();
                }
            };
            parity_json_result(state.profit.run_query_report(&auth, &parsed).await)
        }
        "invalidate_catalog" => {
            state.read.invalidate_catalog().await;
            (StatusCode::OK, Json(json!({"handled": true, "ok": true})))
        }
        other => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("unknown parity op: {other}")})),
        ),
    };
    out.into_response()
}

fn parity_snapshot_result(
    res: Result<EngineOutcome<khitmee_proto::wire::ParityVoucherSnapshot>, EngineError>,
) -> (StatusCode, Json<Value>) {
    match res {
        Ok(EngineOutcome::Handled(snap)) => (
            StatusCode::OK,
            Json(serde_json::to_value(snap).unwrap_or_else(|_| json!({}))),
        ),
        Ok(EngineOutcome::Fallback(reason)) => (
            StatusCode::OK,
            Json(json!({
                "response": Value::Null,
                "status_code": 200,
                "handled_by": "fallback",
                "fallback_reason": reason.code(),
                "tables": {}
            })),
        ),
        Err(err) => {
            let resp = engine_error_to_response(err);
            let status = resp.status();
            (
                status,
                Json(json!({
                    "response": Value::Null,
                    "status_code": status.as_u16(),
                    "handled_by": "rust",
                    "fallback_reason": Value::Null,
                    "tables": {}
                })),
            )
        }
    }
}

fn parity_json_result<T: serde::Serialize>(
    res: Result<EngineOutcome<T>, EngineError>,
) -> (StatusCode, Json<Value>) {
    match res {
        Ok(EngineOutcome::Handled(val)) => (
            StatusCode::OK,
            Json(json!({"handled": true, "result": val})),
        ),
        Ok(EngineOutcome::Fallback(reason)) => (
            StatusCode::OK,
            Json(json!({"handled": false, "fallback_reason": reason.code()})),
        ),
        Err(err) => {
            let resp = engine_error_to_response(err);
            let status = resp.status();
            (
                status,
                Json(json!({"handled": true, "error_status": status.as_u16()})),
            )
        }
    }
}

/// Helper kept for deterministic unit tests inspecting parsed query/form dicts.
#[allow(dead_code)]
fn _unused_map_guard(_: HashMap<String, String>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get as axum_get, post as axum_post};
    use khitmee_core::DirectLedgerEngine;
    use khitmee_profit::DirectProfitEngine;
    use khitmee_proto::StockLockProtocol;
    use khitmee_read::DirectReadEngine;
    use sqlx::mysql::MySqlPoolOptions;
    use tower::ServiceExt;

    fn test_app_state(oracle_url: String) -> AppState {
        let pool = MySqlPoolOptions::new()
            .connect_lazy("mysql://u:p@127.0.0.1:1/db")
            .unwrap();
        let cfg = Arc::new(EdgeConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            edge_socket: None,
            site_name: "bench-loadtest.localhost".to_string(),
            db_name: "db".to_string(),
            db_url: "mysql://u:p@127.0.0.1:1/db".to_string(),
            db_socket: None,
            redis_cache_url: "redis://127.0.0.1:6379/0".to_string(),
            oracle_url,
            sites_dir: std::path::PathBuf::from("."),
            db_pool_max: 4,
            db_scan_pool_max: 1,
            db_maintenance_pool_max: 3,
            stock_lock_protocol: StockLockProtocol::Legacy,
            fastpath_bin_first: false,
            background_sales_enabled: false,
            ignore_csrf: false,
            scheduler_enabled: false,
            scheduler_only: false,
            scheduler_interval_secs: 60,
            parity_internal_enabled: false,
            parity_token: None,
            max_body_bytes: 1024 * 1024,
            search_only: false,
            oracle_report_permits: 1,
            oracle_report_queue: 1,
            oracle_report_queue_timeout_secs: 2,
            oracle_stock_write_permits: 1,
            oracle_stock_write_queue: 8,
            oracle_stock_write_queue_timeout_secs: 30,
            stock_coordination_ms: 0,
            oracle_admission_retry_after_secs: 5,
        });
        AppState {
            oracle_admission: Arc::new(OracleAdmission::from_config(&cfg)),
            config: cfg,
            pool: pool.clone(),
            scan_pool: pool.clone(),
            ledger: Arc::new(DirectLedgerEngine::new(
                pool.clone(),
                StockLockProtocol::Legacy,
            )),
            read: Arc::new(DirectReadEngine::new(pool.clone())),
            profit: Arc::new(DirectProfitEngine::new(pool)),
            http_client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            metrics: Arc::new(EdgeMetrics::default()),
            db_transport: "tcp",
        }
    }

    fn gross_profit_report_body(report_name: &str, group_by: &str) -> Bytes {
        Bytes::from(
            json!({
                "report_name": report_name,
                "filters": {
                    "company": "Khitmee Distribution",
                    "from_date": "2025-01-01",
                    "to_date": "2025-01-31",
                    "group_by": group_by
                },
                "ignore_prepared_report": true
            })
            .to_string(),
        )
    }

    fn json_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers
    }

    #[test]
    fn parses_both_json_and_form_encoded_submit_sale() {
        let uri: Uri = "/api/method/khitmee_ops.api.vouchers.submit_sale".parse().unwrap();

        // 1. JSON body (k6 style)
        let mut h_json = HeaderMap::new();
        h_json.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let b_json = Bytes::from(
            json!({
                "client_voucher_id": "v-1",
                "warehouse": "Shop 1 - KMD",
                "customer": "KM-CUST-0001",
                "price_list": "Standard Selling",
                "items": [{"item_code": "KM-00001", "qty": 2}],
                "override_rate": true
            })
            .to_string(),
        );
        let p1 = extract_frappe_params(&uri, &h_json, &b_json);
        let s1 = parse_submit_sale(&p1).unwrap();
        assert_eq!(s1.client_voucher_id, "v-1");
        assert!(s1.override_rate);
        assert_eq!(s1.items.len(), 1);
        assert_eq!(s1.items[0].item_code, "KM-00001");

        // 2. Form-urlencoded with stringified JSON `items` (Frappe Desk style)
        let mut h_form = HeaderMap::new();
        h_form.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        let b_form = Bytes::from(
            "client_voucher_id=v-2&warehouse=Shop+1+-+KMD&customer=KM-CUST-0001&price_list=Standard+Selling&items=%5B%7B%22item_code%22%3A%22KM-00002%22%2C%22qty%22%3A3%7D%5D",
        );
        let p2 = extract_frappe_params(&uri, &h_form, &b_form);
        let s2 = parse_submit_sale(&p2).unwrap();
        assert_eq!(s2.client_voucher_id, "v-2");
        assert_eq!(s2.warehouse, "Shop 1 - KMD");
        assert_eq!(s2.items[0].item_code, "KM-00002");
        assert_eq!(s2.items[0].qty, Decimal::from(3));
    }

    #[test]
    fn urlencoded_params_preserve_lossy_and_duplicate_semantics() {
        let uri: Uri = "/api/method/x?dup=first&dup=last&bad=%ff%xx%25+&plus=a+b"
            .parse()
            .unwrap();
        let params = extract_frappe_params(&uri, &HeaderMap::new(), &Bytes::new());
        assert_eq!(params.get("dup").and_then(Value::as_str), Some("first"));
        assert_eq!(params.get("bad").and_then(Value::as_str), Some("�%xx% "));
        assert_eq!(params.get("plus").and_then(Value::as_str), Some("a b"));

        let mut h_form = HeaderMap::new();
        h_form.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        let form_params = extract_frappe_params(
            &uri,
            &h_form,
            &Bytes::from_static(b"dup=form1&dup=form2"),
        );
        assert_eq!(form_params.get("dup").and_then(Value::as_str), Some("form1"));
        assert_eq!(form_params.get("plus").and_then(Value::as_str), Some("a b"));

        let mut h_json = HeaderMap::new();
        h_json.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let json_params = extract_frappe_params(&uri, &h_json, &Bytes::from_static(b"{\"dup\":\"json\"}"));
        assert_eq!(json_params.get("dup").and_then(Value::as_str), Some("json"));
        assert_eq!(json_params.get("plus").and_then(Value::as_str), Some("a b"));
    }

    #[test]
    fn frappe_error_status_codes_match_contract() {
        assert_eq!(csrf_error_response().status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            engine_error_to_response(EngineError::Permission("denied".into())).status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            engine_error_to_response(EngineError::Validation("bad qty".into())).status(),
            StatusCode::EXPECTATION_FAILED
        );
        assert_eq!(
            engine_error_to_response(EngineError::Conflict {
                code: "idempotency_conflict".into(),
                message: "dup".into()
            })
            .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            engine_error_to_response(EngineError::RateLimited {
                code: "queue_full".into(),
                message: "busy".into(),
                retry_after_seconds: 2
            })
            .status(),
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn direct_proxy_and_fail_closed_fallback_forward_exact_request_to_oracle() {
        // Spin up a real local mock ERPNext Oracle HTTP server.
        let mock_oracle = Router::new().route(
            "/api/method/login",
            axum_post(|headers: HeaderMap, body: Bytes| async move {
                let site = headers
                    .get("x-frappe-site-name")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let echoed = String::from_utf8_lossy(&body).to_string();
                let content_length = headers
                    .get(http::header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let content_length_count = headers
                    .get_all(http::header::CONTENT_LENGTH)
                    .iter()
                    .count();
                (
                    StatusCode::OK,
                    [("set-cookie", "sid=mock-sid; Path=/")],
                    Json(json!({
                        "message": "Logged In",
                        "site": site,
                        "body": echoed,
                        "content_length": content_length,
                        "content_length_count": content_length_count,
                    })),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, mock_oracle).await.unwrap();
        });

        let pool = MySqlPoolOptions::new()
            .connect_lazy("mysql://u:p@127.0.0.1:3306/db")
            .unwrap();
        let cfg = Arc::new(EdgeConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            edge_socket: None,
            site_name: "bench-loadtest.localhost".to_string(),
            db_name: "db".to_string(),
            db_url: "mysql://u:p@127.0.0.1:3306/db".to_string(),
            db_socket: None,
            redis_cache_url: "redis://127.0.0.1:6379/0".to_string(),
            oracle_url: format!("http://{addr}"),
            sites_dir: std::path::PathBuf::from("."),
            db_pool_max: 4,
            db_scan_pool_max: 1,
            db_maintenance_pool_max: 3,
            stock_lock_protocol: StockLockProtocol::Legacy,
            fastpath_bin_first: false,
            background_sales_enabled: false,
            ignore_csrf: false,
            scheduler_enabled: false,
            scheduler_only: false,
            scheduler_interval_secs: 60,
            parity_internal_enabled: true,
            parity_token: Some("secret-parity".to_string()),
            max_body_bytes: 64,
            search_only: false,
            oracle_report_permits: 1,
            oracle_report_queue: 1,
            oracle_report_queue_timeout_secs: 30,
            oracle_stock_write_permits: 1,
            oracle_stock_write_queue: 8,
            oracle_stock_write_queue_timeout_secs: 30,
            stock_coordination_ms: 0,
            oracle_admission_retry_after_secs: 5,
        });
        let state = AppState {
            oracle_admission: Arc::new(crate::oracle_admission::OracleAdmission::from_config(&cfg)),
            config: cfg,
            pool: pool.clone(),
            scan_pool: pool.clone(),
            ledger: Arc::new(DirectLedgerEngine::new(
                pool.clone(),
                StockLockProtocol::Legacy,
            )),
            read: Arc::new(DirectReadEngine::new(pool.clone())),
            profit: Arc::new(DirectProfitEngine::new(pool)),
            http_client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            metrics: Arc::new(EdgeMetrics::default()),
            db_transport: "tcp",
        };
        let app = build_router(state.clone());

        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/method/login")
            .header(http::header::CONTENT_TYPE, "application/json")
            .header(http::header::CONTENT_LENGTH, "32")
            .body(Body::from(r#"{"usr":"cashier","pwd":"secret"}"#))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get("x-khitmee-handled-by")
                .and_then(|v| v.to_str().ok()),
            Some("oracle-proxy")
        );
        assert_eq!(
            resp.headers()
                .get("set-cookie")
                .and_then(|v| v.to_str().ok()),
            Some("sid=mock-sid; Path=/")
        );
        let bytes = to_bytes(resp.into_body(), 65536).await.unwrap();
        let parsed: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed["site"], "bench-loadtest.localhost");
        assert_eq!(parsed["message"], "Logged In");
        assert_eq!(parsed["content_length"], "32");
        assert_eq!(parsed["content_length_count"], 1);

        let oversized = Request::builder()
            .method(Method::POST)
            .uri("/api/method/login")
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(Body::from(vec![b'x'; 65]))
            .unwrap();
        let resp = app.oneshot(oversized).await.unwrap();
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let bytes = to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(&bytes[..], b"Request body too large");

        let snapshot = state.metrics.snapshot();
        assert_eq!(snapshot.direct_proxy_total, 1);
        assert_eq!(snapshot.errors_total, 1);
    }

    #[tokio::test]
    async fn gross_profit_capacity_response_is_controlled_503() {
        let response = gross_profit_capacity_response(7, false);
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response
                .headers()
                .get(http::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok()),
            Some("7")
        );
        assert_eq!(
            response
                .headers()
                .get("x-khitmee-edge-handler")
                .and_then(|value| value.to_str().ok()),
            Some("edge-capacity")
        );
        assert_eq!(
            response
                .headers()
                .get("x-khitmee-capacity-rejection")
                .and_then(|value| value.to_str().ok()),
            Some(GROSS_PROFIT_INPUT_CAPACITY_REASON)
        );
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["exc_type"], json!("ServiceUnavailable"));
        assert!(body.get("input_rows").is_none());
        assert_eq!(body["input_row_budget"], json!(35_000));
    }

    #[tokio::test]
    async fn multipart_report_requests_fail_closed_before_shape_extraction() {
        let state = test_app_state("http://127.0.0.1:1".to_string());
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("multipart/form-data; boundary=----abc"),
        );
        headers.insert(
            http::header::AUTHORIZATION,
            HeaderValue::from_static("token key:secret"),
        );
        let uri: Uri = "/api/method/frappe.desk.query_report.run?report_name=Some%20Other%20Report"
            .parse()
            .unwrap();
        let malformed_body = Bytes::from_static(b"not-a-valid-multipart-payload");

        let Some((response, reason)) =
            gross_profit_fallback_capacity(&state, &uri, &headers, &malformed_body, None).await
        else {
            panic!("malformed multipart report request must not reach the oracle uninspected");
        };
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(reason, GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON);
        assert_eq!(
            response
                .headers()
                .get("x-khitmee-capacity-rejection")
                .and_then(|value| value.to_str().ok()),
            Some(GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON)
        );
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let response_body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(response_body["exc_type"], json!("ServiceUnavailable"));
        assert!(response_body.get("input_rows").is_none());

        headers.insert(
            http::header::AUTHORIZATION,
            HeaderValue::from_static("token invalid:invalid"),
        );
        let Some((response, _)) =
            gross_profit_fallback_capacity(&state, &uri, &headers, &malformed_body, None).await
        else {
            panic!("malformed multipart report request must not depend on credential validity");
        };
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

        let unrelated_multipart = Bytes::from_static(
            b"------abc\r\nContent-Disposition: form-data; name=\"report_name\"\r\n\r\nGeneral Ledger\r\n------abc--\r\n",
        );
        assert!(
            gross_profit_fallback_capacity(&state, &uri, &headers, &unrelated_multipart, None)
                .await
                .is_none(),
            "valid multipart request for unrelated report must pass through to oracle"
        );

        let disguised_gp_multipart = Bytes::from_static(
            b"------abc\r\nContent-Disposition: form-data; name=\"report_name\"\r\n\r\nGross Profit\r\n------abc\r\nContent-Disposition: form-data; name=\"filters\"\r\n\r\n{\"company\":\"Demo\"}\r\n------abc--\r\n",
        );
        let Some((gp_response, _)) = gross_profit_fallback_capacity(
            &state,
            &uri,
            &headers,
            &disguised_gp_multipart,
            None,
        )
        .await
        else {
            panic!("multipart Gross Profit overriding query report_name must not bypass preflight");
        };
        assert_eq!(gp_response.status(), StatusCode::SERVICE_UNAVAILABLE);

        let duplicate_field_multipart = Bytes::from_static(
            b"------abc\r\nContent-Disposition: form-data; name=\"report_name\"\r\n\r\nGross Profit\r\n------abc\r\nContent-Disposition: form-data; name=\"report_name\"\r\n\r\nGeneral Ledger\r\n------abc--\r\n",
        );
        let Some((dup_response, _)) = gross_profit_fallback_capacity(
            &state,
            &uri,
            &headers,
            &duplicate_field_multipart,
            None,
        )
        .await
        else {
            panic!("duplicate multipart fields must fail closed as uninspectable");
        };
        assert_eq!(dup_response.status(), StatusCode::SERVICE_UNAVAILABLE);

        let rfc5987_multipart = Bytes::from_static(
            b"------abc\r\nContent-Disposition: form-data; name=\"other\"; name*=UTF-8''report_name\r\n\r\nGross Profit\r\n------abc--\r\n",
        );
        let Some((ext_response, _)) = gross_profit_fallback_capacity(
            &state,
            &uri,
            &headers,
            &rfc5987_multipart,
            None,
        )
        .await
        else {
            panic!("extended disposition parameters must fail closed as uninspectable");
        };
        assert_eq!(ext_response.status(), StatusCode::SERVICE_UNAVAILABLE);

        let mixed_newline_gp = Bytes::from_static(
            b"------abc\r\nContent-Disposition: form-data; name=\"report_name\"\r\n\r\nGross Profit\n------abc\r\nContent-Disposition: form-data; name=\"filters\"\r\n\r\n{\"company\":\"Demo\"}\r\n------abc--\r\n",
        );
        let Some((mixed_response, _)) = gross_profit_fallback_capacity(
            &state,
            &uri,
            &headers,
            &mixed_newline_gp,
            None,
        )
        .await
        else {
            panic!("mixed LF/CRLF multipart Gross Profit must not bypass preflight");
        };
        assert_eq!(mixed_response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn uninspectable_report_body_classification_is_conservative() {
        let mut headers = HeaderMap::new();
        assert!(!report_body_is_uninspectable(&headers, &Bytes::new()));
        assert!(!report_body_is_uninspectable(
            &headers,
            &Bytes::from_static(b"report_name=Gross%20Profit")
        ));

        headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        assert!(!report_body_is_uninspectable(
            &headers,
            &Bytes::from_static(br#"{"report_name":"Gross Profit"}"#)
        ));
        assert!(report_body_is_uninspectable(
            &headers,
            &Bytes::from_static(br#"{"report_name":"Gross Profit""#)
        ));
        assert!(report_body_is_uninspectable(
            &headers,
            &Bytes::from_static(br#"["Gross Profit"]"#)
        ));

        headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        assert!(!report_body_is_uninspectable(
            &headers,
            &Bytes::from_static(b"report_name=Gross%20Profit")
        ));
        assert!(report_body_is_uninspectable(
            &headers,
            &Bytes::from(vec![0xff, 0xfe])
        ));

        for content_type in [
            "multipart/form-data; boundary=----abc",
            "application/octet-stream",
            "text/plain",
        ] {
            headers.insert(
                http::header::CONTENT_TYPE,
                HeaderValue::from_str(content_type).unwrap(),
            );
            assert!(report_body_is_uninspectable(
                &headers,
                &Bytes::from_static(b"report_name=Gross%20Profit")
            ));
        }
    }

    #[test]
    fn gross_profit_detail_input_preflight_matches_execution_shape() {
        for group_by in ["Warehouse", "Monthly"] {
            let filters = json!({"group_by": group_by});
            let filter_map = filters.as_object().unwrap();
            assert!(!gross_profit_detail_input_preflight_required(
                "Fast Gross Profit",
                filter_map
            ));
            assert!(gross_profit_detail_input_preflight_required(
                "Gross Profit",
                filter_map
            ));
        }

        let invoice = json!({"group_by": "Invoice"});
        assert!(gross_profit_detail_input_preflight_required(
            "Fast Gross Profit",
            invoice.as_object().unwrap()
        ));
        let paged_invoice = json!({"group_by": "Invoice", "invoice_page": 1});
        assert!(!gross_profit_detail_input_preflight_required(
            "Fast Gross Profit",
            paged_invoice.as_object().unwrap()
        ));
        let item_code = json!({"group_by": "Item Code"});
        assert!(gross_profit_detail_input_preflight_required(
            "Fast Gross Profit",
            item_code.as_object().unwrap()
        ));
    }

    #[test]
    fn profit_preflight_scope_requires_proven_visibility() {
        assert_eq!(
            classify_profit_preflight_authorization(Ok(ProfitAuthOutcome::Unrestricted)),
            ProfitPreflightAuthorization::ProvenInScope
        );
        assert_eq!(
            classify_profit_preflight_authorization(Ok(ProfitAuthOutcome::CompanyOnlySafe)),
            ProfitPreflightAuthorization::ProvenInScope
        );
        assert_eq!(
            classify_profit_preflight_authorization(Ok(ProfitAuthOutcome::Fallback(
                FallbackReason::RestrictedUserPermissions
            ))),
            ProfitPreflightAuthorization::UnprovenScope
        );
        assert_eq!(
            classify_profit_preflight_authorization(Err(EngineError::Permission(
                "denied".to_string()
            ))),
            ProfitPreflightAuthorization::Denied
        );
        assert_eq!(
            classify_profit_preflight_authorization(Err(EngineError::Internal(
                "unavailable".to_string()
            ))),
            ProfitPreflightAuthorization::Unavailable
        );
    }

    #[test]
    fn non_session_frappe_auth_headers_count_as_credentials() {
        let mut headers = HeaderMap::new();
        assert!(!has_non_session_auth_credentials(&headers));
        for value in [
            "token key:secret",
            "Basic a2V5OnNlY3JldA==",
            "Bearer oauth-access-token",
        ] {
            headers.insert(http::header::AUTHORIZATION, HeaderValue::from_static(value));
            assert!(has_non_session_auth_credentials(&headers));
        }
        headers.insert(
            http::header::AUTHORIZATION,
            HeaderValue::from_static("malformed"),
        );
        assert!(!has_non_session_auth_credentials(&headers));
    }

    #[tokio::test]
    async fn token_fast_warehouse_issue_month_bypasses_detail_input_preflight() {
        let state = test_app_state("http://127.0.0.1:1".to_string());
        let mut headers = json_headers();
        headers.insert(
            http::header::AUTHORIZATION,
            HeaderValue::from_static("token key:secret"),
        );
        let uri: Uri = "/api/method/frappe.desk.query_report.run".parse().unwrap();
        let body = gross_profit_report_body("Fast Gross Profit", "Warehouse");

        assert!(
            gross_profit_fallback_capacity(&state, &uri, &headers, &body, None)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn site_mismatch_report_bypasses_local_preflight_validation() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let logged_user_calls = Arc::new(AtomicUsize::new(0));
        let mock_oracle = Router::new().route(
            "/api/method/frappe.auth.get_logged_user",
            axum_get({
                let logged_user_calls = Arc::clone(&logged_user_calls);
                move || {
                    let logged_user_calls = Arc::clone(&logged_user_calls);
                    async move {
                        logged_user_calls.fetch_add(1, AtomicOrdering::SeqCst);
                        Json(json!({"message": "Administrator"}))
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, mock_oracle).await.unwrap();
        });

        let state = test_app_state(format!("http://{addr}"));
        let mut headers = json_headers();
        headers.insert(
            http::header::AUTHORIZATION,
            HeaderValue::from_static("token key:secret"),
        );
        headers.insert("x-frappe-site-name", HeaderValue::from_static("other.localhost"));
        let uri: Uri = "/api/method/frappe.desk.query_report.run".parse().unwrap();
        let body = gross_profit_report_body("Gross Profit", "Warehouse");

        assert!(
            gross_profit_fallback_capacity(&state, &uri, &headers, &body, None)
                .await
                .is_none()
        );
        assert_eq!(logged_user_calls.load(AtomicOrdering::SeqCst), 0);
    }

    #[tokio::test]
    async fn report_credentials_are_oracle_validated_before_capacity_decision() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let logged_user_calls = Arc::new(AtomicUsize::new(0));
        let mock_oracle = Router::new()
            .route(
                "/api/method/frappe.auth.get_logged_user",
                axum_get({
                    let logged_user_calls = Arc::clone(&logged_user_calls);
                    move |headers: HeaderMap,
                          query: axum::extract::Query<std::collections::HashMap<String, String>>| {
                        let logged_user_calls = Arc::clone(&logged_user_calls);
                        async move {
                            logged_user_calls.fetch_add(1, AtomicOrdering::SeqCst);
                            let valid_cookie_session = headers
                                .get_all(http::header::COOKIE)
                                .iter()
                                .filter_map(|value| value.to_str().ok())
                                .any(|cookie| cookie.split(';').any(|part| part.trim() == "sid=valid-redis"));
                            let valid_param_session = query
                                .get("sid")
                                .is_some_and(|sid| sid == "valid-redis-param");
                            let valid_session = valid_cookie_session || valid_param_session;
                            let unavailable_validation = headers
                                .get(http::header::AUTHORIZATION)
                                .and_then(|value| value.to_str().ok())
                                == Some("token unavailable:trigger");
                            if valid_session {
                                (StatusCode::OK, Json(json!({"message": "Administrator"})))
                            } else if unavailable_validation {
                                (
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    Json(json!({"message": "validation unavailable"})),
                                )
                            } else {
                                (StatusCode::UNAUTHORIZED, Json(json!({"message": "Guest"})))
                            }
                        }
                    }
                }),
            )
            .route(
                "/api/method/frappe.desk.query_report.run",
                axum_post(|| async { (StatusCode::UNAUTHORIZED, "authentication required") }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, mock_oracle).await.unwrap();
        });

        let state = test_app_state(format!("http://{addr}"));
        let uri: Uri = "/api/method/frappe.desk.query_report.run".parse().unwrap();
        let method = Method::POST;
        let body = gross_profit_report_body("Gross Profit", "Warehouse");

        let mut token_headers = json_headers();
        token_headers.insert(
            http::header::AUTHORIZATION,
            HeaderValue::from_static("token invalid:invalid"),
        );
        let (response, _, _) = proxy_fallback(
            &state,
            FallbackReason::UnauthenticatedOrSessionMiss,
            &method,
            &uri,
            &token_headers,
            body.clone(),
            None,
            Instant::now(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(
            response
                .headers()
                .get("x-khitmee-capacity-rejection")
                .is_none()
        );
        assert_eq!(logged_user_calls.load(AtomicOrdering::SeqCst), 1);
        drop(response);

        let mut invalid_sid_headers = json_headers();
        invalid_sid_headers.insert(
            http::header::COOKIE,
            HeaderValue::from_static("sid=invalid"),
        );
        let (response, _, _) = proxy_fallback(
            &state,
            FallbackReason::UnauthenticatedOrSessionMiss,
            &method,
            &uri,
            &invalid_sid_headers,
            body.clone(),
            None,
            Instant::now(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(
            response
                .headers()
                .get("x-khitmee-capacity-rejection")
                .is_none()
        );
        assert_eq!(logged_user_calls.load(AtomicOrdering::SeqCst), 2);
        drop(response);

        let mut valid_sid_headers = json_headers();
        valid_sid_headers.insert(
            http::header::COOKIE,
            HeaderValue::from_static("sid=valid-redis"),
        );
        let mut unparseable_date_report: Value = serde_json::from_slice(&body).unwrap();
        unparseable_date_report["filters"]["from_date"] = json!("not-a-date");
        let unparseable_date_body = Bytes::from(unparseable_date_report.to_string());
        let (response, _, _) = proxy_fallback(
            &state,
            FallbackReason::UnauthenticatedOrSessionMiss,
            &method,
            &uri,
            &valid_sid_headers,
            unparseable_date_body,
            None,
            Instant::now(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response
                .headers()
                .get("x-khitmee-capacity-rejection")
                .and_then(|value| value.to_str().ok()),
            Some(GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON)
        );
        assert_eq!(logged_user_calls.load(AtomicOrdering::SeqCst), 3);
        drop(response);

        let mut unavailable_headers = json_headers();
        unavailable_headers.insert(
            http::header::AUTHORIZATION,
            HeaderValue::from_static("token unavailable:trigger"),
        );
        let (response, _, _) = proxy_fallback(
            &state,
            FallbackReason::UnauthenticatedOrSessionMiss,
            &method,
            &uri,
            &unavailable_headers,
            body.clone(),
            None,
            Instant::now(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response
                .headers()
                .get("x-khitmee-capacity-rejection")
                .and_then(|value| value.to_str().ok()),
            Some(GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON)
        );
        assert_eq!(logged_user_calls.load(AtomicOrdering::SeqCst), 4);
        drop(response);

        let param_sid_uri: Uri = "/api/method/frappe.desk.query_report.run?sid=valid-redis-param"
            .parse()
            .unwrap();
        let param_sid_headers = json_headers();
        let (response, _, _) = proxy_fallback(
            &state,
            FallbackReason::UnauthenticatedOrSessionMiss,
            &method,
            &param_sid_uri,
            &param_sid_headers,
            body,
            None,
            Instant::now(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response
                .headers()
                .get("x-khitmee-capacity-rejection")
                .and_then(|value| value.to_str().ok()),
            Some(GROSS_PROFIT_PREFLIGHT_CAPACITY_REASON)
        );
        assert_eq!(logged_user_calls.load(AtomicOrdering::SeqCst), 5);
    }

    #[test]
    fn fast_invoice_pages_remain_bounded_when_fallback_is_needed() {
        let filters = serde_json::json!({
            "group_by": "Invoice",
            "invoice_page": 1
        });
        assert!(is_bounded_fast_invoice_page(
            "Fast Gross Profit",
            filters.as_object().unwrap()
        ));
        assert!(!is_bounded_fast_invoice_page(
            "Gross Profit",
            filters.as_object().unwrap()
        ));
        for value in [Value::Null, Value::String(String::new())] {
            let mut object = filters.as_object().unwrap().clone();
            object.insert("invoice_page".to_string(), value);
            assert!(!is_bounded_fast_invoice_page("Fast Gross Profit", &object));
        }
        let mut object = filters.as_object().unwrap().clone();
        object.insert("group_by".to_string(), Value::String("Warehouse".to_string()));
        assert!(!is_bounded_fast_invoice_page("Fast Gross Profit", &object));
    }

    #[test]
    fn scientific_notation_and_voucher_id_length_enforced() {
        assert_eq!(
            parse_decimal(&Value::String("1e-3".to_string())),
            Some(Decimal::new(1, 3))
        );
        assert_eq!(
            parse_decimal(&serde_json::json!(1e-3)),
            Some(Decimal::new(1, 3))
        );
        let too_long = "x".repeat(141);
        assert!(validate_client_voucher_id(&too_long).is_err());
        let exact_max = "x".repeat(140);
        assert!(validate_client_voucher_id(&exact_max).is_ok());

        let err_resp = engine_error_to_response(EngineError::Validation("bad".into()));
        assert_eq!(
            err_resp
                .headers()
                .get("x-khitmee-edge-handler")
                .and_then(|v| v.to_str().ok()),
            Some("rust")
        );
    }

    #[tokio::test]
    async fn site_isolation_multipart_and_packing_rates_fall_back() {
        let mock_oracle = Router::new().fallback(any(|| async {
            (StatusCode::OK, Json(json!({"message": "oracle-handled"})))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, mock_oracle).await.unwrap();
        });

        let pool = MySqlPoolOptions::new()
            .connect_lazy("mysql://u:p@127.0.0.1:3306/db")
            .unwrap();
        let cfg = Arc::new(EdgeConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            edge_socket: None,
            site_name: "bench-loadtest.localhost".to_string(),
            db_name: "db".to_string(),
            db_url: "mysql://u:p@127.0.0.1:3306/db".to_string(),
            db_socket: None,
            redis_cache_url: "redis://127.0.0.1:6379/0".to_string(),
            oracle_url: format!("http://{addr}"),
            sites_dir: std::path::PathBuf::from("."),
            db_pool_max: 4,
            db_scan_pool_max: 1,
            db_maintenance_pool_max: 3,
            stock_lock_protocol: StockLockProtocol::Legacy,
            fastpath_bin_first: false,
            background_sales_enabled: false,
            ignore_csrf: false,
            scheduler_enabled: false,
            scheduler_only: false,
            scheduler_interval_secs: 60,
            parity_internal_enabled: true,
            parity_token: Some("secret-parity".to_string()),
            max_body_bytes: 1024 * 1024,
            search_only: false,
            oracle_report_permits: 1,
            oracle_report_queue: 1,
            oracle_report_queue_timeout_secs: 30,
            oracle_stock_write_permits: 1,
            oracle_stock_write_queue: 8,
            oracle_stock_write_queue_timeout_secs: 30,
            stock_coordination_ms: 0,
            oracle_admission_retry_after_secs: 5,
        });
        let state = AppState {
            oracle_admission: Arc::new(crate::oracle_admission::OracleAdmission::from_config(&cfg)),
            config: cfg,
            pool: pool.clone(),
            scan_pool: pool.clone(),
            ledger: Arc::new(DirectLedgerEngine::new(
                pool.clone(),
                StockLockProtocol::Legacy,
            )),
            read: Arc::new(DirectReadEngine::new(pool.clone())),
            profit: Arc::new(DirectProfitEngine::new(pool)),
            http_client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            metrics: Arc::new(EdgeMetrics::default()),
            db_transport: "tcp",
        };

        // 1. Forbidden live site `khitmee.localhost` -> HTTP 403
        let req_forbidden = Request::builder()
            .method(Method::GET)
            .uri("/api/method/khitmee_ops.api.search.search_items?q=abc")
            .header("x-frappe-site-name", "khitmee.localhost")
            .body(Body::empty())
            .unwrap();
        let resp_forbidden = build_router(state.clone()).oneshot(req_forbidden).await.unwrap();
        assert_eq!(resp_forbidden.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            resp_forbidden
                .headers()
                .get("x-khitmee-edge-handler")
                .and_then(|v| v.to_str().ok()),
            Some("rust")
        );

        // 2. Mismatched site -> fail-closed proxy to Oracle
        let req_other = Request::builder()
            .method(Method::GET)
            .uri("/api/method/khitmee_ops.api.search.search_items?q=abc")
            .header("x-frappe-site-name", "other.localhost")
            .body(Body::empty())
            .unwrap();
        let resp_other = build_router(state.clone()).oneshot(req_other).await.unwrap();
        assert_eq!(resp_other.status(), StatusCode::OK);
        assert_eq!(
            resp_other
                .headers()
                .get("x-khitmee-edge-handler")
                .and_then(|v| v.to_str().ok()),
            Some("fallback")
        );

        // 3. multipart/form-data -> fail-closed proxy to Oracle (not false 417)
        let req_mp = Request::builder()
            .method(Method::POST)
            .uri("/api/method/khitmee_ops.api.vouchers.submit_sale")
            .header(
                http::header::CONTENT_TYPE,
                "multipart/form-data; boundary=----abc",
            )
            .body(Body::from("------abc--"))
            .unwrap();
        let resp_mp = build_router(state.clone()).oneshot(req_mp).await.unwrap();
        assert_eq!(resp_mp.status(), StatusCode::OK);
        assert_eq!(
            resp_mp
                .headers()
                .get("x-khitmee-edge-handler")
                .and_then(|v| v.to_str().ok()),
            Some("fallback")
        );

        let req_packing_rates = Request::builder()
            .method(Method::GET)
            .uri("/api/method/khitmee_ops.api.search.search_items?q=666&include_packing_rates=1")
            .body(Body::empty())
            .unwrap();
        let resp_packing_rates = build_router(state).oneshot(req_packing_rates).await.unwrap();
        assert_eq!(resp_packing_rates.status(), StatusCode::OK);
        assert_eq!(
            resp_packing_rates
                .headers()
                .get("x-khitmee-fallback-reason")
                .and_then(|v| v.to_str().ok()),
            Some(FallbackReason::UnsupportedEndpoint.code())
        );
    }

    #[test]
    fn frappe_page_size_mirrors_cint_semantics() {
        let cases: [(Value, usize); 6] = [
            (json!(0), 15),
            (json!(-5), 1),
            (json!("2.9"), 2),
            (json!("bad"), 15),
            (Value::Null, 15),
            (json!(300), 25),
        ];
        for (input, expected) in cases {
            let mut params = Map::new();
            params.insert("limit".to_string(), input.clone());
            assert_eq!(
                frappe_page_size(&params, "limit", 15, 25),
                expected,
                "input: {input}"
            );
        }
    }

    #[test]
    fn noncanonical_voucher_identifier_guard_triggers_only_on_outer_whitespace() {
        let build = |pairs: &[(&str, &str)]| {
            let mut params = Map::new();
            for (k, v) in pairs {
                params.insert((*k).to_string(), Value::String((*v).to_string()));
            }
            params
        };
        // Whitespace-only payment_mode and outer-space identifiers must fall back.
        assert!(has_noncanonical_voucher_identifier(&build(&[
            ("payment_mode", "  ")
        ])));
        assert!(has_noncanonical_voucher_identifier(&build(&[
            ("customer", " KM-CUST-0001")
        ])));
        assert!(has_noncanonical_voucher_identifier(&build(&[
            ("target_warehouse", "Shop 2 - KMD ")
        ])));
        // Interior spaces, a normal credit payment mode, and absent payment_mode stay fast.
        assert!(!has_noncanonical_voucher_identifier(&build(&[
            ("warehouse", "Shop 1 - KMD"),
            ("customer", "Khit Me Customer"),
            ("price_list", "Standard Selling"),
            ("payment_mode", "Credit"),
        ])));
        assert!(!has_noncanonical_voucher_identifier(&build(&[
            ("warehouse", "Shop 1 - KMD"),
        ])));
    }

    #[tokio::test]
    async fn internal_voucher_parity_without_rollback_is_rejected() {
        let pool = MySqlPoolOptions::new()
            .connect_lazy("mysql://u:p@127.0.0.1:3306/db")
            .unwrap();
        let cfg = Arc::new(EdgeConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            edge_socket: None,
            site_name: "bench-loadtest.localhost".to_string(),
            db_name: "db".to_string(),
            db_url: "mysql://u:p@127.0.0.1:3306/db".to_string(),
            db_socket: None,
            redis_cache_url: "redis://127.0.0.1:6379/0".to_string(),
            oracle_url: "http://127.0.0.1:1".to_string(),
            sites_dir: std::path::PathBuf::from("."),
            db_pool_max: 4,
            db_scan_pool_max: 1,
            db_maintenance_pool_max: 3,
            stock_lock_protocol: StockLockProtocol::Legacy,
            fastpath_bin_first: false,
            background_sales_enabled: false,
            ignore_csrf: false,
            scheduler_enabled: false,
            scheduler_only: false,
            scheduler_interval_secs: 60,
            parity_internal_enabled: true,
            parity_token: Some("test-parity".to_string()),
            max_body_bytes: 1024 * 1024,
            search_only: false,
            oracle_report_permits: 1,
            oracle_report_queue: 1,
            oracle_report_queue_timeout_secs: 30,
            oracle_stock_write_permits: 1,
            oracle_stock_write_queue: 8,
            oracle_stock_write_queue_timeout_secs: 30,
            stock_coordination_ms: 0,
            oracle_admission_retry_after_secs: 5,
        });
        let state = AppState {
            oracle_admission: Arc::new(crate::oracle_admission::OracleAdmission::from_config(&cfg)),
            config: cfg,
            pool: pool.clone(),
            scan_pool: pool.clone(),
            ledger: Arc::new(DirectLedgerEngine::new(
                pool.clone(),
                StockLockProtocol::Legacy,
            )),
            read: Arc::new(DirectReadEngine::new(pool.clone())),
            profit: Arc::new(DirectProfitEngine::new(pool)),
            http_client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            metrics: Arc::new(EdgeMetrics::default()),
            db_transport: "tcp",
        };

        for op in ["submit_sale", "submit_transfer"] {
            for body in [
                r#"{"user":"Administrator"}"#,
                r#"{"user":"Administrator","rollback":false}"#,
            ] {
                let req = Request::builder()
                    .method(Method::POST)
                    .uri(format!("/internal/parity/{op}"))
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .header("x-khitmee-parity-token", "test-parity")
                    .body(Body::from(body))
                    .unwrap();
                let resp = build_router(state.clone()).oneshot(req).await.unwrap();
                assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
                let bytes = to_bytes(resp.into_body(), 65536).await.unwrap();
                let parsed: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(
                    parsed["error"],
                    "internal voucher parity requires rollback"
                );
            }
        }
    }

    #[tokio::test]
    async fn search_only_mode_exposes_only_get_search_items_without_db() {
        let pool = MySqlPoolOptions::new()
            .connect_lazy("mysql://u:p@127.0.0.1:3306/db")
            .unwrap();
        pool.close().await;
        let cfg = Arc::new(EdgeConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            edge_socket: None,
            site_name: "bench-loadtest.localhost".to_string(),
            db_name: "db".to_string(),
            db_url: "mysql://u:p@127.0.0.1:3306/db".to_string(),
            db_socket: None,
            redis_cache_url: "redis://127.0.0.1:6379/0".to_string(),
            oracle_url: "http://127.0.0.1:1".to_string(),
            sites_dir: std::path::PathBuf::from("."),
            db_pool_max: 4,
            db_scan_pool_max: 1,
            db_maintenance_pool_max: 3,
            stock_lock_protocol: StockLockProtocol::Legacy,
            fastpath_bin_first: false,
            background_sales_enabled: false,
            ignore_csrf: false,
            scheduler_enabled: false,
            scheduler_only: false,
            scheduler_interval_secs: 60,
            parity_internal_enabled: false,
            parity_token: None,
            max_body_bytes: 1024 * 1024,
            search_only: true,
            oracle_report_permits: 1,
            oracle_report_queue: 1,
            oracle_report_queue_timeout_secs: 30,
            oracle_stock_write_permits: 1,
            oracle_stock_write_queue: 8,
            oracle_stock_write_queue_timeout_secs: 30,
            stock_coordination_ms: 0,
            oracle_admission_retry_after_secs: 5,
        });
        let state = AppState {
            oracle_admission: Arc::new(crate::oracle_admission::OracleAdmission::from_config(&cfg)),
            config: cfg,
            pool: pool.clone(),
            scan_pool: pool.clone(),
            ledger: Arc::new(DirectLedgerEngine::new(
                pool.clone(),
                StockLockProtocol::Legacy,
            )),
            read: Arc::new(DirectReadEngine::new(pool.clone())),
            profit: Arc::new(DirectProfitEngine::new(pool)),
            http_client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            metrics: Arc::new(EdgeMetrics::default()),
            db_transport: "tcp",
        };

        for (method, path) in [
            (Method::POST, "/api/method/khitmee_ops.api.vouchers.submit_sale"),
            (Method::POST, "/api/method/khitmee_ops.api.vouchers.submit_transfer"),
            (Method::POST, "/internal/parity/search_items"),
            (Method::GET, "/api/method/frappe.desk.query_report.run"),
            (Method::GET, "/api/method/khitmee_ops.api.search.get_counter_context"),
        ] {
            let req = Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap();
            let resp = build_router(state.clone()).oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
        }

        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/method/khitmee_ops.api.search.search_items")
            .body(Body::empty())
            .unwrap();
        let resp = build_router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);

        let req = Request::builder()
            .method(Method::GET)
            .uri("/metrics")
            .body(Body::empty())
            .unwrap();
        let resp = build_router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let req = Request::builder()
            .method(Method::GET)
            .uri("/healthz")
            .body(Body::empty())
            .unwrap();
        let resp = build_router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 65536).await.unwrap();
        let parsed: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed["db_ok"], false);
        assert_eq!(parsed["search_only"], true);
    }


    #[tokio::test]
    async fn python_report_fallbacks_are_serialized_bounded_and_byte_exact() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        use std::time::Duration;

        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let mock_oracle = Router::new().route(
            "/api/method/frappe.desk.query_report.run",
            axum_post({
                let active = Arc::clone(&active);
                let max_active = Arc::clone(&max_active);
                move || {
                    let active = Arc::clone(&active);
                    let max_active = Arc::clone(&max_active);
                    async move {
                        let current = active.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                        max_active.fetch_max(current, AtomicOrdering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        active.fetch_sub(1, AtomicOrdering::SeqCst);
                        (StatusCode::OK, "exact-report-body")
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, mock_oracle).await.unwrap();
        });

        let pool = MySqlPoolOptions::new()
            .connect_lazy("mysql://u:p@127.0.0.1:3306/db")
            .unwrap();
        let cfg = Arc::new(EdgeConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            edge_socket: None,
            site_name: "bench-loadtest.localhost".to_string(),
            db_name: "db".to_string(),
            db_url: "mysql://u:p@127.0.0.1:3306/db".to_string(),
            db_socket: None,
            redis_cache_url: "redis://127.0.0.1:6379/0".to_string(),
            oracle_url: format!("http://{addr}"),
            sites_dir: std::path::PathBuf::from("."),
            db_pool_max: 4,
            db_scan_pool_max: 1,
            db_maintenance_pool_max: 3,
            stock_lock_protocol: StockLockProtocol::Legacy,
            fastpath_bin_first: false,
            background_sales_enabled: false,
            ignore_csrf: false,
            scheduler_enabled: false,
            scheduler_only: false,
            scheduler_interval_secs: 60,
            parity_internal_enabled: false,
            parity_token: None,
            max_body_bytes: 1024 * 1024,
            search_only: false,
            oracle_report_permits: 1,
            oracle_report_queue: 1,
            oracle_report_queue_timeout_secs: 2,
            oracle_stock_write_permits: 1,
            oracle_stock_write_queue: 8,
            oracle_stock_write_queue_timeout_secs: 30,
            stock_coordination_ms: 0,
            oracle_admission_retry_after_secs: 5,
        });
        let state = AppState {
            oracle_admission: Arc::new(crate::oracle_admission::OracleAdmission::from_config(&cfg)),
            config: cfg,
            pool: pool.clone(),
            scan_pool: pool.clone(),
            ledger: Arc::new(DirectLedgerEngine::new(
                pool.clone(),
                StockLockProtocol::Legacy,
            )),
            read: Arc::new(DirectReadEngine::new(pool.clone())),
            profit: Arc::new(DirectProfitEngine::new(pool)),
            http_client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            metrics: Arc::new(EdgeMetrics::default()),
            db_transport: "tcp",
        };

        async fn invoke_report(
            state: &AppState,
            uri: &Uri,
        ) -> (StatusCode, Option<String>, Option<String>, Bytes) {
            let method = Method::POST;
            let headers = HeaderMap::new();
            let response = proxy_fallback(
                state,
                FallbackReason::UnsupportedEndpoint,
                &method,
                uri,
                &headers,
                Bytes::new(),
                None,
                Instant::now(),
            )
            .await
            .0;
            let status = response.status();
            let retry_after = response
                .headers()
                .get(http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let rejection = response
                .headers()
                .get("x-khitmee-admission-rejection")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let body = to_bytes(response.into_body(), 1024).await.unwrap();
            (status, retry_after, rejection, body)
        }

        let uri: Uri = "/api/method/frappe.desk.query_report.run".parse().unwrap();
        let (first, second, third) = tokio::join!(
            invoke_report(&state, &uri),
            invoke_report(&state, &uri),
            invoke_report(&state, &uri)
        );

        let responses = vec![first, second, third];
        let ok_count = responses
            .iter()
            .filter(|(status, _, _, _)| *status == StatusCode::OK)
            .count();
        assert_eq!(ok_count, 2);
        let rejected = responses
            .iter()
            .find(|(status, _, _, _)| *status == StatusCode::SERVICE_UNAVAILABLE)
            .expect("one bounded admission rejection");
        assert_eq!(rejected.1.as_deref(), Some("5"));
        assert_eq!(rejected.2.as_deref(), Some("queue_full"));

        for (_status, _, _, body) in responses
            .iter()
            .filter(|(status, _, _, _)| *status == StatusCode::OK)
        {
            assert_eq!(&body[..], b"exact-report-body");
        }
        assert_eq!(max_active.load(AtomicOrdering::SeqCst), 1);

        let snapshot = state.metrics.snapshot();
        assert_eq!(snapshot.fallback_proxy_total, 2);
        assert_eq!(snapshot.errors_total, 1);
    }



    #[tokio::test]
    async fn direct_savedocs_stock_writes_are_serialized_bounded_and_byte_exact() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        use std::time::Duration;

        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let mock_oracle = Router::new().route(
            "/api/method/frappe.desk.form.save.savedocs",
            axum_post({
                let active = Arc::clone(&active);
                let max_active = Arc::clone(&max_active);
                move |body: Bytes| {
                    let active = Arc::clone(&active);
                    let max_active = Arc::clone(&max_active);
                    async move {
                        let current = active.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                        max_active.fetch_max(current, AtomicOrdering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        active.fetch_sub(1, AtomicOrdering::SeqCst);
                        (StatusCode::OK, body)
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, mock_oracle).await.unwrap();
        });

        let pool = MySqlPoolOptions::new()
            .connect_lazy("mysql://u:p@127.0.0.1:3306/db")
            .unwrap();
        let cfg = Arc::new(EdgeConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            edge_socket: None,
            site_name: "bench-loadtest.localhost".to_string(),
            db_name: "db".to_string(),
            db_url: "mysql://u:p@127.0.0.1:3306/db".to_string(),
            db_socket: None,
            redis_cache_url: "redis://127.0.0.1:6379/0".to_string(),
            oracle_url: format!("http://{addr}"),
            sites_dir: std::path::PathBuf::from("."),
            db_pool_max: 4,
            db_scan_pool_max: 1,
            db_maintenance_pool_max: 3,
            stock_lock_protocol: StockLockProtocol::Legacy,
            fastpath_bin_first: false,
            background_sales_enabled: false,
            ignore_csrf: false,
            scheduler_enabled: false,
            scheduler_only: false,
            scheduler_interval_secs: 60,
            parity_internal_enabled: false,
            parity_token: None,
            max_body_bytes: 1024 * 1024,
            search_only: false,
            oracle_report_permits: 1,
            oracle_report_queue: 1,
            oracle_report_queue_timeout_secs: 2,
            oracle_stock_write_permits: 1,
            oracle_stock_write_queue: 1,
            oracle_stock_write_queue_timeout_secs: 2,
            stock_coordination_ms: 1000,
            oracle_admission_retry_after_secs: 5,
        });
        let state = AppState {
            oracle_admission: Arc::new(crate::oracle_admission::OracleAdmission::from_config(&cfg)),
            config: cfg,
            pool: pool.clone(),
            scan_pool: pool.clone(),
            ledger: Arc::new(DirectLedgerEngine::new(
                pool.clone(),
                StockLockProtocol::Legacy,
            )),
            read: Arc::new(DirectReadEngine::new(pool.clone())),
            profit: Arc::new(DirectProfitEngine::new(pool)),
            http_client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            metrics: Arc::new(EdgeMetrics::default()),
            db_transport: "tcp",
        };

        let doc = serde_json::json!({"doctype":"Purchase Receipt","items":[]});
        let body = serde_urlencoded::to_string([
            ("doc", doc.to_string()),
            ("action", "Submit".to_string()),
        ])
        .expect("form encoding");
        let make_request = |body: String| {
            Request::builder()
                .method(Method::POST)
                .uri("/api/method/frappe.desk.form.save.savedocs")
                .header(http::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap()
        };
        async fn invoke_savedocs(
            app: axum::Router,
            request: Request,
        ) -> (StatusCode, Option<String>, Bytes) {
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let rejection = response
                .headers()
                .get("x-khitmee-admission-rejection")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let response_body = to_bytes(response.into_body(), 4096).await.unwrap();
            (status, rejection, response_body)
        }

        let app = build_router(state.clone());
        let (first, second, third) = tokio::join!(
            invoke_savedocs(app.clone(), make_request(body.clone())),
            invoke_savedocs(app.clone(), make_request(body.clone())),
            invoke_savedocs(app, make_request(body.clone())),
        );
        let responses = vec![first, second, third];
        let ok_count = responses
            .iter()
            .filter(|(status, _, _)| *status == StatusCode::OK)
            .count();
        assert_eq!(ok_count, 2, "responses={responses:?}");
        let rejected = responses
            .iter()
            .find(|(status, _, _)| *status == StatusCode::SERVICE_UNAVAILABLE)
            .expect("one bounded stock-write admission rejection");
        assert_eq!(rejected.1.as_deref(), Some("queue_full"));
        for (_status, _, response_body) in responses
            .iter()
            .filter(|(status, _, _)| *status == StatusCode::OK)
        {
            assert_eq!(&response_body[..], body.as_bytes());
        }
        assert_eq!(max_active.load(AtomicOrdering::SeqCst), 1);
        let snapshot = state.metrics.snapshot();
        assert_eq!(snapshot.direct_proxy_total, 2);
        assert_eq!(snapshot.errors_total, 1);
    }

    #[tokio::test]
    async fn direct_savedocs_stock_writes_bypass_disabled_admission_lane() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let calls = Arc::new(AtomicUsize::new(0));
        let mock_oracle = Router::new().route(
            "/api/method/frappe.desk.form.save.savedocs",
            axum_post({
                let calls = Arc::clone(&calls);
                move |body: Bytes| {
                    let calls = Arc::clone(&calls);
                    async move {
                        calls.fetch_add(1, AtomicOrdering::SeqCst);
                        (StatusCode::OK, body)
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, mock_oracle).await.unwrap();
        });

        let pool = MySqlPoolOptions::new()
            .connect_lazy("mysql://u:p@127.0.0.1:3306/db")
            .unwrap();
        let cfg = Arc::new(EdgeConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            edge_socket: None,
            site_name: "bench-loadtest.localhost".to_string(),
            db_name: "db".to_string(),
            db_url: "mysql://u:p@127.0.0.1:3306/db".to_string(),
            db_socket: None,
            redis_cache_url: "redis://127.0.0.1:6379/0".to_string(),
            oracle_url: format!("http://{addr}"),
            sites_dir: std::path::PathBuf::from("."),
            db_pool_max: 4,
            db_scan_pool_max: 1,
            db_maintenance_pool_max: 3,
            stock_lock_protocol: StockLockProtocol::Legacy,
            fastpath_bin_first: false,
            background_sales_enabled: false,
            ignore_csrf: false,
            scheduler_enabled: false,
            scheduler_only: false,
            scheduler_interval_secs: 60,
            parity_internal_enabled: false,
            parity_token: None,
            max_body_bytes: 1024 * 1024,
            search_only: false,
            oracle_report_permits: 1,
            oracle_report_queue: 1,
            oracle_report_queue_timeout_secs: 2,
            oracle_stock_write_permits: 0,
            oracle_stock_write_queue: 1,
            oracle_stock_write_queue_timeout_secs: 1,
            stock_coordination_ms: 0,
            oracle_admission_retry_after_secs: 5,
        });
        let state = AppState {
            oracle_admission: Arc::new(crate::oracle_admission::OracleAdmission::from_config(&cfg)),
            config: cfg,
            pool: pool.clone(),
            scan_pool: pool.clone(),
            ledger: Arc::new(DirectLedgerEngine::new(
                pool.clone(),
                StockLockProtocol::Legacy,
            )),
            read: Arc::new(DirectReadEngine::new(pool.clone())),
            profit: Arc::new(DirectProfitEngine::new(pool)),
            http_client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            metrics: Arc::new(EdgeMetrics::default()),
            db_transport: "tcp",
        };

        let doc = serde_json::json!({"doctype":"Purchase Receipt","items":[]});
        let body = serde_urlencoded::to_string([
            ("doc", doc.to_string()),
            ("action", "Submit".to_string()),
        ])
        .expect("form encoding");
        let response = build_router(state.clone())
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/method/frappe.desk.form.save.savedocs")
                    .header(http::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let response_body = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(&response_body[..], body.as_bytes());
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);
        let admission = state.oracle_admission.snapshot();
        let stock_lane = admission.get("python-stock-write").expect("stock lane metrics");
        assert_eq!(stock_lane.admitted_total, 0);
        assert_eq!(stock_lane.queue_timeout_total, 0);
        let snapshot = state.metrics.snapshot();
        assert_eq!(snapshot.direct_proxy_total, 1);
        assert_eq!(snapshot.errors_total, 0);
    }

}
