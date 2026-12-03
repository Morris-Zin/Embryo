use khitmee_erp::ErpClient;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const LOGIN: &str = "POST /api/method/login";
const ACTOR: &str = "cashier@example.invalid";
const PASSWORD: &str = "test-password";
const AUTH: &str = "POST /api/method/frappe.auth.get_logged_user";

struct Request {
    route: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn read(stream: &TcpStream) -> Self {
        let mut input = BufReader::new(stream);
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        let route = line
            .trim_end()
            .strip_suffix(" HTTP/1.1")
            .unwrap()
            .to_owned();
        let mut headers = Vec::new();
        loop {
            line.clear();
            assert!(input.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.trim_end().split_once(':').unwrap();
            headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
        }
        let mut request = Self {
            route,
            headers,
            body: Vec::new(),
        };
        let length = request
            .header("content-length")
            .unwrap_or("0")
            .parse()
            .unwrap();
        request.body.resize(length, 0);
        input.read_exact(&mut request.body).unwrap();
        request
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn assert_login(&self) {
        assert_eq!(self.route, LOGIN);
        assert_eq!(self.header("cookie"), None);
        assert_eq!(self.header("x-frappe-csrf-token"), None);
        assert_eq!(
            serde_json::from_slice::<Value>(&self.body).unwrap(),
            json!({"usr": ACTOR, "pwd": PASSWORD})
        );
    }
}

fn reply(mut stream: TcpStream, status: &str, headers: &str, body: &str) {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
        body.len()
    )
    .unwrap();
}

fn serve(run: impl FnOnce(TcpListener) + Send + 'static) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    (url, thread::spawn(move || run(listener)))
}

fn exchange(listener: &TcpListener) -> (Request, TcpStream) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                return (Request::read(&stream), stream);
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) => panic!("local HTTP exchange failed: {err}"),
        }
    }
}

#[test]
fn one_login_cookie_survives_desk_redirect_and_supplies_csrf() {
    let (url, server) = serve(|listener| {
        let (request, stream) = exchange(&listener);
        request.assert_login();
        reply(
            stream,
            "200 OK",
            "Set-Cookie: sid=native-session; Path=/; HttpOnly\r\n",
            r#"{"message":"Logged In"}"#,
        );

        let (request, stream) = exchange(&listener);
        assert_eq!(request.route, "GET /app");
        assert_eq!(request.header("cookie"), Some("sid=native-session"));
        assert_eq!(request.header("x-frappe-csrf-token"), None);
        reply(stream, "302 Found", "Location: /desk\r\n", "");

        let (request, stream) = exchange(&listener);
        assert_eq!(request.route, "GET /desk");
        assert_eq!(request.header("cookie"), Some("sid=native-session"));
        reply(
            stream,
            "200 OK",
            "Content-Type: text/html\r\n",
            r#"<script>frappe.csrf_token = "native-csrf";</script>"#,
        );

        let (request, stream) = exchange(&listener);
        assert_eq!(request.route, AUTH);
        assert_eq!(request.header("cookie"), Some("sid=native-session"));
        assert_eq!(request.header("x-frappe-csrf-token"), Some("native-csrf"));
        reply(stream, "200 OK", "", &json!({"message": ACTOR}).to_string());
    });

    let session = ErpClient::login(&url, ACTOR, PASSWORD).unwrap();
    session.app_html().unwrap();
    assert_eq!(
        session
            .post_method("frappe.auth.get_logged_user", &json!({}))
            .unwrap(),
        ACTOR
    );
    server.join().unwrap();
}

#[test]
fn failed_login_returns_the_native_status() {
    for status in ["401 Unauthorized", "429 Too Many Requests"] {
        let (url, server) = serve(move |listener| {
            let (request, stream) = exchange(&listener);
            request.assert_login();
            reply(stream, status, "", "");
        });

        let error = ErpClient::login(&url, ACTOR, PASSWORD).err().unwrap();
        assert_eq!(
            error.to_string(),
            format!("ERP login failed with HTTP {status}")
        );
        server.join().unwrap();
    }
}

#[test]
fn pending_mfa_does_not_resend_credentials_or_create_a_client_cookie() {
    let (url, server) = serve(|listener| {
        let (request, stream) = exchange(&listener);
        request.assert_login();
        reply(
            stream,
            "200 OK",
            "",
            r#"{"verification":{"method":"OTP App"},"tmp_id":"challenge"}"#,
        );

        let (request, stream) = exchange(&listener);
        assert_eq!(request.route, AUTH);
        assert_eq!(request.header("cookie"), None);
        assert_eq!(request.header("x-frappe-csrf-token"), None);
        reply(
            stream,
            "403 Forbidden",
            "",
            r#"{"exception":"frappe.exceptions.PermissionError"}"#,
        );
    });

    let pending = ErpClient::login(&url, ACTOR, PASSWORD).unwrap();
    assert!(pending
        .post_method("frappe.auth.get_logged_user", &json!({}))
        .is_err());
    server.join().unwrap();
}
