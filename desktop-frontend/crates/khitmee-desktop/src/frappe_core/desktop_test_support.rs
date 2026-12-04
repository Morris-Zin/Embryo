use super::*;
use crate::app_state::SessionCredentialStore;
use serde_json::{json, Value};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{EventLoopProxy, Platform, WindowAdapter};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

type UiEvent = Box<dyn FnOnce() + Send>;

struct HeadlessPlatform(mpsc::Sender<UiEvent>);

impl Platform for HeadlessPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(HeadlessPlatform(self.0.clone())))
    }
}

impl EventLoopProxy for HeadlessPlatform {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        Ok(())
    }

    fn invoke_from_event_loop(&self, event: UiEvent) -> Result<(), slint::EventLoopError> {
        self.0
            .send(event)
            .map_err(|_| slint::EventLoopError::EventLoopTerminated)
    }
}

pub(super) struct UiEvents(mpsc::Receiver<UiEvent>);

impl UiEvents {
    pub fn until(&self, label: &str, finished: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !finished() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let event = self.0.recv_timeout(remaining).unwrap_or_else(|error| {
                panic!("waiting for {label}: {error}");
            });
            event();
        }
    }
}

pub(super) fn run_ui(test: impl FnOnce(&UiEvents)) {
    // Slint's event-loop proxy and the authenticated site's formatting defaults
    // are process-wide. Give each headless UI test its own copies.
    const CHILD: &str = "KHITMEE_DESK_TEST_CHILD";
    let thread = thread::current();
    let name = thread.name().expect("libtest names each test thread");
    if std::env::var(CHILD).as_deref() == Ok(name) {
        let (send, receive) = mpsc::channel();
        slint::platform::set_platform(Box::new(HeadlessPlatform(send))).unwrap();
        test(&UiEvents(receive));
        return;
    }
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, name)
        .output()
        .expect("launch headless UI test process");
    assert!(
        child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
        "headless UI test {name} exited {}\n{}\n{}",
        child.status,
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr),
    );
}

pub(super) const USER: &str = "desk-regression@example.invalid";
pub(super) const SID: &str = "fixture-sid";
pub(super) const DOCTYPE: &str = "ToDo";
pub(super) const NAME: &str = "Task / 42";

pub(super) fn document() -> Value {
    json!({"doctype": DOCTYPE, "name": NAME, "description": "Check the stock count", "docstatus": 0})
}

pub(super) struct DeskFixture {
    pub app: AppWindow,
    pub state: Rc<RefCell<PilotState>>,
    pub desk: Rc<RefCell<FullDeskControllers>>,
}

impl DeskFixture {
    pub fn new(url: &str, store: Arc<dyn SessionCredentialStore>, route: Route) -> Self {
        let app = AppWindow::new().unwrap();
        let mut state = PilotState::default();
        state.frappe_doctypes = vec![DOCTYPE.into(), "GL Entry".into()];
        state.frappe_active_doctype = 0;
        for doctype in &state.frappe_doctypes {
            state.frappe_metadata.insert(
                doctype.clone(),
                json!({"docs": [{"name": doctype, "doctype": "DocType", "fields": []}]}),
            );
        }
        state.frappe_current_document = NAME.into();
        state.frappe_current_document_payload = Some(document());
        let state = Rc::new(RefCell::new(state));
        let mut desk = FullDeskControllers::new(url, store);
        app.set_current_screen(route.screen_id());
        desk.router = Router::new(route);
        desk.form_draft.open();
        let desk = Rc::new(RefCell::new(desk));
        install_workspace_async_context(&state, &desk);
        bind_full_desk_callbacks(&app, &state, &desk);
        Self { app, state, desk }
    }

    pub fn signed_in(url: &str, route: Route) -> Self {
        let store =
            crate::app_state::session_store(std::path::Path::new("fixture-state.json"), true);
        let fixture = Self::new(url, store, route);
        let client = ErpClient::from_session_sid(url, SID).unwrap();
        fixture.state.borrow_mut().erp_client = Some(client.clone());
        fixture.state.borrow_mut().frappe_boot =
            Some(json!({"user": {"can_read": [DOCTYPE, "GL Entry"]}}));
        fixture
            .desk
            .borrow_mut()
            .workspace
            .attach_authenticated_client(
                client,
                khitmee_erp::workspace::SessionInfo {
                    user: USER.into(),
                    base_url: url.into(),
                    full_name: None,
                    authenticated: true,
                },
            );
        fixture
    }

    pub fn saved_form(url: &str) -> Self {
        Self::signed_in(
            url,
            Route::Form {
                doctype: DOCTYPE.into(),
                name: NAME.into(),
            },
        )
    }
}

impl Drop for DeskFixture {
    fn drop(&mut self) {
        WORKSPACE_ASYNC_CONTEXT.with(|slot| slot.borrow_mut().take());
        crate::LIFECYCLE_CONTEXT.with(|slot| slot.borrow_mut().take());
    }
}

#[derive(Debug)]
pub(super) struct DeskRequest {
    pub route: String,
    pub body: String,
    pub cookie: Option<String>,
}

impl DeskRequest {
    fn read(stream: &TcpStream) -> Self {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let route = line
            .trim_end()
            .strip_suffix(" HTTP/1.1")
            .unwrap()
            .to_owned();
        let mut length = 0;
        let mut cookie = None;
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            let (key, value) = line.trim_end().split_once(':').unwrap();
            if key.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            } else if key.eq_ignore_ascii_case("cookie") {
                cookie = Some(value.trim().to_owned());
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        Self {
            route,
            body: String::from_utf8(body).unwrap(),
            cookie,
        }
    }
}

pub(super) struct DeskReply {
    status: &'static str,
    headers: &'static str,
    body: String,
}

impl DeskReply {
    pub fn json(body: Value) -> Self {
        Self {
            status: "200 OK",
            headers: "Content-Type: application/json\r\n",
            body: body.to_string(),
        }
    }

    pub fn status(mut self, status: &'static str) -> Self {
        self.status = status;
        self
    }

    pub fn with_headers(mut self, headers: &'static str) -> Self {
        self.headers = headers;
        self
    }

    pub fn boot() -> Self {
        Self {
            status: "200 OK",
            headers: "Content-Type: text/html\r\n",
            body: r#"frappe.boot = {"user":{"can_read":["ToDo","GL Entry"]},"sysdefaults":{},"workspaces":{"pages":[{"name":"Desk Fixture"}]}};"#.into(),
        }
    }

    fn write(self, mut stream: TcpStream) {
        write!(
            stream,
            "HTTP/1.1 {}\r\nConnection: close\r\nContent-Length: {}\r\n{}\r\n{}",
            self.status,
            self.body.len(),
            self.headers,
            self.body,
        )
        .unwrap();
    }
}

pub(super) struct DeskServer {
    pub url: String,
    pub requests: Arc<Mutex<Vec<DeskRequest>>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl DeskServer {
    pub fn new(reply: impl Fn(&DeskRequest) -> DeskReply + Send + 'static) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let worker = {
            let stop = stop.clone();
            let requests = requests.clone();
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            stream
                                .set_read_timeout(Some(Duration::from_secs(3)))
                                .unwrap();
                            let request = DeskRequest::read(&stream);
                            let response = reply(&request);
                            requests.lock().unwrap().push(request);
                            response.write(stream);
                        }
                        Err(error) if error.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(error) => panic!("loopback Desk request failed: {error}"),
                    }
                }
            })
        };
        Self {
            url,
            requests,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for DeskServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}
