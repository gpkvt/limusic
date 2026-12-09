//! Explicit QPlay queue smoke test, separate from the desktop player's queue.
use anyhow::{ensure, Context, Result};
use limusic_dlna::{renderer_at, Mp3Relay, QPlayTrack};
use std::{path::Path, time::Duration};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    ensure!(args.len() >= 4 && (args.len() - 2) % 2 == 0,
        "usage: qplay http|relay DESCRIPTION_URL DURATION_SECONDS URL_OR_MP3 [DURATION_SECONDS URL_OR_MP3 ...]");
    let mode = args[0].as_str();
    ensure!(matches!(mode, "http" | "relay"), "mode must be http or relay");
    let r = renderer_at(&args[1]).await?;
    ensure!(r.supports_qplay(), "renderer does not advertise QPlay");
    let mut durations = Vec::new();
    let mut sources = Vec::new();
    for pair in args[2..].chunks_exact(2) {
        durations.push(pair[0].parse::<u64>().context("invalid duration")?);
        sources.push(pair[1].clone());
    }
    ensure!(sources.len() <= 200, "queue exceeds 200 tracks");
    let relay = if mode == "relay" {
        let files: Vec<&Path> = sources.iter().map(|s| Path::new(s)).collect();
        Some(Mp3Relay::start_many(&files, r.address, 8765).await?)
    } else { None };
    let urls = relay.as_ref().map(|v| v.urls().to_vec()).unwrap_or(sources);
    let tracks: Vec<_> = urls.into_iter().zip(durations).enumerate().map(|(i, (uri, duration_seconds))| {
        QPlayTrack { uri, duration_seconds, title: format!("Test {}", i + 1),
            creator: "Limusic".into(), album: "QPlay test".into() }
    }).collect();
    let queue = r.start_qplay(&tracks).await?;
    println!("Queue submitted to {} ({})", r.name, r.address);
    if mode == "http" {
        println!("Controller exiting. Verify audible playback; no relay remains.");
        return Ok(());
    }
    println!("Relay active; Ctrl+C stops the owned queue. No Next commands will be sent.");
    let mut played = false;
    let started = tokio::time::Instant::now();
    let result = loop {
        tokio::select! {
            result = tokio::signal::ctrl_c() => break result.map_err(anyhow::Error::from),
            _ = tokio::time::sleep(Duration::from_secs(2)) => {
                let status = async {
                    queue.ensure_owned(&r).await?;
                    let state = r.state().await?;
                    let index = r.qplay_track_number().await?;
                    println!("{state} track={index}");
                    Ok::<_, anyhow::Error>(state)
                }.await;
                match status {
                    Ok(state) => {
                        if state == "PLAYING" { played = true; }
                        if played && matches!(state.as_str(), "STOPPED" | "NO_MEDIA_PRESENT") { break Ok(()); }
                        if !played && started.elapsed() > Duration::from_secs(20) {
                            break Err(anyhow::anyhow!("QPlay did not start"));
                        }
                    }
                    Err(error) => break Err(error),
                }
            }
        }
    };
    if let Err(error) = queue.stop(&r).await { eprintln!("Cleanup: {error}"); }
    if let Some(relay) = relay { relay.shutdown().await; }
    result
}
