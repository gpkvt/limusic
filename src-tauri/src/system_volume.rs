//! Opt-in absolute Linux system/DLNA volume mirror. No audio routing or transport changes.
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::state::AppState;
use anyhow::Context;

const PACTL: &str = "/usr/bin/pactl";
const WPCTL: &str = "/usr/bin/wpctl";
const CHECK: Duration = Duration::from_millis(500);
const RETRY: Duration = Duration::from_secs(5);
const RECONCILE: Duration = Duration::from_secs(1);
const REMOTE_RECONCILE: Duration = Duration::from_secs(3);

pub(crate) fn available() -> bool {
    installed(WPCTL) || installed(PACTL)
}

fn installed(path: &str) -> bool {
    std::path::Path::new(path).is_file()
}

fn command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.kill_on_drop(true).stdin(Stdio::null()).stderr(Stdio::null());
    cmd.env("LC_ALL", "C");
    if std::env::var_os("APPIMAGE").is_some() {
        cmd.env_remove("LD_LIBRARY_PATH").env_remove("LD_PRELOAD");
    }
    cmd
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sample {
    sink: String,
    volume: i64,
    muted: bool,
}

fn parse_sample(sink: &str, data: &str) -> Option<Sample> {
    let sinks: serde_json::Value = serde_json::from_str(data).ok()?;
    let item = sinks.as_array()?.iter().find(|item| item["name"].as_str() == Some(sink))?;
    let channels = item["volume"].as_object()?;
    if channels.is_empty() {
        return None;
    }
    let raw = channels
        .values()
        .map(|channel| channel["value"].as_u64().filter(|v| *v <= u32::MAX as u64))
        .collect::<Option<Vec<_>>>()?;
    let mean = raw.iter().sum::<u64>() as f64 / raw.len() as f64;
    let volume = (mean * 100.0 / 65536.0).round() as i64;
    Some(Sample { sink: sink.to_string(), volume, muted: item["mute"].as_bool()? })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RemoteLevel {
    pub volume: i64,
    pub muted: Option<bool>,
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    None,
    Local,
    Remote,
}

fn change(previous: &Sample, next: &Sample, old: RemoteLevel, remote: RemoteLevel) -> Change {
    if previous != next {
        Change::Local
    } else if old != remote {
        Change::Remote
    } else {
        Change::None
    }
}

fn desired(local: &Sample, remote: RemoteLevel) -> RemoteLevel {
    RemoteLevel {
        volume: if local.muted && remote.muted.is_none() { 0 } else { local.volume.clamp(0, 100) },
        muted: remote.muted.map(|_| local.muted),
    }
}

fn from_remote(local: &Sample, remote: RemoteLevel) -> Sample {
    // With no GetMute support, a zero from an external controller is volume zero,
    // not proof of mute. Our own zero-volume mute is retained by the echo check.
    Sample { sink: local.sink.clone(), volume: remote.volume, muted: remote.muted.unwrap_or(false) }
}

pub(crate) struct Mirror {
    target: u64,
    backend: Backend,
    saved: Sample,
    local: Sample,
    remote: RemoteLevel,
}

impl Mirror {
    pub(crate) fn matches(&self, target: u64, backend: Backend, local: &Sample) -> bool {
        self.target == target && self.backend == backend && self.saved.sink == local.sink
    }

    pub(crate) async fn start(
        target: u64,
        backend: Backend,
        local: Sample,
        renderer: &limusic_dlna::Renderer,
    ) -> anyhow::Result<Self> {
        let volume = remote_volume(renderer).await?;
        let muted = tokio::time::timeout(Duration::from_secs(1), renderer.mute())
            .await
            .ok()
            .and_then(Result::ok);
        let remote = RemoteLevel { volume, muted };
        let next = from_remote(&local, remote);
        let mut mirror = Self { target, backend, saved: local.clone(), local, remote };
        // Read a fresh local value before writing so a key pressed while the speaker
        // was queried is not silently discarded. Initialization never changes the speaker.
        backend.verify(&mirror.local, &next).await?;
        if let Err(error) = backend.write_verified(&mirror.local, &next).await {
            if let Err(restore) = mirror.restore().await {
                tracing::warn!(%restore, "Could not restore local volume after mirror initialization");
            }
            return Err(error);
        }
        mirror.local = next;
        Ok(mirror)
    }

    pub(crate) async fn sync(
        &mut self,
        next: Sample,
        renderer: &limusic_dlna::Renderer,
        read_remote: bool,
    ) -> anyhow::Result<i64> {
        if next != self.local {
            // System changes have priority; don't issue a redundant remote read on key presses.
            let want = desired(&next, self.remote);
            let old = self.remote;
            if want.muted == Some(true) && old.muted != want.muted {
                remote_mute(renderer, true).await?;
                self.remote.muted = Some(true);
            }
            if want.volume != old.volume {
                tokio::time::timeout(
                    Duration::from_secs(2),
                    renderer.set_volume(want.volume as u8),
                )
                .await??;
                self.remote.volume = want.volume;
            }
            if want.muted == Some(false) && old.muted != want.muted {
                remote_mute(renderer, false).await?;
                self.remote.muted = Some(false);
            }
            // Normalize amplified output to the supported absolute range.
            let normalized = Sample { volume: next.volume.clamp(0, 100), ..next.clone() };
            if normalized != next {
                self.backend.write(&next, &normalized).await?;
            }
            self.local = normalized;
            tracing::info!(volume = want.volume, muted = ?want.muted, "DLNA: forwarding system volume");
        } else if read_remote {
            let volume = remote_volume(renderer).await?;
            let muted = if self.remote.muted.is_some() {
                Some(tokio::time::timeout(Duration::from_secs(1), renderer.mute()).await??)
            } else {
                None
            };
            let remote = RemoteLevel { volume, muted };
            if change(&self.local, &next, self.remote, remote) == Change::Remote {
                let local = from_remote(&next, remote);
                self.backend.write(&next, &local).await?;
                self.local = local;
                self.remote = remote;
                tracing::info!(volume, ?muted, "DLNA: mirroring speaker volume to system");
            }
        }
        Ok(self.remote.volume)
    }

    pub(crate) async fn restore(&self) -> anyhow::Result<()> {
        let current = self.backend.sample().await?;
        // Never apply saved values to a different or recycled default audio output.
        if current.sink == self.saved.sink {
            self.backend.write(&current, &self.saved).await?;
        }
        Ok(())
    }

    pub(crate) fn volume(&self) -> i64 {
        self.remote.volume
    }
}

async fn remote_volume(renderer: &limusic_dlna::Renderer) -> anyhow::Result<i64> {
    Ok(tokio::time::timeout(Duration::from_secs(2), renderer.volume()).await?? as i64)
}

async fn remote_mute(renderer: &limusic_dlna::Renderer, muted: bool) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(2), renderer.set_mute(muted)).await??;
    Ok(())
}

