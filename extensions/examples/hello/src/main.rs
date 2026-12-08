//! Sample extension. It listens on the unix socket named by `PDM_EXT_SOCKET` and answers one HTTP
//! request per connection, which is how the manager proxies `/ext/hello/api/...`.

use std::env;
use std::path::PathBuf;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let socket = env::var("PDM_EXT_SOCKET").unwrap_or_else(|_| {
        eprintln!("PDM_EXT_SOCKET is not set");
        std::process::exit(1);
    });
    let path = PathBuf::from(&socket);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap_or_else(|err| {
        eprintln!("failed to bind {socket}: {err}");
        std::process::exit(1);
    });
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(handle(stream));
            }
            Err(err) => {
                eprintln!("accept failed: {err}");
            }
        }
    }
}

async fn handle(mut stream: UnixStream) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    loop {
        match stream.read(&mut tmp).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
                if buf.len() > 64 * 1024 {
                    return;
                }
            }
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let path = head
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/");
    let (status, reason, body) = match path {
        "/" | "/ping" => (200, "OK", r#"{"pong":true}"#),
        _ => (404, "Not Found", r#"{"error":"not found"}"#),
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
}
