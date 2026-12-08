//! Transparent fail-closed HTTP reverse proxy to the single unmodified ERPNext Oracle (`backend:8000`).
//!
//! Forwards the exact HTTP method, path + query string, non-hop-by-hop headers (preserving
//! `Cookie`, `X-Frappe-CSRF-Token`, `X-Frappe-Site-Name`, `Host`, `Content-Type`,
//! `X-K6-Request-Id`, `X-K6-Endpoint-Class`), and exact buffered body, streaming back the
//! exact upstream status, headers (`Set-Cookie`, `Cache-Control`, etc.), and response body.

use axum::body::Body;
use axum::response::Response;
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str().to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
    )
}

pub async fn forward_to_oracle(
    client: &reqwest::Client,
    oracle_base_url: &str,
    site_name: &str,
    method: Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: Bytes,
) -> Response {
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let target_url = format!("{oracle_base_url}{path_and_query}");

    let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::GET);
    let mut req_builder = client.request(req_method, &target_url);

    let mut has_site_header = false;
    for (name, value) in headers {
        if is_hop_by_hop(name) {
            continue;
        }
        if name.as_str().eq_ignore_ascii_case("x-frappe-site-name") {
            has_site_header = true;
        }
        if let (Ok(rn), Ok(rv)) = (
            reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes()),
            reqwest::header::HeaderValue::from_bytes(value.as_bytes()),
        ) {
            req_builder = req_builder.header(rn, rv);
        }
    }
    if !has_site_header
        && let Ok(rv) = reqwest::header::HeaderValue::from_str(site_name)
    {
        req_builder = req_builder.header("X-Frappe-Site-Name", rv);
    }

    if !body.is_empty() {
        req_builder = req_builder.body(body);
    }

    match req_builder.send().await {
        Ok(upstream) => {
            let status = StatusCode::from_u16(upstream.status().as_u16())
                .unwrap_or(StatusCode::BAD_GATEWAY);
            let mut resp_builder = Response::builder().status(status);
            for (name, value) in upstream.headers() {
                if let Ok(hn) = HeaderName::from_bytes(name.as_str().as_bytes())
                    && !is_hop_by_hop(&hn)
                    && let Ok(hv) = HeaderValue::from_bytes(value.as_bytes())
                {
                    resp_builder = resp_builder.header(hn, hv);
                }
            }
            resp_builder = resp_builder
                .header("X-Khitmee-Handled-By", "oracle-proxy")
                .header("X-Khitmee-Edge-Handler", "fallback");
            let stream = upstream.bytes_stream();
            resp_builder
                .body(Body::from_stream(stream))
                .unwrap_or_else(|_| {
                    Response::builder()
                        .status(StatusCode::BAD_GATEWAY)
                        .body(Body::from("proxy response error"))
                        .unwrap()
                })
        }
        Err(err) => {
            tracing::error!(error = %err, %target_url, "oracle proxy upstream failure");
            Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "exc_type": "BadGateway",
                        "exception": format!("Oracle upstream unavailable: {err}")
                    })
                    .to_string(),
                ))
                .unwrap()
        }
    }
}