async fn read(program: &str, args: &[&str]) -> anyhow::Result<String> {
    let out = tokio::time::timeout(Duration::from_secs(2), command(program).args(args).output())
        .await??;
    anyhow::ensure!(out.status.success(), "{program} request failed");
    Ok(String::from_utf8(out.stdout)?)
}

async fn pulse_sample() -> anyhow::Result<Sample> {
    let sink = read(PACTL, &["get-default-sink"]).await?;
    let sinks = read(PACTL, &["--format=json", "list", "sinks"]).await?;
    let confirmed = read(PACTL, &["get-default-sink"]).await?;
    anyhow::ensure!(sink.trim() == confirmed.trim(), "Default output changed during read");
    parse_sample(sink.trim(), &sinks)
        .ok_or_else(|| anyhow::anyhow!("No readable default audio output"))
}

// wpctl inspect identifies the actual default node. The serial changes if a
// numeric node ID gets recycled. Never apply a delta across different nodes.
fn node_identity(data: &str) -> Option<(u32, String)> {
    let (header, _) = data.trim_start().split_once('\n')?;
    let id = header.strip_prefix("id ")?.split(',').next()?.trim().parse::<u32>().ok()?;
    let serial = data.lines().find_map(|line| {
        let line = line.trim().trim_start_matches('*').trim();
        let (key, value) = line.split_once('=')?;
        (key.trim() == "object.serial").then(|| value.trim().trim_matches('"'))
    })?;
    let serial = serial.parse::<u64>().ok()?;
    Some((id, format!("wireplumber:{id}:{serial}")))
}

fn parse_wpctl(sink: String, data: &str) -> Option<Sample> {
    let mut fields = data.split_whitespace();
    if fields.next()? != "Volume:" {
        return None;
    }
    let raw = fields.next()?.parse::<f64>().ok()?;
    if !raw.is_finite() || !(0.0..=65536.0).contains(&raw) {
        return None;
    }
    let muted = match fields.next() {
        Some("[MUTED]") => true,
        None => false,
        _ => return None,
    };
    if fields.next().is_some() {
        return None;
    }
    Some(Sample { sink, volume: (raw * 100.0).round() as i64, muted })
}

