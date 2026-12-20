// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A request cut when it stops moving, not when it is slow.
//!
//! reqwest bounds a request by its total (`timeout`), which cuts a large
//! body on a slow link however steadily it moves, or by the pause between
//! two reads of the answer (`read_timeout`). Nothing it offers sees a body
//! on its way out: `read_timeout` runs from the send to the head of the
//! answer as one deadline, never put back while the body goes, so it cuts a
//! long upload as a total does, and a stalled one waits it out.
//!
//! Here a request carries a [`Progress`]: every piece of its body that the
//! connection takes ([`watched_body`]: hyper asks for the next one when the
//! one before is on its way, so a peer that stops reading stops them) and
//! every piece of the answer read moves it, and [`unless_stalled`] gives the
//! request up once nothing moved for the idle time. A request that carries
//! nothing, or whose body is small, moves when its answer comes: for it the
//! idle time is the time to the answer, as a total was.

use std::convert::Infallible;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt as _;
use tokio::time::Instant;

/// The pieces a watched body goes out in.
pub const PIECE: usize = 16 << 10;

/// The smallest body sent as a watched one; a smaller one goes whole, as
/// before, and a client may send it again by itself (a stream of HTTP/2
/// refused by the server: reqwest repeats a request whose body it can copy).
pub const WATCHED_FROM: usize = 64 << 10;

/// When a request last moved. Clones share it.
#[derive(Clone, Debug)]
pub struct Progress {
    since: Instant,
    /// Milliseconds from `since` to the last move.
    moved: Arc<AtomicU64>,
}

impl Default for Progress {
    fn default() -> Self {
        Self::new()
    }
}

impl Progress {
    /// A request that moved now: the time to the first move counts from here.
    pub fn new() -> Self {
        Self {
            since: Instant::now(),
            moved: Arc::new(AtomicU64::new(0)),
        }
    }

    /// The request moved: a piece of its body went or a piece of the answer came.
    pub fn moved(&self) {
        let at = self.since.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.moved.fetch_max(at, Ordering::Relaxed);
    }

    /// When it last moved.
    pub fn last(&self) -> Instant {
        self.since + Duration::from_millis(self.moved.load(Ordering::Relaxed))
    }
}

/// The request gave nothing and took nothing for so long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stalled(pub Duration);

impl std::fmt::Display for Stalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the request stalled: nothing moved for {} ms",
            self.0.as_millis()
        )
    }
}

impl std::error::Error for Stalled {}

/// `body` as a body whose every piece taken by the connection moves
/// `progress`. Its length is told as the whole body's: the caller sets
/// `Content-Length` to `len`, so the request goes on the wire as the same
/// bytes as an unwatched one (no chunked encoding).
pub fn watched_body(body: Vec<u8>, progress: &Progress) -> reqwest::Body {
    let whole = Bytes::from(body);
    let pieces: Vec<Bytes> = (0..whole.len())
        .step_by(PIECE)
        .map(|at| whole.slice(at..(at + PIECE).min(whole.len())))
        .collect();
    let progress = progress.clone();
    let stream = futures_util::stream::iter(pieces).map(move |piece| {
        progress.moved();
        Ok::<Bytes, Infallible>(piece)
    });
    reqwest::Body::wrap_stream(stream)
}

