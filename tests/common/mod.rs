//! A fake Moonraker on a free local port. Each server runs on its own thread for the rest of the test
//! run, so tests can run in parallel.

#![allow(dead_code)] // each test file uses a different part

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

const QUERY: &str = "/printer/objects/query?print_stats";

fn state_body(state: &str) -> String {
    format!(
        r#"{{"result":{{"eventtime":1.0,"status":{{"print_stats":{{"state":"{state}","filename":"x.gcode"}}}}}}}}"#
    )
}

/// Starts a fake Moonraker that reports `state`, and returns its base URL.
pub fn moonraker(state: &str) -> String {
    serve(200, state_body(state))
}

/// Starts a fake Moonraker that requires `X-Api-Key: <expected_key>` and otherwise returns 401.
pub fn moonraker_with_api_key(state: &str, expected_key: &str) -> String {
    let body = state_body(state);
    let expected = expected_key.to_string();
    serve_with(move |headers| {
        if headers.get("x-api-key").map(String::as_str) == Some(expected.as_str()) {
            (200, body.clone())
        } else {
            (
                401,
                r#"{"error":{"code":401,"message":"Unauthorized"}}"#.to_string(),
            )
        }
    })
}

/// Starts a server that answers the print state query with `status` and `body`, and anything else with
/// 404. Returns its base URL.
pub fn serve(status: u16, body: String) -> String {
    serve_with(move |_| (status, body.clone()))
}

type Handler = dyn Fn(&HashMap<String, String>) -> (u16, String) + Send + Sync;

fn serve_with(
    handler: impl Fn(&HashMap<String, String>) -> (u16, String) + Send + Sync + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            respond(stream, &handler);
        }
    });
    url
}

/// Starts a server that accepts connections and never answers. Returns its base URL.
pub fn silent() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        let mut open = Vec::new();
        for stream in listener.incoming().flatten() {
            open.push(stream);
        }
    });
    url
}

/// A base URL where nothing listens.
pub fn unreachable() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

fn respond(stream: TcpStream, handler: &Handler) {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let mut reader = BufReader::new(&stream);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }

    let mut headers = HashMap::new();
    let mut line = String::new();
    while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
        if let Some((name, val)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), val.trim().to_string());
        }
        line.clear();
    }

    let path = request_line.split_whitespace().nth(1).unwrap_or("");
    let (status, body) = if path == QUERY {
        handler(&headers)
    } else {
        (404, "not found".to_string())
    };
    let response = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    (&stream).write_all(response.as_bytes()).ok();
}
