use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub struct SlowDesk {
    pub url: String,
    routes: Arc<Mutex<Vec<String>>>,
    pub peak: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl SlowDesk {
    pub fn new(latency: Duration, reply: fn(&str) -> (&'static str, String)) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let routes = Arc::new(Mutex::new(Vec::new()));
        let peak = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let in_flight = Arc::new(AtomicUsize::new(0));
        {
            let (routes, peak, stop) = (routes.clone(), peak.clone(), stop.clone());
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let Ok((stream, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    };
                    let (routes, peak, in_flight) = (routes.clone(), peak.clone(), in_flight.clone());
                    thread::spawn(move || {
                        stream.set_nonblocking(false).unwrap();
                        let route = read_route(&stream);
                        let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        thread::sleep(latency);
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                        let (content_type, body) = reply(&route);
                        routes.lock().unwrap().push(route);
                        let mut stream = stream;
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len(),
                        );
                    });
                }
            });
        }
        Self { url, routes, peak, stop }
    }

    pub fn routes(&self) -> Vec<String> {
        self.routes.lock().unwrap().clone()
    }
}

impl Drop for SlowDesk {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn read_route(stream: &TcpStream) -> String {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let route = line.trim_end().trim_end_matches(" HTTP/1.1").to_owned();
    let mut length = 0;
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.trim_end().split_once(':') {
            if key.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let body = String::from_utf8(body).unwrap();
    if route.contains("getdoctype") || route.ends_with("frappe.desk.reportview.get") {
        let doctype: serde_json::Value = serde_json::from_str(&body).unwrap();
        format!("{route} {}", doctype["doctype"].as_str().unwrap())
    } else {
        route
    }
}