async fn wireplumber_sample() -> anyhow::Result<Sample> {
    let inspect = read(WPCTL, &["inspect", "@DEFAULT_AUDIO_SINK@"]).await?;
    let (id, identity) =
        node_identity(&inspect).ok_or_else(|| anyhow::anyhow!("No identifiable default node"))?;
    let volume = read(WPCTL, &["get-volume", &id.to_string()]).await?;
    let confirmed = read(WPCTL, &["inspect", "@DEFAULT_AUDIO_SINK@"]).await?;
    anyhow::ensure!(
        node_identity(&confirmed).as_ref() == Some(&(id, identity.clone())),
        "Default node changed during read"
    );
    parse_wpctl(identity, &volume).ok_or_else(|| anyhow::anyhow!("Invalid WirePlumber volume"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    WirePlumber,
    PulseAudio,
}

impl Backend {
    async fn sample(self) -> anyhow::Result<Sample> {
        match self {
            Self::WirePlumber => wireplumber_sample().await,
            Self::PulseAudio => pulse_sample().await,
        }
    }

    async fn write(self, expected: &Sample, next: &Sample) -> anyhow::Result<()> {
        if expected == next {
            return Ok(());
        }
        self.verify(expected, next).await?;
        self.write_verified(expected, next).await
    }

    async fn verify(self, expected: &Sample, next: &Sample) -> anyhow::Result<()> {
        anyhow::ensure!(expected.sink == next.sink, "Audio output changed");
        anyhow::ensure!(
            self.sample().await? == *expected,
            "Local volume changed during synchronization"
        );
        Ok(())
    }

    async fn write_verified(self, expected: &Sample, next: &Sample) -> anyhow::Result<()> {
        let (program, target) = match self {
            Self::WirePlumber => {
                let id = expected.sink.split(':').nth(1).context("Missing WirePlumber node ID")?;
                (WPCTL, id)
            }
            Self::PulseAudio => (PACTL, expected.sink.as_str()),
        };
        // Mute first when reducing to silence, unmute last when restoring audible volume.
        let mute = if next.muted { "1" } else { "0" };
        let mute_command = if program == WPCTL { "set-mute" } else { "set-sink-mute" };
        if next.muted && !expected.muted {
            read(program, &[mute_command, target, mute]).await?;
        }
        if next.volume != expected.volume {
            let volume = if program == WPCTL {
                format!("{:.2}", next.volume as f64 / 100.0)
            } else {
                format!("{}%", next.volume)
            };
            let volume_command = if program == WPCTL { "set-volume" } else { "set-sink-volume" };
            read(program, &[volume_command, target, &volume]).await?;
        }
        if !next.muted && expected.muted {
            read(program, &[mute_command, target, mute]).await?;
        }
        Ok(())
    }
}

async fn baseline() -> anyhow::Result<(Backend, Sample)> {
    if installed(WPCTL) {
        match wireplumber_sample().await {
            Ok(sample) => return Ok((Backend::WirePlumber, sample)),
            Err(error) => tracing::debug!(%error, "Native system volume read unavailable"),
        }
    }
    Ok((Backend::PulseAudio, pulse_sample().await?))
}

fn relevant(event: &str) -> bool {
    event.contains(" on sink #") || event.contains(" on server #")
}

// A working Pulse subscription is the fast path. Reconcile from the actual
// default node every second even when no events arrive; COSMIC/PipeWire
// changes need not be visible through PulseAudio. Reverse reads are rate limited.
async fn watch(state: &AppState, target: u64) -> anyhow::Result<()> {
    let mut child = if installed(PACTL) {
        command(PACTL).arg("subscribe").stdout(Stdio::piped()).spawn().ok()
    } else {
        None
    };
    let mut lines = child.as_mut().and_then(|c| c.stdout.take()).map(|s| BufReader::new(s).lines());
    let (backend, initial) = baseline().await?;
    tracing::info!(?backend, "DLNA absolute system volume monitoring active");
    state.sync_system_volume(target, backend, initial, true).await?;
    let mut remote_due = tokio::time::Instant::now() + REMOTE_RECONCILE;
    let mut check = tokio::time::interval(RECONCILE);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    check.tick().await;
    loop {
        if state.system_volume_target() != Some(target) {
            return Ok(());
        }
        let refresh = tokio::select! {
            _ = check.tick() => true,
            event = async {
                match &mut lines {
                    Some(lines) => lines.next_line().await,
                    None => std::future::pending().await,
                }
            } => {
                match event {
                    Ok(Some(event)) => relevant(&event),
                    _ => {
                        lines = None;
                        drop(child.take());
                        tracing::debug!("PulseAudio subscription ended; using local volume reads");
                        true
                    }
                }
            }
        };
        if !refresh {
            continue;
        }
        let next = backend.sample().await?;
        if state.system_volume_target() != Some(target) {
            return Ok(());
        }
        let read_remote = tokio::time::Instant::now() >= remote_due;
        if let Err(error) = state.sync_system_volume(target, backend, next, read_remote).await {
            tracing::warn!(%error, "DLNA system volume update failed");
        }
        if read_remote {
            remote_due = tokio::time::Instant::now() + REMOTE_RECONCILE;
        }
        // Coalesce queued events from a long local read or speaker volume request.
        check.reset();
    }
}

pub(crate) fn spawn(state: Arc<AppState>) {
    tauri::async_runtime::spawn(async move {
        loop {
            let Some(target) = state.system_volume_target().filter(|_| available()) else {
                state.restore_system_volume_if_inactive().await;
                tokio::time::sleep(CHECK).await;
                continue;
            };
            if let Err(error) = watch(&state, target).await {
                tracing::warn!(%error, "System volume monitoring unavailable; reconnecting");
                tokio::time::sleep(RETRY).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(sink: &str, volume: i64, muted: bool) -> Sample {
        Sample { sink: sink.into(), volume, muted }
    }

    #[test]
    fn absolute_volume_and_mute() {
        let remote = RemoteLevel { volume: 15, muted: Some(false) };
        assert_eq!(
            desired(&s("a", 65, false), remote),
            RemoteLevel { volume: 65, muted: Some(false) }
        );
        assert_eq!(
            desired(&s("a", 65, true), remote),
            RemoteLevel { volume: 65, muted: Some(true) }
        );
        assert_eq!(desired(&s("a", 125, false), remote).volume, 100);
        assert_eq!(from_remote(&s("a", 80, false), remote), s("a", 15, false));
    }

    #[test]
    fn unsupported_mute_uses_zero_and_restores_absolute_level() {
        let remote = RemoteLevel { volume: 30, muted: None };
        assert_eq!(desired(&s("a", 30, true), remote), RemoteLevel { volume: 0, muted: None });
        assert_eq!(desired(&s("a", 30, false), remote).volume, 30);
    }

    #[test]
    fn unchanged_echoes_are_ignored_and_local_changes_win() {
        let local = s("a", 30, false);
        let remote = RemoteLevel { volume: 30, muted: Some(false) };
        let external = RemoteLevel { volume: 50, muted: Some(false) };
        assert_eq!(change(&local, &local, remote, remote), Change::None);
        assert_eq!(change(&local, &local, remote, external), Change::Remote);
        assert_eq!(change(&local, &s("a", 40, false), remote, external), Change::Local);
    }

    #[test]
    fn wireplumber_volume_and_node_identity() {
        let inspect = "id 61, type PipeWire:Interface:Node\n * object.serial = \"321\"\n";
        assert_eq!(node_identity(inspect), Some((61, "wireplumber:61:321".into())));
        assert_eq!(node_identity("id 61, type PipeWire:Interface:Node\n"), None);
        assert_eq!(parse_wpctl("a".into(), "Volume: 0.42"), Some(s("a", 42, false)));
        assert_eq!(parse_wpctl("a".into(), "Volume: 0.42 [MUTED]"), Some(s("a", 42, true)));
        assert_eq!(parse_wpctl("a".into(), "Volume: 1.25"), Some(s("a", 125, false)));
        for invalid in ["Volume: NaN", "Volume: -0.5", "Volume: 0.2 unknown", ""] {
            assert_eq!(parse_wpctl("a".into(), invalid), None);
        }
    }

    #[test]
    fn parse_only_the_default_sink_and_ignore_stream_events() {
        let data = r#"[{"name":"other","mute":true,"volume":{"mono":{"value":0}}},{"name":"default","mute":false,"volume":{"left":{"value":32768},"right":{"value":65536}}}]"#;
        assert_eq!(parse_sample("default", data), Some(s("default", 75, false)));
        assert_eq!(parse_sample("missing", data), None);
        assert_eq!(parse_sample("default", "{}"), None);
        assert!(relevant("Event 'change' on sink #42"));
        assert!(relevant("Event 'change' on server #0"));
        assert!(!relevant("Event 'change' on sink-input #42"));
        assert!(!relevant("Event 'change' on source #42"));
    }
}
