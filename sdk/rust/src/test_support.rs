//! In-process JSON-RPC node for tests: a loopback HTTP server that answers
//! each request through a handler and records every request it served.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

/// Handler outcome: `Ok(result)` or `Err(error object)`.
pub(crate) type Reply = std::result::Result<Value, Value>;

pub(crate) struct FakeNode {
    pub url: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl FakeNode {
    pub fn start(handler: impl Fn(&str, &Value) -> Reply + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let url = format!("http://{}", listener.local_addr().expect("local addr"));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                serve(stream, &handler, &recorded);
            }
        });
        Self { url, requests }
    }

    /// Params of every request for `method`, in arrival order.
    pub fn params_of(&self, method: &str) -> Vec<Value> {
        self.requests
            .lock()
            .expect("requests lock")
            .iter()
            .filter(|request| request["method"] == method)
            .map(|request| request["params"].clone())
            .collect()
    }
}

fn serve(
    mut stream: TcpStream,
    handler: &impl Fn(&str, &Value) -> Reply,
    recorded: &Mutex<Vec<Value>>,
) {
    let Some(body) = read_body(&mut stream) else {
        return;
    };
    let request: Value = serde_json::from_slice(&body).expect("JSON-RPC request body");
    recorded
        .lock()
        .expect("requests lock")
        .push(request.clone());

    let method = request["method"].as_str().unwrap_or_default();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let mut response = json!({ "jsonrpc": "2.0", "id": request["id"] });
    match handler(method, &params) {
        Ok(result) => response["result"] = result,
        Err(error) => response["error"] = error,
    }
    let payload = response.to_string();
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        payload.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(payload.as_bytes());
}

fn read_body(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..n]);
        if let Some(position) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_ascii_lowercase();
    let length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse().ok())?;
    while buffer.len() < header_end + length {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..n]);
    }
    Some(buffer[header_end..header_end + length].to_vec())
}
