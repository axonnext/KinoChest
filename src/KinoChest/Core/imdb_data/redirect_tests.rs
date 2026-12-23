//! Metadata requests carry credentials. Public IMDb downloads can follow a
//! redirect, but the final response must still be a complete ratings file.

use super::{RATINGS_FILE, Ratings, client, download};
use crate::Core::{replies::metadata_client, test_server::serve_bytes};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

// The regular test server handles the destination. This first hop also needs
// to send a Location header and drain a possible provider login request.
fn redirect<T>(code: u16, location: &str, request: impl FnOnce(&str) -> T) -> T {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    thread::scope(|scope| {
        scope.spawn(|| {
            let timeout = Duration::from_secs(5);
            let start = Instant::now();
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(start.elapsed() < timeout, "no request to the first hop");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("loopback listener failed: {e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(timeout)).unwrap();
            stream.set_write_timeout(Some(timeout)).unwrap();
            let mut reader = BufReader::new(&stream);
            let mut length = 0;
            for line in reader.by_ref().lines() {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse::<u64>().unwrap();
                }
            }
            let drained = std::io::copy(&mut reader.take(length), &mut std::io::sink()).unwrap();
            assert_eq!(drained, length);
            write!(
                stream,
                "HTTP/1.1 {code} Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        });
        request(&base)
    })
}

#[test]
fn metadata_redirects_never_replay_a_query_token_or_login_body() {
    let (other, seen) = serve_bytes(Vec::new());
    let timeout = Duration::from_secs(5);
    let http = metadata_client(timeout, timeout, true).unwrap();
    for code in [302, 307, 308] {
        let response = redirect(code, &format!("{other}/second"), |base| {
            let request = match code {
                302 => http.get(format!("{base}/?apikey=fixture-only")),
                307 => http.post(format!("{base}/login")).body("fixture-only"),
                _ => http
                    .get(format!("{base}/series"))
                    .bearer_auth("fixture-only"),
            };
            request.send().unwrap()
        });
        assert_eq!(response.status().as_u16(), code);
    }
    assert!(seen.lock().unwrap().is_empty());
}

fn redirected_ratings(status: u16) -> Result<Ratings, String> {
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(b"tconst\taverageRating\tnumVotes\ntt0100090\t5.9\t428\n")
        .unwrap();
    let (other, seen) = serve_bytes(vec![("GET", "/snapshot", status, gzip.finish().unwrap())]);
    let http = client(true).unwrap();
    let ratings = redirect(302, &format!("{other}/snapshot"), |base| {
        download(
            &http,
            base,
            RATINGS_FILE,
            &AtomicBool::new(false),
            |input| Ratings::read(input, 1234),
        )
    });
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].target, "/snapshot");
    assert!(requests[0].authorization.is_empty());
    ratings
}

#[test]
fn public_ratings_download_follows_the_redirect_and_reads_the_snapshot() {
    let ratings = redirected_ratings(200).unwrap();
    assert_eq!(ratings.of("tt0100090").as_deref(), Some("5.9"));
    assert_eq!(ratings.taken(), 1234);
}

#[test]
fn a_redirected_partial_snapshot_is_rejected_even_if_the_gzip_member_is_valid() {
    let error = redirected_ratings(206).unwrap_err();
    assert!(error.contains("HTTP 206"), "{error}");
}
