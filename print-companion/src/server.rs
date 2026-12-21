use crate::config::Config;
use crate::format_a4::render_a4_html;
use crate::format_thermal::{render_escpos, render_text_preview};
use crate::models::{
    ErrorResponse, HealthResponse, PrintResponse, PrinterType, PrintersResponse, ReceiptPayload,
};
use crate::win_printer::PrinterBackend;
use serde::Serialize;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::{Cursor, Read};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Request, Response, Server};

const MAX_BODY_BYTES: usize = 1024 * 1024;
const WORKER_THREADS: usize = 4;
const DEDUP_TTL: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DedupKey {
    voucher_no: String,
    printer_type: u8,
    fingerprint: u64,
}

type InFlightSlot = Arc<(Mutex<Option<Result<Vec<String>, String>>>, Condvar)>;

enum DedupEntry {
    InFlight(InFlightSlot),
    Completed {
        finished_at: Instant,
        artifacts: Vec<String>,
    },
}

struct PrintCoordinator {
    dedup: Mutex<HashMap<DedupKey, DedupEntry>>,
    voucher_lock: Mutex<()>,
    a4_lock: Mutex<()>,
}

impl PrintCoordinator {
    fn new() -> Self {
        Self {
            dedup: Mutex::new(HashMap::new()),
            voucher_lock: Mutex::new(()),
            a4_lock: Mutex::new(()),
        }
    }

    fn execute(
        &self,
        payload: &ReceiptPayload,
        config: &Config,
        backend: &dyn PrinterBackend,
    ) -> Result<(Vec<String>, bool), String> {
        let key = dedup_key(payload);
        let inflight_slot = if !payload.reprint {
            let mut map = self.dedup.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            map.retain(|_, entry| match entry {
                DedupEntry::InFlight(_) => true,
                DedupEntry::Completed { finished_at, .. } => {
                    now.saturating_duration_since(*finished_at) < DEDUP_TTL
                }
            });
            match map.get(&key) {
                Some(DedupEntry::Completed { artifacts, .. }) => {
                    return Ok((artifacts.clone(), true));
                }
                Some(DedupEntry::InFlight(slot)) => {
                    let slot = Arc::clone(slot);
                    drop(map);
                    let (lock, cvar) = &*slot;
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while guard.is_none() {
                        guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                    }
                    return match guard.as_ref().cloned() {
                        Some(Ok(artifacts)) => Ok((artifacts, true)),
                        Some(Err(err)) => Err(err),
                        None => Err("in-flight print state cleared unexpectedly".to_string()),
                    };
                }
                None => {
                    let slot: InFlightSlot = Arc::new((Mutex::new(None), Condvar::new()));
                    map.insert(key.clone(), DedupEntry::InFlight(Arc::clone(&slot)));
                    Some(slot)
                }
            }
        } else {
            None
        };

        let result = self.run_backend_print(payload, config, backend);

        if let Some(slot) = inflight_slot {
            {
                let mut map = self.dedup.lock().unwrap_or_else(|e| e.into_inner());
                match &result {
                    Ok(artifacts) => {
                        map.insert(
                            key,
                            DedupEntry::Completed {
                                finished_at: Instant::now(),
                                artifacts: artifacts.clone(),
                            },
                        );
                    }
                    Err(_) => {
                        map.remove(&key);
                    }
                }
            }
            let (lock, cvar) = &*slot;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(result.clone());
            cvar.notify_all();
        } else if let Ok(artifacts) = &result {
            let mut map = self.dedup.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(
                key,
                DedupEntry::Completed {
                    finished_at: Instant::now(),
                    artifacts: artifacts.clone(),
                },
            );
        }

        result.map(|artifacts| (artifacts, false))
    }

    fn run_backend_print(
        &self,
        payload: &ReceiptPayload,
        config: &Config,
        backend: &dyn PrinterBackend,
    ) -> Result<Vec<String>, String> {
        let raw = match payload.printer_type {
            PrinterType::Voucher => {
                let _guard = self.voucher_lock.lock().unwrap_or_else(|e| e.into_inner());
                let escpos = render_escpos(payload, config.paper_width_chars);
                let preview = render_text_preview(payload, config.paper_width_chars);
                backend.print_voucher(
                    &config.voucher_printer_name,
                    &payload.voucher_no,
                    &escpos,
                    &preview,
                )
            }
            PrinterType::A4 => {
                let _guard = self.a4_lock.lock().unwrap_or_else(|e| e.into_inner());
                let html = render_a4_html(payload);
                backend.print_a4(&config.a4_printer_name, &payload.voucher_no, &html)
            }
        };
        raw.map(|artifacts| {
            artifacts
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect()
        })
        .map_err(|err| err.to_string())
    }
}

