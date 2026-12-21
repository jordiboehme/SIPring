#![allow(dead_code)]
//! A scripted fake phone and helpers to call the app without a real port.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sipring::{App, Settings, router};
use tempfile::TempDir;
use tokio::net::UdpSocket;
use tower::ServiceExt;

type Handler = Box<dyn FnMut(&str) -> Vec<String> + Send>;

pub struct FakePhone {
    pub port: u16,
    received: Arc<Mutex<Vec<String>>>,
}

impl FakePhone {
    pub async fn start(handler: impl FnMut(&str) -> Vec<String> + Send + 'static) -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = socket.local_addr().unwrap().port();
        let received = Arc::new(Mutex::new(Vec::new()));
        let log = received.clone();
        let mut handler: Handler = Box::new(handler);
        tokio::spawn(async move {
            let mut buffer = [0u8; 65535];
            loop {
                let (len, from) = socket.recv_from(&mut buffer).await.unwrap();
                let message = String::from_utf8(buffer[..len].to_vec()).unwrap();
                log.lock().unwrap().push(message.clone());
                for response in handler(&message) {
                    socket.send_to(response.as_bytes(), from).await.unwrap();
                }
            }
        });
        Self { port, received }
    }

    /// Rings until it gets a CANCEL, like a real phone nobody answers.
    pub async fn ringing() -> Self {
        Self::start(ring_until_cancel).await
    }

    pub fn requests(&self, method: &str) -> Vec<String> {
        let start = format!("{method} ");
        let received = self.received.lock().unwrap();
        received
            .iter()
            .filter(|m| m.starts_with(&start))
            .cloned()
            .collect()
    }

    pub async fn wait_for(&self, method: &str) -> String {
        for _ in 0..300 {
            if let Some(message) = self.requests(method).first() {
                return message.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the phone got no {method}");
    }
}

pub fn ring_until_cancel(message: &str) -> Vec<String> {
    if message.starts_with("INVITE ") {
        vec![reply(message, "180 Ringing", "", None)]
    } else if message.starts_with("CANCEL ") {
        vec![
            reply(message, "200 OK", "", None),
            reply(message, "487 Request Terminated", "gig1", Some("1 INVITE")),
        ]
    } else {
        vec![]
    }
}

pub fn header<'a>(message: &'a str, name: &str) -> &'a str {
    message
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
        .unwrap_or_else(|| panic!("no {name} in {message}"))
}

/// A response with the headers of the request. `cseq` answers another transaction.
pub fn reply(request: &str, status: &str, to_tag: &str, cseq: Option<&str>) -> String {
    let tag = if to_tag.is_empty() {
        String::new()
    } else {
        format!(";tag={to_tag}")
    };
    format!(
        "SIP/2.0 {status}\r\nVia: {}\r\nFrom: {}\r\nTo: {}{tag}\r\nCall-ID: {}\r\nCSeq: {}\r\nContent-Length: 0\r\n\r\n",
        header(request, "Via"),
        header(request, "From"),
        header(request, "To"),
        header(request, "Call-ID"),
        cseq.unwrap_or_else(|| header(request, "CSeq")),
    )
}

pub struct Response {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub text: String,
}

impl Response {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or_else(|e| panic!("{e}: {}", self.text))
    }
}

pub struct TestApp {
    pub app: Arc<App>,
    router: Router,
    dir: Arc<TempDir>,
}

impl TestApp {
    pub fn new() -> Self {
        Self::with(|_| {})
    }

    pub fn with(change: impl FnOnce(&mut Settings)) -> Self {
        Self::in_dir(Arc::new(TempDir::new().unwrap()), change)
    }

    /// Another node on the same data directory.
    pub fn second_node(&self) -> Self {
        Self::in_dir(self.dir.clone(), |_| {})
    }

    fn in_dir(dir: Arc<TempDir>, change: impl FnOnce(&mut Settings)) -> Self {
        let mut settings = Settings {
            data_dir: dir.path().into(),
            ..Settings::default()
        };
        change(&mut settings);
        let app = App::new(settings);
        let peer = SocketAddr::from(([127, 0, 0, 1], 5555));
        Self {
            router: router(app.clone()).layer(MockConnectInfo(peer)),
            app,
            dir,
        }
    }

    pub fn path(&self, file: &str) -> std::path::PathBuf {
        self.dir.path().join(file)
    }

    pub async fn send(&self, request: Request<Body>) -> Response {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Response {
            status,
            headers,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    pub async fn call(&self, method: &str, path: &str, body: Option<Value>) -> Response {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "ring.local:8080");
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        };
        self.send(request.unwrap()).await
    }

    pub async fn get(&self, path: &str) -> Response {
        self.call("GET", path, None).await
    }

    pub async fn create(&self, change: Value) -> Value {
        let mut body = json!({
            "name": "Front Door", "sip_user": "**610",
            "sip_server": "127.0.0.1", "caller_name": "Klingel (Haustür)",
        });
        for (key, value) in change.as_object().unwrap() {
            body[key] = value.clone();
        }
        let response = self.call("POST", "/api/configs", Some(body)).await;
        assert_eq!(response.status, StatusCode::CREATED, "{}", response.text);
        response.json()
    }
}
