//! Small cancellable helpers for HTTP operations used by long-running TTS.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use reqwest::{RequestBuilder, Response};

#[derive(Debug)]
pub(crate) enum Error {
    Cancelled,
    Request(reqwest::Error),
    Response(String),
}

pub(crate) async fn cancellation_requested(cancel: Arc<AtomicBool>) {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub(crate) async fn send(
    request: RequestBuilder,
    cancel: Arc<AtomicBool>,
) -> Result<Response, Error> {
    tokio::select! {
        biased;
        _ = cancellation_requested(cancel.clone()) => Err(Error::Cancelled),
        response = request.send() => response.map_err(Error::Request),
    }
}

pub(crate) async fn read_bounded_body(
    mut response: Response,
    max_bytes: usize,
    label: &str,
    cancel: Arc<AtomicBool>,
) -> Result<Vec<u8>, Error> {
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(Error::Response(format!(
            "{label}が{} MiBを超えています。",
            max_bytes / 1024 / 1024
        )));
    }

    let mut body = Vec::with_capacity(max_bytes.min(64 * 1024));
    loop {
        let next_chunk = tokio::select! {
            biased;
            _ = cancellation_requested(cancel.clone()) => return Err(Error::Cancelled),
            chunk = response.chunk() => chunk.map_err(Error::Request)?,
        };
        let Some(chunk) = next_chunk else {
            break;
        };
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(Error::Response(format!(
                "{label}が{} MiBを超えています。",
                max_bytes / 1024 / 1024
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn accept_with_timeout(
        listener: TcpListener,
    ) -> std::io::Result<(std::net::TcpStream, std::net::SocketAddr)> {
        listener.set_nonblocking(true)?;
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            match listener.accept() {
                Ok(connection) => return Ok(connection),
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => return Err(error),
            }
        }
    }

    #[test]
    fn drops_a_pending_local_http_request_when_cancelled() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = accept_with_timeout(listener).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 2048];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = stream.read(&mut buffer).unwrap();
                if count == 0 {
                    return;
                }
                request.extend_from_slice(&buffer[..count]);
            }
            // Keep the peer open without sending a response so the client
            // request remains pending until the cancellation signal arrives.
            thread::sleep(Duration::from_millis(250));
        });

        let cancel = Arc::new(AtomicBool::new(false));
        let trigger = cancel.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            trigger.store(true, Ordering::Relaxed);
        });
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let started = std::time::Instant::now();
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(send(
                client.get(format!("http://{address}/pending")),
                cancel,
            ));

        assert!(
            matches!(result, Err(Error::Cancelled)),
            "pending local request ended with an unexpected result: {result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        canceller.join().unwrap();
        server.join().unwrap();
    }

    #[test]
    fn drops_a_stalled_local_response_body_when_cancelled() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = accept_with_timeout(listener).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = stream.read(&mut buffer).unwrap();
                if count == 0 {
                    return;
                }
                request.extend_from_slice(&buffer[..count]);
            }
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            stream.flush().unwrap();
            thread::sleep(Duration::from_millis(250));
        });

        let cancel = Arc::new(AtomicBool::new(false));
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let started = std::time::Instant::now();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = runtime.block_on(async {
            let response = send(
                client.get(format!("http://{address}/stalled-body")),
                cancel.clone(),
            )
            .await
            .unwrap();
            let trigger = cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                trigger.store(true, Ordering::Relaxed);
            });
            read_bounded_body(response, 1024, "local mock audio", cancel).await
        });

        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(1));
        server.join().unwrap();
    }

    #[test]
    fn enforces_size_limit_for_unknown_length_chunked_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = accept_with_timeout(listener).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = stream.read(&mut buffer).unwrap();
                if count == 0 {
                    return;
                }
                request.extend_from_slice(&buffer[..count]);
            }
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
                )
                .unwrap();
            stream.flush().unwrap();
        });

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let response = send(
                    client.get(format!("http://{address}/chunked")),
                    Arc::new(AtomicBool::new(false)),
                )
                .await
                .unwrap();
                read_bounded_body(
                    response,
                    4,
                    "local mock audio",
                    Arc::new(AtomicBool::new(false)),
                )
                .await
            });

        assert!(matches!(result, Err(Error::Response(_))));
        server.join().unwrap();
    }
}
