//! A per-session, bounded MP3 HTTP server. Never exposes the loopback proxy or local filesystem.
use anyhow::{ensure, Context, Result};
use http_body_util::Full;
use hyper::{body::{Bytes, Incoming}, header, server::conn::http1, service::service_fn, Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use std::{convert::Infallible, net::{IpAddr, Ipv4Addr, SocketAddrV4}, path::Path, sync::Arc, time::Duration};
use tokio::{net::TcpListener, task::{JoinHandle, JoinSet}};

const MAX_FILE: u64 = 128 * 1024 * 1024;
const FEATURES: &str = "DLNA.ORG_PN=MP3;DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000";
const MAX_CONNECTIONS: usize = 8;

pub struct Mp3Relay {
    urls: Vec<String>,
    task: JoinHandle<()>,
}

struct Track {
    data: Bytes,
    path: String,
}

impl Mp3Relay {
    /// `port=0` lets the OS pick a port; use a fixed port if a firewall rule is needed.
    /// The socket is bound to the local IPv4 address selected by the route to the renderer.
    pub async fn start(file: &Path, renderer: Ipv4Addr, port: u16) -> Result<Self> {
        Self::start_many(&[file], renderer, port).await
    }

    /// One listener, one random path per prepared file, a shared 128 MiB memory limit.
    /// No filesystem paths from requests are ever opened.
    pub async fn start_many(files: &[&Path], renderer: Ipv4Addr, port: u16) -> Result<Self> {
        ensure!(super::lan_address(renderer), "expected a private/link-local renderer address");
        ensure!(!files.is_empty() && files.len() <= 200, "expected 1 to 200 MP3s");
        let paths: Vec<_> = files.iter().map(|p| p.to_path_buf()).collect();
        let assets = tokio::task::spawn_blocking(move || -> Result<Vec<Bytes>> {
            use std::io::Read;
            let mut assets = Vec::new();
            let mut remaining = MAX_FILE;
            for path in paths {
                let file = std::fs::File::open(path).context("open prepared MP3")?;
                let meta = file.metadata()?;
                ensure!(meta.is_file() && meta.len() > 0 && meta.len() <= remaining,
                    "MP3 queue exceeds shared 128 MiB limit or contains an invalid file");
                let mut data = Vec::new();
                file.take(remaining + 1).read_to_end(&mut data)?;
                ensure!(!data.is_empty() && data.len() as u64 <= remaining, "MP3 queue size outside limits");
                remaining -= data.len() as u64;
                assets.push(Bytes::from(data));
            }
            Ok(assets)
        }).await??;
        let route = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        route.connect((renderer, 1900))?;
        let IpAddr::V4(local) = route.local_addr()?.ip() else { unreachable!() };
        ensure!(super::lan_address(local), "route to renderer does not use a private/link-local IPv4 interface");
        let listener = TcpListener::bind(SocketAddrV4::new(local, port)).await?;
        let port = listener.local_addr()?.port();
        let token = format!("{:016x}{:016x}", rand::random::<u64>(), rand::random::<u64>());
        let single = assets.len() == 1;
        let tracks: Vec<Track> = assets.into_iter().enumerate().map(|(i, data)| {
            let path = if single { format!("/{token}/test.mp3") } else { format!("/{token}/track{}.mp3", i + 1) };
            Track { data, path }
        }).collect();
        let urls = tracks.iter().map(|track| format!("http://{local}:{port}{}", track.path)).collect();
        eprintln!("DLNA relay: {local}:{port}, renderer {renderer}, {} bytes", tracks.iter().map(|t| t.data.len()).sum::<usize>());
        let tracks = Arc::new(tracks);
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    _ = connections.join_next(), if !connections.is_empty() => {},
                    result = listener.accept() => {
                        let (stream, peer) = match result {
                            Ok(pair) => pair,
                            Err(_) => { tokio::time::sleep(Duration::from_millis(100)).await; continue; }
                        };
                        if peer.ip() != IpAddr::V4(renderer) {
                            if std::env::var_os("LIMUSIC_DLNA_VERBOSE").is_some() {
                                eprintln!("DLNA relay: rejected connection from {}", peer.ip());
                            }
                            continue;
                        }
                        if connections.len() >= MAX_CONNECTIONS { continue; }
                        let tracks = tracks.clone();
                        connections.spawn(async move {
                            let service = service_fn(move |request: Request<Incoming>| {
                                let tracks = tracks.clone();
                                async move {
                                    let method = request.method().clone();
                                    let response = match tracks.iter().find(|t| request.uri().path_and_query().map(|p| p.as_str()) == Some(t.path.as_str())) {
                                        Some(track) => serve(request, track),
                                        None => empty(StatusCode::NOT_FOUND),
                                    };
                                    eprintln!("DLNA relay: {method} from {} -> {}", peer.ip(), response.status());
                                    Ok::<_, Infallible>(response)
                                }
                            });
                            let _ = http1::Builder::new()
                                .timer(hyper_util::rt::TokioTimer::new())
                                .header_read_timeout(Duration::from_secs(10))
                                .keep_alive(false)
                                .serve_connection(TokioIo::new(stream), service).await;
                        });
                    }
                }
            }
        });
        Ok(Self { urls, task })
    }

    pub fn url(&self) -> &str { &self.urls[0] }
    pub fn urls(&self) -> &[String] { &self.urls }

    /// Wait for the listener to close before another track binds the same fixed port.
    pub async fn shutdown(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Drop for Mp3Relay {
    fn drop(&mut self) { self.task.abort(); } // dropping the JoinSet also aborts active connections
}

/// Resolve a single HTTP range, including open-ended and suffix ranges.
fn range(input: &str, size: usize) -> Option<(usize, usize)> {
    let (a, b) = input.strip_prefix("bytes=")?.split_once('-')?;
    if size == 0 { return None; }
    let number = |s: &str| -> Option<usize> {
        if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) { return None; }
        s.parse().ok()
    };
    if a.is_empty() {
        let suffix = number(b)?;
        if suffix == 0 { return None; }
        return Some((size.saturating_sub(suffix), size - 1));
    }
    let start = number(a)?;
    let end = if b.is_empty() { size - 1 } else { number(b)?.min(size - 1) };
    (start <= end && end < size).then_some((start, end))
}

