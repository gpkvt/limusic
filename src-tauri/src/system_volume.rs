//! Linux system volume forwarding. No changes to the local audio graph or transport.
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::state::AppState;

const PACTL: &str = "/usr/bin/pactl";
const WPCTL: &str = "/usr/bin/wpctl";
const CHECK: Duration = Duration::from_millis(500);
const RETRY: Duration = Duration::from_secs(5);
const RECONCILE: Duration = Duration::from_secs(1);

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
    Some(Sample {
        sink: sink.to_string(),
        volume,
        muted: item["mute"].as_bool()?,
    })
}

#[derive(Clone)]
pub(crate) struct VolumeLink {
    previous: Sample,
    restore: Option<i64>,
}

impl VolumeLink {
    fn new(previous: Sample) -> Self {
        Self { previous, restore: None }
    }

    /// Only actual changes of the same default sink can affect a selected speaker.
    /// Relative steps avoid jumping from a quiet speaker to a loud laptop's initial level.
    pub(crate) fn update(&mut self, next: Sample, remote: i64) -> Option<i64> {
        let prev = std::mem::replace(&mut self.previous, next);
        let next = &self.previous;
        if prev.sink != next.sink {
            self.restore = None;
            return None;
        }
        let delta = next.volume - prev.volume;
        let desired = if next.muted {
            if prev.muted {
                return None;
            }
            self.restore = Some(remote);
            0
        } else if prev.muted {
            let restore = self.restore.take();
            (if remote == 0 { restore.unwrap_or(remote) } else { remote }) + delta
        } else {
            remote + delta
        }
        .clamp(0, 100);
        (desired != remote).then_some(desired)
    }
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

#[derive(Clone, Copy, Debug)]
enum Backend {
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
// changes need not be visible through PulseAudio. This only reads local state.
async fn watch(state: &AppState, target: u64) -> anyhow::Result<()> {
    let mut child = if installed(PACTL) {
        command(PACTL).arg("subscribe").stdout(Stdio::piped()).spawn().ok()
    } else {
        None
    };
    let mut lines = child.as_mut().and_then(|c| c.stdout.take()).map(|s| BufReader::new(s).lines());
    let (backend, initial) = baseline().await?;
    tracing::info!(
        ?backend,
        system_volume = initial.volume,
        muted = initial.muted,
        "DLNA system volume monitoring active"
    );
    let mut link = VolumeLink::new(initial);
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
                        child = None;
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
        // Unchanged samples never acquire the renderer/session locks or send SOAP.
        if next == link.previous {
            continue;
        }
        if let Err(error) = state.apply_system_volume(target, &mut link, next).await {
            tracing::warn!(%error, "DLNA system volume update failed");
        }
        // Coalesce queued events from a long local read or speaker volume request.
        check.reset();
    }
}

pub(crate) fn spawn(state: Arc<AppState>) {
    tauri::async_runtime::spawn(async move {
        loop {
            let Some(target) = state.system_volume_target().filter(|_| available()) else {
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
    fn only_real_changes_forward_relative_steps() {
        let mut link = VolumeLink::new(s("a", 80, false));
        assert_eq!(link.update(s("a", 80, false), 15), None);
        assert_eq!(link.update(s("a", 85, false), 15), Some(20));
        assert_eq!(link.update(s("a", 75, false), 20), Some(10));
        assert_eq!(link.update(s("a", 100, false), 95), Some(100));
        assert_eq!(link.update(s("a", 0, false), 15), Some(0));
    }

    #[test]
    fn mute_restores_without_unmuting_on_initial_selection() {
        let mut link = VolumeLink::new(s("a", 80, false));
        assert_eq!(link.update(s("a", 80, true), 25), Some(0));
        assert_eq!(link.update(s("a", 80, true), 0), None);
        assert_eq!(link.update(s("a", 80, false), 0), Some(25));
        let mut already_muted = VolumeLink::new(s("a", 80, true));
        assert_eq!(already_muted.update(s("a", 80, false), 25), None);
    }

    #[test]
    fn default_sink_switch_rebaselines() {
        let mut link = VolumeLink::new(s("a", 10, false));
        assert_eq!(link.update(s("a", 10, true), 30), Some(0));
        assert_eq!(link.update(s("b", 90, false), 0), None);
        assert_eq!(link.update(s("b", 95, false), 0), Some(5));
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
    fn amplified_system_volume_still_produces_relative_changes() {
        let mut link = VolumeLink::new(s("a", 125, false));
        assert_eq!(link.update(s("a", 130, false), 20), Some(25));
        assert_eq!(link.update(s("a", 125, false), 25), Some(20));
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
