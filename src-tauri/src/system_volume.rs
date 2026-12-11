//! Linux system volume forwarding. No changes to the local audio graph or transport.
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::state::AppState;

const PACTL: &str = "/usr/bin/pactl";
const CHECK: Duration = Duration::from_millis(500);
const RETRY: Duration = Duration::from_secs(5);

pub(crate) fn available() -> bool {
    std::path::Path::new(PACTL).is_file()
}

fn command() -> Command {
    let mut cmd = Command::new(PACTL);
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
        volume: volume.clamp(0, 100),
        muted: item["mute"].as_bool()?,
    })
}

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

async fn read(args: &[&str]) -> anyhow::Result<String> {
    let out = tokio::time::timeout(Duration::from_secs(2), command().args(args).output()).await??;
    anyhow::ensure!(out.status.success(), "pactl request failed");
    Ok(String::from_utf8(out.stdout)?)
}

async fn sample() -> anyhow::Result<Sample> {
    let sink = read(&["get-default-sink"]).await?;
    let sinks = read(&["--format=json", "list", "sinks"]).await?;
    let confirmed = read(&["get-default-sink"]).await?;
    anyhow::ensure!(sink.trim() == confirmed.trim(), "Default output changed during read");
    parse_sample(sink.trim(), &sinks)
        .ok_or_else(|| anyhow::anyhow!("No readable default audio output"))
}

fn relevant(event: &str) -> bool {
    event.contains(" on sink #") || event.contains(" on server #")
}

async fn watch(state: &AppState, target: u64) -> anyhow::Result<()> {
    // Subscribe before sampling so events during initialization are not lost. The first
    // sample only establishes a baseline. No system or renderer volume is written here.
    let mut child = command().arg("subscribe").stdout(Stdio::piped()).spawn()?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("Missing pactl output"))?;
    let mut lines = BufReader::new(stdout).lines();
    let mut link = VolumeLink::new(sample().await?);
    loop {
        if state.system_volume_target() != Some(target) {
            return Ok(());
        }
        tokio::select! {
            _ = tokio::time::sleep(CHECK) => {},
            event = lines.next_line() => {
                let event = event?.ok_or_else(|| anyhow::anyhow!("Audio subscription closed"))?;
                if !relevant(&event) {
                    continue;
                }
                let next = sample().await?;
                if let Err(error) = state.apply_system_volume(target, &mut link, next).await {
                    tracing::warn!(%error, "DLNA system volume update failed");
                }
            }
        }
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
                tracing::debug!(%error, "System volume subscription unavailable; reconnecting");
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
