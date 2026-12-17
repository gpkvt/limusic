//! Independent standard DLNA handoff; no QPlay or desktop queue polling.
use anyhow::{bail, ensure, Context, Result};
use hyper::body::Bytes;
use limusic_dlna::{renderer_at, Mp3Relay, Renderer};
use reqwest::Url;
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};

const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MAX_TRACKS: usize = 64;

fn http_url(value: &str) -> Result<Url> {
    let url = Url::parse(value).context("invalid HTTP audio URL")?;
    ensure!(
        url.scheme() == "http"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "use an HTTP audio URL without credentials, query parameters or fragments"
    );
    Ok(url)
}

fn concat_filter(count: usize) -> String {
    let mut filter = String::new();
    for i in 0..count {
        filter.push_str(&format!(
            "[{i}:a:0]aresample=44100,aformat=sample_fmts=fltp:sample_rates=44100:channel_layouts=stereo,asetpts=PTS-STARTPTS[a{i}];"
        ));
    }
    for i in 0..count {
        filter.push_str(&format!("[a{i}]"));
    }
    filter.push_str(&format!("concat=n={count}:v=0:a=1[out]"));
    filter
}

/// Encode once, before touching the speaker. Cap output memory and conversion time.
async fn prepare(files: &[PathBuf]) -> Result<Bytes> {
    ensure!(!files.is_empty() && files.len() <= MAX_TRACKS, "expected 1 to 64 local audio files");
    let mut command = Command::new("ffmpeg");
    command.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-xerror"]);
    for file in files {
        let path = file.canonicalize().context("resolve local audio file")?;
        ensure!(path.is_file(), "expected a regular local audio file");
        command.args(["-protocol_whitelist", "file", "-i"]).arg(path);
    }
    command
        .arg("-filter_complex")
        .arg(concat_filter(files.len()))
        .args([
            "-map",
            "[out]",
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "192k",
            "-ar",
            "44100",
            "-ac",
            "2",
            "-id3v2_version",
            "0",
            "-write_xing",
            "0",
            "-f",
            "mp3",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    let mut child = command.spawn().context("start system ffmpeg")?;
    let stdout = child.stdout.take().context("capture ffmpeg audio")?;
    let mut data = Vec::new();
    let result = tokio::time::timeout(Duration::from_secs(600), async {
        stdout.take(MAX_BYTES + 1).read_to_end(&mut data).await?;
        ensure!(
            !data.is_empty() && data.len() as u64 <= MAX_BYTES,
            "playlist exceeds 128 MiB MP3 limit or produced no audio"
        );
        ensure!(child.wait().await?.success(), "ffmpeg conversion failed");
        Ok::<(), anyhow::Error>(())
    })
    .await;
    match result {
        Ok(Ok(())) => Ok(Bytes::from(data)),
        Ok(Err(error)) => {
            let _ = child.kill().await;
            Err(error)
        }
        Err(_) => {
            let _ = child.kill().await;
            bail!("playlist preparation timed out after ten minutes")
        }
    }
}

async fn stop_owned(renderer: &Renderer, uri: &str) {
    if renderer.current_uri().await.as_deref().ok() == Some(uri) {
        if let Err(error) = renderer.stop().await {
            eprintln!("Stop: {error}");
        }
    }
}

async fn start(renderer: &Renderer, uri: &str) -> Result<()> {
    renderer.load(uri).await.context("SetAVTransportURI failed")?;
    if let Err(error) = renderer.play().await {
        stop_owned(renderer, uri).await;
        return Err(error).context("Play failed");
    }
    Ok(())
}

async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result?,
            _ = term.recv() => {},
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().context(
        "usage: limusic-dlna-autonomous http DESCRIPTION_URL AUDIO_URL | playlist DESCRIPTION_URL PORT FILE...",
    )?;
    let description = args.next().context("missing renderer description URL")?;
    match mode.as_str() {
        "http" => {
            let url = http_url(&args.next().context("missing HTTP audio URL")?)?;
            ensure!(args.next().is_none(), "unexpected argument");
            let renderer = renderer_at(&description).await.context("Read renderer description")?;
            start(&renderer, url.as_str()).await?;
            println!("Playback started on {}; controller exiting.", renderer.name);
        }
        "playlist" => {
            let port = args.next().context("missing relay port")?.parse::<u16>()?;
            let files: Vec<_> = args.map(PathBuf::from).collect();
            println!("Preparing one continuous MP3 from {} files...", files.len());
            let data = prepare(&files).await?;
            let renderer = renderer_at(&description).await.context("Read renderer description")?;
            let relay = Mp3Relay::start_bytes(data, renderer.address, port).await?;
            // Let the bounded SOAP sequence finish before stopping it. Cancelling an
            // in-flight Play request could race a subsequent Stop on the renderer.
            let signal = tokio::spawn(shutdown_signal());
            let result = match start(&renderer, relay.url()).await {
                Ok(()) => {
                    println!(
                        "Playing on {}. No track-advance commands will be sent.",
                        renderer.name
                    );
                    println!(
                        "Relay host must stay online; Ctrl+C or SIGTERM stops the owned stream."
                    );
                    match signal.await {
                        Ok(result) => result,
                        Err(error) => Err(error.into()),
                    }
                }
                Err(error) => {
                    signal.abort();
                    Err(error)
                }
            };
            stop_owned(&renderer, relay.url()).await;
            relay.shutdown().await;
            result?;
        }
        _ => bail!("expected http or playlist mode"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_http_only() {
        assert!(http_url("http://ice5.somafm.com/groovesalad-128-mp3").is_ok());
        for url in [
            "https://example.com/song.mp3",
            "http://user:pass@example.com/song.mp3",
            "http://example.com/song.mp3?token=secret",
            "http://example.com/song.mp3#fragment",
            "file:///tmp/song.mp3",
        ] {
            assert!(http_url(url).is_err());
        }
    }

    #[test]
    fn concatenates_in_input_order() {
        let filter = concat_filter(3);
        assert!(filter.contains("[0:a:0]"));
        assert!(filter.contains("[1:a:0]"));
        assert!(filter.contains("[2:a:0]"));
        assert!(filter.ends_with("[a0][a1][a2]concat=n=3:v=0:a=1[out]"));
    }
}