fn dedup_key(payload: &ReceiptPayload) -> DedupKey {
    let mut normalized = payload.clone();
    normalized.reprint = false;
    let mut hasher = DefaultHasher::new();
    if let Ok(bytes) = serde_json::to_vec(&normalized) {
        bytes.hash(&mut hasher);
    } else {
        payload.voucher_no.hash(&mut hasher);
    }
    DedupKey {
        voucher_no: payload.voucher_no.clone(),
        printer_type: match payload.printer_type {
            PrinterType::Voucher => 0,
            PrinterType::A4 => 1,
        },
        fingerprint: hasher.finish(),
    }
}

pub fn bind_and_serve(
    config: Config,
    backend: Box<dyn PrinterBackend>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, config.port));
    let server = Server::http(address)?;
    let backend: Arc<dyn PrinterBackend> = backend.into();
    serve(server, config, backend);
    Ok(())
}

pub fn serve(server: Server, config: Config, backend: Arc<dyn PrinterBackend>) {
    let server = Arc::new(server);
    let config = Arc::new(config);
    let coordinator = Arc::new(PrintCoordinator::new());

    let mut workers = Vec::with_capacity(WORKER_THREADS.saturating_sub(1));
    for _ in 1..WORKER_THREADS {
        let server = Arc::clone(&server);
        let config = Arc::clone(&config);
        let backend = Arc::clone(&backend);
        let coordinator = Arc::clone(&coordinator);
        workers.push(thread::spawn(move || {
            for request in server.incoming_requests() {
                handle_request_with_coordinator(request, &config, backend.as_ref(), &coordinator);
            }
        }));
    }

    for request in server.incoming_requests() {
        handle_request_with_coordinator(request, &config, backend.as_ref(), &coordinator);
    }

    for handle in workers {
        let _ = handle.join();
    }
}

pub fn handle_request(request: Request, config: &Config, backend: &dyn PrinterBackend) {
    let coordinator = PrintCoordinator::new();
    handle_request_with_coordinator(request, config, backend, &coordinator);
}

fn handle_request_with_coordinator(
    mut request: Request,
    config: &Config,
    backend: &dyn PrinterBackend,
    coordinator: &PrintCoordinator,
) {
    let method = request.method().clone();
    let path = request
        .url()
        .split('?')
        .next()
        .unwrap_or(request.url())
        .to_string();

    let response = match validated_origin(&request, config) {
        Err(()) => error_response(403, "origin is not allowed", None),
        Ok(origin) if method == Method::Options => empty_response(204, origin.as_deref(), true),
        Ok(origin) => route_request(
            &mut request,
            method,
            &path,
            config,
            backend,
            coordinator,
            origin.as_deref(),
        ),
    };

    let _ = request.respond(response);
}

fn route_request(
    request: &mut Request,
    method: Method,
    path: &str,
    config: &Config,
    backend: &dyn PrinterBackend,
    coordinator: &PrintCoordinator,
    origin: Option<&str>,
) -> Response<Cursor<Vec<u8>>> {
    if method == Method::Get && path == "/health" {
        let body = HealthResponse {
            status: "ok",
            version: env!("CARGO_PKG_VERSION"),
            dry_run: backend.is_dry_run(),
            voucher_printer: config.voucher_printer_name.clone(),
            a4_printer: config.a4_printer_name.clone(),
        };
        return json_response(200, &body, origin);
    }

    if method == Method::Get && path == "/printers" {
        return match backend.list_printers() {
            Ok(printers) => json_response(200, &PrintersResponse { printers }, origin),
            Err(err) => error_response(500, &format!("failed to list printers: {err}"), origin),
        };
    }

    if method == Method::Post && path == "/print" {
        return handle_print(request, config, backend, coordinator, origin);
    }

    if matches!(path, "/health" | "/printers" | "/print") {
        return error_response(405, "method not allowed", origin);
    }

    error_response(404, "not found", origin)
}

