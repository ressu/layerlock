mod common;

use std::time::{Duration, Instant};

use layerlock::moonraker::{Client, Error, State};

fn client(url: &str) -> Client {
    Client::new(url, Duration::from_secs(5))
}

#[test]
fn all_states() {
    let cases = [
        ("standby", State::Standby),
        ("printing", State::Printing),
        ("paused", State::Paused),
        ("error", State::Error),
        ("complete", State::Complete),
        (
            "unknown_future_state",
            State::Other("unknown_future_state".to_string()),
        ),
    ];
    for (moonraker_state, want) in cases {
        let url = common::moonraker(moonraker_state);
        let got = client(&url).get_state().unwrap();
        assert_eq!(got, want, "{moonraker_state}");
        assert_eq!(got.to_string(), moonraker_state);
    }
}

#[test]
fn api_key_accepted_and_rejected() {
    let url = common::moonraker_with_api_key("printing", "secret-123");

    let got = client(&url).with_api_key("secret-123").get_state().unwrap();
    assert_eq!(got, State::Printing);

    let err = client(&url).get_state().unwrap_err();
    assert!(matches!(err, Error::Unauthorized(401)), "{err:?}");
    assert_eq!(err.to_string(), "moonraker denied access (HTTP 401)");

    let err = client(&url)
        .with_api_key("wrong-key")
        .get_state()
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized(401)), "{err:?}");
}

#[test]
fn forbidden_status_is_unauthorized() {
    let url = common::serve(403, "forbidden".to_string());
    let err = client(&url).get_state().unwrap_err();
    assert!(matches!(err, Error::Unauthorized(403)), "{err:?}");
    assert_eq!(err.to_string(), "moonraker denied access (HTTP 403)");
}

#[test]
fn redirects_are_not_followed() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    let target_hit = Arc::new(AtomicBool::new(false));
    let target_hit_srv = Arc::clone(&target_hit);
    let target = TcpListener::bind("127.0.0.1:0").unwrap();
    let target_url = format!("http://{}", target.local_addr().unwrap());
    thread::spawn(move || {
        for mut stream in target.incoming().flatten() {
            target_hit_srv.store(true, Ordering::SeqCst);
            let mut buf = [0u8; 256];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        }
    });

    let redir = TcpListener::bind("127.0.0.1:0").unwrap();
    let redir_url = format!("http://{}", redir.local_addr().unwrap());
    thread::spawn(move || {
        for mut stream in redir.incoming().flatten() {
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: {target_url}/printer/objects/query?print_stats\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let err = client(&redir_url)
        .with_api_key("secret")
        .get_state()
        .unwrap_err();
    assert!(!target_hit.load(Ordering::SeqCst), "redirect was followed");
    assert!(
        matches!(
            err,
            Error::Unreachable(_) | Error::Status(302) | Error::Decode(_)
        ),
        "unexpected error: {err:?}"
    );
}

#[test]
fn trailing_slash_in_url() {
    let url = common::moonraker("printing");
    assert_eq!(
        client(&format!("{url}/")).get_state().unwrap(),
        State::Printing
    );
}

#[test]
fn unreachable() {
    let err = client(&common::unreachable()).get_state().unwrap_err();
    assert!(matches!(err, Error::Unreachable(_)), "{err:?}");
}

#[test]
fn non_ok_status() {
    let url = common::serve(404, "not found".to_string());
    let err = client(&url).get_state().unwrap_err();
    assert!(matches!(err, Error::Status(404)), "{err:?}");
    assert_eq!(err.to_string(), "moonraker returned HTTP 404");
}

#[test]
fn malformed_json() {
    for body in ["not json", r#"{"result":{}}"#] {
        let url = common::serve(200, body.to_string());
        let err = client(&url).get_state().unwrap_err();
        assert!(matches!(err, Error::Decode(_)), "{body}: {err:?}");
    }
}

#[test]
fn timeout() {
    let url = common::silent();
    let start = Instant::now();
    let err = Client::new(&url, Duration::from_millis(200))
        .get_state()
        .unwrap_err();
    assert!(matches!(err, Error::Unreachable(_)), "{err:?}");
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
}
