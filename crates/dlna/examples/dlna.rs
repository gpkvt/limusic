//! Hardware smoke test; the app's normal player and linked-device behavior are untouched.
use anyhow::{bail, Context, Result};
use limusic_dlna::{discover_devices, renderer_at, Discovery, Mp3Relay};
use std::{net::Ipv4Addr, path::PathBuf, time::Duration};

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "discover".into());
    let mut interface: Option<Ipv4Addr> = None;
    let mut device = None;
    let mut location = None;
    let mut reply_port = 0u16;
    let mut verbose = false;
    let mut port: u16 = 8765;
    let mut file: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--interface" => {
                interface = Some(args.next().context("missing interface IPv4 address")?.parse()?)
            }
            "--location" => location = Some(args.next().context("missing description URL")?),
            "--ssdp-port" => {
                reply_port = args.next().context("missing SSDP reply port")?.parse()?
            }
            "--verbose" => verbose = true,
            "--device" => device = Some(args.next().context("missing device UDN")?),
            "--port" => port = args.next().context("missing port")?.parse()?,
            _ if !arg.starts_with('-') && file.is_none() => file = Some(arg.into()),
            _ => bail!("unexpected argument: {arg}"),
        }
    }
    if command != "discover" && command != "play" {
        bail!("usage: dlna discover [--interface IP] [--ssdp-port PORT] [--verbose] [--location URL] | dlna play FILE [--interface IP] [--device UDN] [--port PORT] [--location URL]");
    }
    let found = if let Some(url) = location {
        Discovery { renderers: vec![renderer_at(&url).await?], servers: Vec::new() }
    } else {
        discover_devices(interface, reply_port, verbose).await?
    };
    let devices = found.renderers;
    if command == "discover" {
        if devices.is_empty() && found.servers.is_empty() {
            eprintln!("No DLNA devices found; retry with --verbose or use --location URL");
        }
        for d in devices {
            println!("{}\t{}\t{}\t{}", d.udn, d.name, d.address, d.manufacturer);
        }
        for server in found.servers {
            println!("Media server\t{}\t{}\t{}", server.udn, server.name, server.address);
        }
        return Ok(());
    }
    let file = file.context("play requires a prepared MP3 path")?;
    let renderer = if let Some(udn) = device {
        devices
            .into_iter()
            .find(|d| d.udn == udn)
            .context("selected renderer was not discovered")?
    } else {
        if devices.len() != 1 {
            bail!(
                "{} renderers found; run discover and select one with --device UDN",
                devices.len()
            );
        }
        devices.into_iter().next().unwrap()
    };
    let relay = Mp3Relay::start(&file, renderer.address, port).await?;
    println!("Playing on {} ({})", renderer.name, renderer.address);
    renderer.load(relay.url()).await?;
    renderer.play().await?;
    println!("Press Ctrl+C to stop playback and close the HTTP relay.");
    let stop = tokio::signal::ctrl_c();
    tokio::pin!(stop);
    let mut played = false;
    let mut failures = 0;
    loop {
        tokio::select! {
            result = &mut stop => {
                result?;
                if renderer.current_uri().await.as_deref().ok() == Some(relay.url()) {
                    if let Err(error) = renderer.stop().await { eprintln!("Stop: {error}"); }
                }
                break;
            },
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                match renderer.state().await {
                    Ok(state) => {
                        failures = 0;
                        if state == "PLAYING" { played = true; }
                        if played && matches!(state.as_str(), "STOPPED" | "NO_MEDIA_PRESENT") { break; }
                        if let Ok(position) = renderer.position().await { println!("{state} {position}"); }
                    },
                    Err(error) => {
                        failures += 1;
                        eprintln!("Status: {error}");
                        if failures >= 3 { bail!("renderer no longer responds"); }
                    }
                }
            }
        }
    }
    Ok(())
}