fn handle_print(
    request: &mut Request,
    config: &Config,
    backend: &dyn PrinterBackend,
    coordinator: &PrintCoordinator,
    origin: Option<&str>,
) -> Response<Cursor<Vec<u8>>> {
    let supplied_token = header_value(request.headers(), "X-Khitmee-Print-Token").unwrap_or("");
    if config.token.is_empty()
        || !constant_time_eq(supplied_token.as_bytes(), config.token.as_bytes())
    {
        return error_response(401, "missing or invalid print token", origin);
    }

    let mut body = String::new();
    let mut limited = request.as_reader().take((MAX_BODY_BYTES + 1) as u64);
    if limited.read_to_string(&mut body).is_err() {
        return error_response(400, "request body must be valid UTF-8", origin);
    }
    if body.len() > MAX_BODY_BYTES {
        return error_response(413, "request body is too large", origin);
    }

    let payload = match serde_json::from_str::<ReceiptPayload>(&body) {
        Ok(payload) => payload,
        Err(err) => return error_response(400, &format!("invalid receipt payload: {err}"), origin),
    };
    if let Err(err) = payload.validate() {
        return error_response(400, &err, origin);
    }

    match coordinator.execute(&payload, config, backend) {
        Ok((artifacts, deduplicated)) => json_response(
            200,
            &PrintResponse {
                status: "ok",
                voucher_no: payload.voucher_no,
                printer_type: payload.printer_type,
                dry_run: backend.is_dry_run(),
                artifacts,
                deduplicated,
            },
            origin,
        ),
        Err(err) => error_response(500, &format!("print failed: {err}"), origin),
    }
}

fn validated_origin(request: &Request, config: &Config) -> Result<Option<String>, ()> {
    match header_value(request.headers(), "Origin") {
        Some(origin) if config.allowed_origins.iter().any(|allowed| allowed == origin) => {
            Ok(Some(origin.to_string()))
        }
        Some(_) => Err(()),
        None => Ok(None),
    }
}

fn header_value<'a>(headers: &'a [Header], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|header| header.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|header| header.value.as_str())
}

fn json_response<T: Serialize>(
    status: u16,
    body: &T,
    origin: Option<&str>,
) -> Response<Cursor<Vec<u8>>> {
    let bytes = serde_json::to_vec(body)
        .unwrap_or_else(|_| b"{\"error\":\"serialization failed\"}".to_vec());
    response(status, bytes, origin, false, "application/json")
}

fn error_response(status: u16, message: &str, origin: Option<&str>) -> Response<Cursor<Vec<u8>>> {
    json_response(
        status,
        &ErrorResponse {
            error: message.to_string(),
        },
        origin,
    )
}

fn empty_response(status: u16, origin: Option<&str>, preflight: bool) -> Response<Cursor<Vec<u8>>> {
    response(status, Vec::new(), origin, preflight, "text/plain")
}

fn response(
    status: u16,
    body: Vec<u8>,
    origin: Option<&str>,
    preflight: bool,
    content_type: &str,
) -> Response<Cursor<Vec<u8>>> {
    let mut response = Response::from_data(body)
        .with_status_code(status)
        .with_header(make_header("Content-Type", content_type))
        .with_header(make_header("Vary", "Origin"))
        .with_header(make_header("X-Content-Type-Options", "nosniff"));

    if let Some(origin) = origin {
        response = response.with_header(make_header("Access-Control-Allow-Origin", origin));
    }
    if preflight {
        response = response
            .with_header(make_header(
                "Access-Control-Allow-Methods",
                "GET, POST, OPTIONS",
            ))
            .with_header(make_header(
                "Access-Control-Allow-Headers",
                "Content-Type, X-Khitmee-Print-Token",
            ))
            .with_header(make_header("Access-Control-Max-Age", "600"));
    }
    response
}

fn make_header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("static ASCII response header")
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right.iter())
        .fold(0u8, |diff, (a, b)| diff | (a ^ b))
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_comparison_matches_only_equal_bytes() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreu"));
        assert!(!constant_time_eq(b"secret", b"secret-longer"));
    }

    #[test]
    fn parses_allowed_origin_exactly() {
        let config = Config::default();
        assert!(config
            .allowed_origins
            .contains(&"http://127.0.0.1:18085".to_string()));
        assert!(!config
            .allowed_origins
            .contains(&"http://127.0.0.1:18085/".to_string()));
    }
}
