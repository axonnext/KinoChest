//! A local HTTP server for tests that talk to OMDb, TVDb, TMDB, and IMDb's files.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

/// One request the server saw.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    /// Path and query.
    pub target: String,
    pub authorization: String,
    pub body: String,
}

/// The request log and lifetime of a loopback fixture. Dropping this handle stops the
/// listener and joins its thread, including on a test assertion failure.
pub struct TestServer {
    log: Arc<Mutex<Vec<Seen>>>,
    stop: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    pub fn lock(&self) -> std::sync::LockResult<std::sync::MutexGuard<'_, Vec<Seen>>> {
        self.log.lock()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Answers requests on a local port. Each route is (method, text the request target contains,
/// status, body); the first unused route that matches answers, once. Anything else gets 404.
/// Returns the base URL (`http://127.0.0.1:port`) and the requests seen, in order.
pub fn serve(routes: Vec<(&'static str, &'static str, u16, String)>) -> (String, TestServer) {
    serve_bytes(
        routes
            .into_iter()
            .map(|(method, part, status, body)| (method, part, status, body.into_bytes()))
            .collect(),
    )
}

/// A route [`serve_bytes`] answers: (method, text the request target contains, status, body).
type Route = (&'static str, &'static str, u16, Vec<u8>);

/// [`serve`], with bodies that need not be text (a gzipped file, say).
pub fn serve_bytes(routes: Vec<Route>) -> (String, TestServer) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let (stop, shutdown) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut routes: Vec<Option<Route>> = routes.into_iter().map(Some).collect();
        loop {
            if shutdown.try_recv().is_ok() {
                break;
            }
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    if shutdown.recv_timeout(Duration::from_millis(5))
                        != Err(mpsc::RecvTimeoutError::Timeout)
                    {
                        break;
                    }
                    continue;
                }
                Err(_) => break,
            };
            // On Windows an accepted socket keeps the listener's non-blocking mode, so a
            // request that had not arrived yet read as an error and the connection was dropped
            // unanswered (the client saw it reset). Read in blocking mode, within the timeouts
            // below, as on Linux.
            let _ = stream.set_nonblocking(false);
            let timeout = Some(Duration::from_secs(2));
            let _ = stream.set_read_timeout(timeout);
            let _ = stream.set_write_timeout(timeout);
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let target = parts.next().unwrap_or("").to_string();
            let mut length = 0usize;
            let mut authorization = String::new();
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                    break;
                }
                let lower = header.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap_or(0);
                }
                if lower.starts_with("authorization:") {
                    authorization = header["authorization:".len()..].trim().to_string();
                }
            }
            let mut body = vec![0u8; length];
            let _ = reader.read_exact(&mut body);
            log.lock().unwrap().push(Seen {
                method: method.clone(),
                target: target.clone(),
                authorization,
                body: String::from_utf8_lossy(&body).into_owned(),
            });
            let found = routes.iter_mut().find(|route| {
                route
                    .as_ref()
                    .is_some_and(|(m, part, _, _)| *m == method && target.contains(part))
            });
            let (status, body) = match found.and_then(Option::take) {
                Some((_, _, status, body)) => (status, body),
                None => (
                    404,
                    br#"{"status":"failure","message":"Not Found","data":null}"#.to_vec(),
                ),
            };
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    (
        format!("http://{addr}"),
        TestServer {
            log: seen,
            stop,
            worker: Some(worker),
        },
    )
}
