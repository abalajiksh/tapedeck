//! A media server for the source tests: canned answers over real HTTP.

pub fn body(status: &str, payload: &str) -> String {
    format!(
        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        status,
        payload.len(),
        payload
    )
}

/// A stub that answers several requests, choosing a body by request path,
/// and records what it was asked.
///
/// A single-shot stub cannot cover a walk: Plex's ratings pass makes one
/// request per library section per entity kind, and the thing most worth
/// asserting is *what was asked for*.
pub async fn routed_stub(
    routes: Vec<(&'static str, String)>,
    serve: usize,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = asked.clone();
    tokio::spawn(async move {
        for _ in 0..serve {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let mut buf = [0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let line = req.lines().next().unwrap_or("").to_string();
            seen.lock().unwrap().push(line.clone());
            let payload = routes
                .iter()
                .find(|(pat, _)| line.contains(*pat))
                .map(|(_, b)| b.clone())
                .unwrap_or_else(|| "{\"MediaContainer\":{}}".to_string());
            let _ = sock.write_all(body("200 OK", &payload).as_bytes()).await;
            let _ = sock.flush().await;
        }
    });
    (format!("http://{addr}"), asked)
}