fn empty(status: StatusCode) -> Response<Full<Bytes>> {
    Response::builder().status(status).header(header::CONTENT_LENGTH, "0")
        .body(Full::new(Bytes::new())).expect("static response")
}

fn serve(req: Request<Incoming>, track: &Track) -> Response<Full<Bytes>> {
    if req.uri().path_and_query().map(|p| p.as_str()) != Some(track.path.as_str()) {
        return empty(StatusCode::NOT_FOUND);
    }
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return empty(StatusCode::METHOD_NOT_ALLOWED);
    }
    let size = track.data.len();
    let (status, start, end) = match req.headers().get(header::RANGE) {
        None => (StatusCode::OK, 0, size - 1),
        Some(value) => match value.to_str().ok().and_then(|v| range(v, size)) {
            Some((start, end)) => (StatusCode::PARTIAL_CONTENT, start, end),
            None => return Response::builder().status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                .header(header::CONTENT_LENGTH, "0").body(Full::new(Bytes::new())).unwrap(),
        },
    };
    let mut builder = Response::builder().status(status)
        .header(header::CONTENT_TYPE, "audio/mpeg")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, (end - start + 1).to_string())
        .header("transferMode.dlna.org", "Streaming")
        .header("contentFeatures.dlna.org", FEATURES)
        .header(header::CONNECTION, "close");
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
    }
    let body = if req.method() == Method::HEAD { Bytes::new() } else { track.data.slice(start..=end) };
    builder.body(Full::new(body)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn range_variants() {
        assert_eq!(range("bytes=0-", 100), Some((0, 99)));
        assert_eq!(range("bytes=20-30", 100), Some((20, 30)));
        assert_eq!(range("bytes=99-200", 100), Some((99, 99)));
        assert_eq!(range("bytes=-5", 100), Some((95, 99)));
        assert_eq!(range("bytes=-200", 100), Some((0, 99)));
        for invalid in ["bytes=100-", "bytes=5-3", "bytes=-0", "bytes=-", "bytes=0-1,4-5", "bytes=+1-3"] {
            assert_eq!(range(invalid, 100), None);
        }
        assert_eq!(range("bytes=0-", 0), None);
    }
}