/// `request`, given up once `progress` did not move for `idle`.
pub async fn unless_stalled<F: Future>(
    progress: &Progress,
    idle: Duration,
    request: F,
) -> Result<F::Output, Stalled> {
    tokio::pin!(request);
    loop {
        let deadline = progress.last() + idle;
        tokio::select! {
            out = &mut request => return Ok(out),
            _ = tokio::time::sleep_until(deadline) => {
                // A move meanwhile puts the deadline further.
                if progress.last() + idle <= Instant::now() {
                    return Err(Stalled(idle));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: Duration = Duration::from_secs(1);

    /// A request that keeps moving outlives the idle time many times over.
    #[tokio::test]
    async fn a_request_that_moves_is_not_cut() {
        let progress = Progress::new();
        let mover = progress.clone();
        let request = async move {
            for _ in 0..12 {
                tokio::time::sleep(IDLE / 4).await;
                mover.moved();
            }
            "done"
        };
        let started = Instant::now();
        let out = unless_stalled(&progress, IDLE, request).await;
        assert_eq!(out, Ok("done"));
        assert!(
            started.elapsed() >= IDLE * 2,
            "it went on past the idle time"
        );
    }

    /// A request that stops moving is given up the idle time after its last move.
    #[tokio::test]
    async fn a_request_that_stops_is_given_up_after_the_idle_time() {
        let progress = Progress::new();
        let mover = progress.clone();
        let request = async move {
            for _ in 0..3 {
                tokio::time::sleep(IDLE / 4).await;
                mover.moved();
            }
            std::future::pending::<()>().await
        };
        let started = Instant::now();
        let out = tokio::time::timeout(
            Duration::from_secs(30),
            unless_stalled(&progress, IDLE, request),
        )
        .await
        .expect("given up, not waited for");
        assert_eq!(out, Err(Stalled(IDLE)));
        assert!(
            started.elapsed() >= IDLE + IDLE * 3 / 4,
            "counted from the last move"
        );
    }

    /// A watched body goes on the wire as the same bytes under the same
    /// `Content-Length` as a whole one, and moves its progress as it goes.
    #[tokio::test]
    async fn a_watched_body_goes_as_the_same_bytes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let data: Vec<u8> = (0..(PIECE * 3 + 100)).map(|i| (i % 251) as u8).collect();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let length = data.len();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut seen = Vec::new();
            let mut buf = vec![0u8; 1 << 16];
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                seen.extend_from_slice(&buf[..n]);
                let head = seen.windows(4).position(|w| w == b"\r\n\r\n");
                if n == 0 || head.is_some_and(|end| seen.len() >= end + 4 + length) {
                    break;
                }
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            seen
        });
        let progress = Progress::new();
        let client = crate::builder_on(
            messenger_vlink::Net::new(),
            Duration::from_secs(5),
            Duration::from_secs(30),
        )
        .unwrap()
        .build()
        .unwrap();
        let answer = client
            .put(format!("http://{addr}/v1/o/k"))
            .header("content-length", length.to_string())
            .body(watched_body(data.clone(), &progress))
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status(), 200);
        let seen = server.await.unwrap();
        let end = seen.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&seen[..end]).to_ascii_lowercase();
        assert!(
            head.contains(&format!("content-length: {length}")),
            "{head}"
        );
        assert!(!head.contains("transfer-encoding"), "{head}");
        assert_eq!(&seen[end + 4..], data.as_slice());
    }

    /// A server on loopback that hands every connection to `serve` once the
    /// head of its request is read, with what came after the head.
    async fn raw_server<F, Fut>(serve: F) -> String
    where
        F: Fn(tokio::net::TcpStream, Vec<u8>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        use tokio::io::AsyncReadExt;
        // A small receive buffer, for every connection it takes: what the
        // client hands over then waits for the server to read it, as on a
        // slow link, and is not held whole by the loopback (megabytes of
        // it in Linux, where an upload the server reads slowly would
        // otherwise be handed over at once and then not move at all).
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(16 << 10).unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = socket.listen(64).unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut seen = Vec::new();
                let mut buf = [0u8; 4096];
                let head = loop {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break None,
                        Ok(n) => seen.extend_from_slice(&buf[..n]),
                    }
                    if let Some(end) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(end + 4);
                    }
                };
                if let Some(end) = head {
                    let rest = seen.split_off(end);
                    tokio::spawn(serve(socket, rest));
                }
            }
        });
        format!("http://{addr}")
    }

    /// The client total of the tests: what alone cut a request before.
    const TOTAL: Duration = Duration::from_millis(300);

    /// What the app's `send_limited` does with a request of the vault, in
    /// the times of a test: the kept client of a short total, the
    /// request's own timeout far longer (`ceiling`; none: the client's),
    /// a body of its size watched, the head and every piece of the answer a
    /// move, the whole given up once nothing moved for `idle`.
    async fn send(
        kept: &crate::Kept,
        method: reqwest::Method,
        url: String,
        body: Vec<u8>,
        ceiling: Option<Duration>,
        idle: Duration,
    ) -> Result<(u16, Vec<u8>), String> {
        let client = kept
            .client("127.0.0.1", Duration::from_secs(5), TOTAL, "")
            .unwrap();
        let progress = Progress::new();
        let exchange = async {
            let mut builder = client.request(method, url);
            if let Some(ceiling) = ceiling {
                builder = builder.timeout(ceiling);
            }
            if !body.is_empty() {
                builder = builder
                    .header("content-length", body.len().to_string())
                    .body(watched_body(body, &progress));
            }
            let mut answer = builder.send().await.map_err(|e| format!("{e:?}"))?;
            progress.moved();
            let status = answer.status().as_u16();
            let mut got = Vec::new();
            while let Some(piece) = answer.chunk().await.map_err(|e| format!("{e:?}"))? {
                progress.moved();
                got.extend_from_slice(&piece);
            }
            Ok((status, got))
        };
        let sent = tokio::time::timeout(
            Duration::from_secs(60),
            unless_stalled(&progress, idle, exchange),
        )
        .await
        .expect("cut, not waited for");
        sent.map_err(|stalled| stalled.to_string())?
    }

    const LONG: Option<Duration> = Some(Duration::from_secs(120));

    /// An answer that keeps coming, slowly, is read whole long past the
    /// total of the client; the same answer under that total alone is cut.
    /// The request's own timeout takes no client of its own.
    #[tokio::test]
    async fn a_slow_answer_that_moves_is_read_whole() {
        use tokio::io::AsyncWriteExt;
        const PIECES: usize = 20;
        let every = Duration::from_millis(100);
        let base = raw_server(move |mut socket, _| async move {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                PIECES * PIECE
            );
            if socket.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            for n in 0..PIECES {
                tokio::time::sleep(every).await;
                if socket.write_all(&vec![n as u8; PIECE]).await.is_err() {
                    return;
                }
            }
        })
        .await;
        let kept = crate::Kept::on(messenger_vlink::Net::new());
        let started = Instant::now();
        let (status, body) = send(
            &kept,
            reqwest::Method::GET,
            format!("{base}/v1/o/a"),
            Vec::new(),
            LONG,
            IDLE,
        )
        .await
        .expect("an answer that moves");
        assert_eq!((status, body.len()), (200, PIECES * PIECE));
        assert!(body.ends_with(&[(PIECES - 1) as u8; PIECE]));
        assert!(
            started.elapsed() >= every * PIECES as u32,
            "past the total of the client"
        );

        let cut = send(
            &kept,
            reqwest::Method::GET,
            format!("{base}/v1/o/a"),
            Vec::new(),
            None,
            IDLE,
        )
        .await
        .expect_err("the total of the client alone cuts it");
        assert!(cut.contains("TimedOut"), "{cut}");
        assert_eq!(kept.built(), 1, "one kept client for both");
    }

    /// Half an answer, then silence: given up the idle time after.
    #[tokio::test]
    async fn an_answer_that_stalls_is_given_up() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let base = raw_server(|mut socket, _| async move {
            let head = "HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\n";
            if socket.write_all(head.as_bytes()).await.is_ok()
                && socket.write_all(&[7u8; 50_000]).await.is_ok()
            {
                let mut buf = [0u8; 16];
                let _ = socket.read(&mut buf).await;
            }
        })
        .await;
        let kept = crate::Kept::on(messenger_vlink::Net::new());
        let started = Instant::now();
        let err = send(
            &kept,
            reqwest::Method::GET,
            format!("{base}/v1/o/b"),
            Vec::new(),
            LONG,
            IDLE,
        )
        .await
        .expect_err("half an answer");
        assert!(err.contains("nothing moved"), "{err}");
        assert!(started.elapsed() >= IDLE);
    }

    /// A server that stops reading an upload: the pieces stop going, and
    /// the request is given up the idle time after. reqwest alone would
    /// wait for the request's whole timeout.
    #[tokio::test]
    async fn an_upload_nobody_reads_is_given_up() {
        use tokio::io::AsyncReadExt;
        let base = raw_server(|mut socket, _| async move {
            let mut buf = vec![0u8; 1 << 20];
            let _ = socket.read(&mut buf).await;
            std::future::pending::<()>().await;
            drop(socket);
        })
        .await;
        let kept = crate::Kept::on(messenger_vlink::Net::new());
        let started = Instant::now();
        let err = send(
            &kept,
            reqwest::Method::PUT,
            format!("{base}/v1/o/c"),
            vec![5u8; 64 << 20],
            LONG,
            IDLE,
        )
        .await
        .expect_err("an upload nobody reads");
        assert!(err.contains("nothing moved"), "{err}");
        assert!(started.elapsed() >= IDLE);
    }

    /// An upload the server reads slowly but steadily goes whole, past the
    /// total of the client, as the same bytes.
    #[tokio::test]
    async fn a_slow_upload_that_moves_goes_whole() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const LEN: usize = 4 << 20;
        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
        let base = raw_server(move |mut socket, first| {
            let tx = tx.clone();
            async move {
                let mut seen = first;
                let mut buf = vec![0u8; 256 << 10];
                // A pause after every 256 KiB read: sixteen of them, more
                // than the client's total together, and the whole upload
                // well inside the idle limit even when the loopback took
                // all of it at once (what moves then is not seen by the
                // client until the answer).
                let mut since_pause = 0;
                while seen.len() < LEN {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            seen.extend_from_slice(&buf[..n]);
                            since_pause += n;
                        }
                    }
                    if since_pause >= 256 << 10 {
                        since_pause = 0;
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                }
                let _ = socket
                    .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n")
                    .await;
                let _ = tx.send(seen).await;
            }
        })
        .await;
        let kept = crate::Kept::on(messenger_vlink::Net::new());
        let body: Vec<u8> = (0..LEN).map(|i| (i % 253) as u8).collect();
        let started = Instant::now();
        let (status, _) = send(
            &kept,
            reqwest::Method::PUT,
            format!("{base}/v1/o/d"),
            body.clone(),
            LONG,
            IDLE,
        )
        .await
        .expect("an upload that moves");
        assert_eq!(status, 201);
        assert!(started.elapsed() >= TOTAL, "past the total of the client");
        let mut rx = rx;
        assert_eq!(rx.recv().await.expect("what the server read"), body);
    }

    /// A request that carries nothing and gets no answer: the idle time is
    /// its time to the answer; under the client's total alone, that total.
    #[tokio::test]
    async fn a_small_request_without_an_answer_ends_at_its_short_limit() {
        let base = raw_server(|socket, _| async move {
            std::future::pending::<()>().await;
            drop(socket);
        })
        .await;
        let kept = crate::Kept::on(messenger_vlink::Net::new());
        let started = Instant::now();
        let err = send(
            &kept,
            reqwest::Method::GET,
            format!("{base}/v1/o?prefix=x"),
            Vec::new(),
            LONG,
            IDLE,
        )
        .await
        .expect_err("no answer");
        assert!(err.contains("nothing moved"), "{err}");
        assert!(started.elapsed() >= IDLE);

        let started = Instant::now();
        let err = send(
            &kept,
            reqwest::Method::GET,
            format!("{base}/v1/o?prefix=x"),
            Vec::new(),
            None,
            Duration::from_secs(30),
        )
        .await
        .expect_err("no answer");
        assert!(err.contains("TimedOut"), "the total of the client: {err}");
        assert!(started.elapsed() >= TOTAL);
    }
}
