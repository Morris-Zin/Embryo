use super::*;
use crate::app_state::SessionCredentialStore;
use i_slint_backend_testing::ElementHandle;
use serde_json::{json, Value};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{EventLoopProxy, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

type UiEvent = Box<dyn FnOnce() + Send>;

pub(super) const DESK_TEST_TIMEOUT: Duration = Duration::from_secs(30);

struct HeadlessPlatform(mpsc::Sender<UiEvent>);

thread_local! {
    static HEADLESS_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

pub(super) fn render_headless_frame(width: u32, height: u32) -> Vec<slint::Rgb8Pixel> {
    let window = HEADLESS_WINDOW
        .with(|slot| slot.borrow().clone())
        .expect("headless software window");
    window.set_size(slint::PhysicalSize::new(width, height));
    let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
    window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width as usize);
    });
    pixels
}

impl Platform for HeadlessPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        HEADLESS_WINDOW.with(|slot| *slot.borrow_mut() = Some(window.clone()));
        Ok(window)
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
    pub fn until_with_timers(&self, label: &str, finished: impl Fn() -> bool) {
        let deadline = Instant::now() + DESK_TEST_TIMEOUT;
        while !finished() {
            assert!(Instant::now() < deadline, "waiting for {label}: timed out");
            slint::platform::update_timers_and_animations();
            if let Ok(event) = self.0.recv_timeout(Duration::from_millis(10)) {
                event();
            }
        }
    }

    pub fn until(&self, label: &str, finished: impl Fn() -> bool) {
        let deadline = Instant::now() + DESK_TEST_TIMEOUT;
        while !finished() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let event = self.0.recv_timeout(remaining).unwrap_or_else(|error| {
                panic!("waiting for {label}: {error}");
            });
            event();
        }
    }
}

pub(super) fn run_ui(test: impl FnOnce(UiEvents)) {
    // Slint's event-loop proxy and the authenticated site's formatting defaults
    // are process-wide. Give each headless UI test its own copies.
    const CHILD: &str = "KHITMEE_DESK_TEST_CHILD";
    const MAX_UI_CHILDREN: usize = 4;
    static ACTIVE_CHILDREN: Mutex<usize> = Mutex::new(0);
    static CHILD_EXITED: Condvar = Condvar::new();
    let thread = thread::current();
    let name = thread.name().expect("libtest names each test thread");
    if std::env::var(CHILD).as_deref() == Ok(name) {
        let (send, receive) = mpsc::channel();
        slint::platform::set_platform(Box::new(HeadlessPlatform(send))).unwrap();
        test(UiEvents(receive));
        return;
    }
    let mut child = Command::new(std::env::current_exe().unwrap());
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if name.starts_with("KHITMEE_") || name.starts_with("SLINT_") {
            child.env_remove(key);
        }
    }
    {
        let active = ACTIVE_CHILDREN.lock().unwrap();
        let mut active = CHILD_EXITED.wait_while(active, |active| *active == MAX_UI_CHILDREN).unwrap();
        *active += 1;
    }
    let child = child
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, name)
        .output();
    *ACTIVE_CHILDREN.lock().unwrap() -= 1;
    CHILD_EXITED.notify_one();
    let child = child.expect("launch headless UI test process");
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

pub(super) fn visible_element(app: &AppWindow, label: &str) -> Option<ElementHandle> {
    ElementHandle::find_by_accessible_label(app, label).find(|element| {
        element.computed_opacity() > 0.0
            && element.size().width > 0.0
            && element.size().height > 0.0
    })
}

pub(super) fn click_element(app: &AppWindow, label: &str) {
    let element =
        visible_element(app, label).unwrap_or_else(|| panic!("missing visible control {label:?}"));
    assert_ne!(
        element.accessible_enabled(),
        Some(false),
        "{label:?} is disabled"
    );
    let origin = element.absolute_position();
    let size = element.size();
    let position =
        slint::LogicalPosition::new(origin.x + size.width / 2.0, origin.y + size.height / 2.0);
    let button = PointerEventButton::Left;
    app.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    app.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    app.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
}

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
        sign_in_fixture(url, &fixture.state, &fixture.desk);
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

pub(super) fn sign_in_fixture(
    url: &str,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    let client = ErpClient::from_session_sid(url, SID).unwrap();
    state.borrow_mut().erp_client = Some(client.clone());
    state.borrow_mut().frappe_boot = Some(json!({"user": {"can_read": [DOCTYPE, "GL Entry"]}}));
    desk.borrow_mut().workspace.attach_authenticated_client(
        client,
        khitmee_erp::workspace::SessionInfo {
            user: USER.into(),
            base_url: url.into(),
            full_name: None,
            authenticated: true,
        },
    );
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

    pub fn download(body: &str) -> Self {
        Self { status: "200 OK", headers: "Content-Type: application/octet-stream\r\n", body: body.to_owned() }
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
                                .set_read_timeout(Some(DESK_TEST_TIMEOUT))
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
