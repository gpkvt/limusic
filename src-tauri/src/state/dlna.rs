//! DLNA is an alternate output of this desktop's queue, not a second player.
use super::*;
use limusic_dlna::{Discovery, MediaPage, MediaServer, Mp3Relay, Renderer};
use std::net::Ipv4Addr;
use std::sync::atomic::AtomicI64;

pub(super) struct Output {
    active: AtomicBool,
    restore_cancelled: AtomicBool,
    group_mixer: Mutex<Option<limusic_dlna::libratone_volume::Mixer>>,
    #[cfg(target_os = "linux")]
    volume_selection: AtomicU64,
    paused_generation: AtomicU64,
    retried_generation: AtomicU64,
    volume: AtomicI64,
    session: Mutex<Session>,
    devices: Mutex<Vec<Renderer>>,
    servers: Mutex<Vec<MediaServer>>,
    scan: Mutex<Option<(std::time::Instant, Discovery)>>,
    switch: Mutex<()>,
    poll_interrupt: tokio::sync::Notify,
    prepared: Mutex<Option<Prepared>>,
    preparing: Mutex<()>,
    native_queue: Mutex<Option<NativeQueueRemote>>,
    native_generation: AtomicU64,
    native_position: AtomicU64,
    artwork_slots: tokio::sync::Semaphore,
    artwork_indexes: Mutex<
        std::collections::HashMap<
            (String, Ipv4Addr),
            (std::time::Instant, std::sync::Arc<limusic_dlna::ArtworkIndex>),
        >,
    >,
    artwork_hints: Mutex<std::collections::HashMap<(String, String), String>>,
}

impl Default for Output {
    fn default() -> Self {
        Self {
            active: AtomicBool::new(false),
            restore_cancelled: AtomicBool::new(false),
            group_mixer: Mutex::new(None),
            #[cfg(target_os = "linux")]
            volume_selection: AtomicU64::new(0),
            paused_generation: AtomicU64::new(u64::MAX),
            retried_generation: AtomicU64::new(u64::MAX),
            volume: AtomicI64::new(50),
            session: Mutex::new(Session::default()),
            devices: Mutex::new(Vec::new()),
            servers: Mutex::new(Vec::new()),
            scan: Mutex::new(None),
            switch: Mutex::new(()),
            poll_interrupt: tokio::sync::Notify::new(),
            prepared: Mutex::new(None),
            preparing: Mutex::new(()),
            native_queue: Mutex::new(None),
            native_generation: AtomicU64::new(u64::MAX),
            native_position: AtomicU64::new(0),
            artwork_slots: tokio::sync::Semaphore::new(4),
            artwork_indexes: Mutex::new(std::collections::HashMap::new()),
            artwork_hints: Mutex::new(std::collections::HashMap::new()),
        }
    }
}

impl Output {
    // Concurrent callers reuse a fresh validated snapshot, not an old persisted device list.
    fn recent_discovery(
        scan: &Option<(std::time::Instant, Discovery)>,
        now: std::time::Instant,
    ) -> Option<Discovery> {
        scan.as_ref()
            .filter(|(completed, _)| {
                now.saturating_duration_since(*completed) < Duration::from_secs(5)
            })
            .map(|(_, output)| output.clone())
    }

    // A queue change or rapid skip can request a new preparation while the old
    // one is still resolving or shutting down FFmpeg. Don't lose the new request.
    async fn prime_turn(
        &self,
        generation: &AtomicU64,
        gen: u64,
    ) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        if generation.load(Ordering::SeqCst) != gen {
            return None;
        }
        let turn = self.preparing.lock().await;
        (generation.load(Ordering::SeqCst) == gen).then_some(turn)
    }

    fn claim_retry(&self, gen: u64) -> bool {
        self.retried_generation
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |last| {
                (last == u64::MAX || last < gen).then_some(gen)
            })
            .is_ok()
    }
}

#[derive(Clone)]
struct NativeQueueRemote {
    renderer: Renderer,
    uri: String,
    generation: u64,
    source_id: String,
    source_name: String,
    items: Vec<SongItem>,
    index: usize,
    playing: bool,
    position: f64,
    duration: f64,
    shuffle: bool,
    unavailable: bool,
    listen: NativeListenClock,
    started: std::time::Instant,
}

/// One observed native play. Never credit an initial position, a seek, a pause,
/// or an interval during which the speaker was unreachable.
#[derive(Clone, Default)]
struct NativeListenClock {
    index: Option<usize>,
    last: Option<(f64, std::time::Instant)>,
    heard: f64,
    announced: bool,
}

impl NativeListenClock {
    fn observe(
        &mut self,
        index: usize,
        playing: bool,
        pos: Option<f64>,
        now: std::time::Instant,
    ) -> bool {
        if self.index != Some(index) {
            *self = Self { index: Some(index), ..Self::default() };
        }
        if !playing {
            self.last = None;
            return false;
        }
        let announce = !self.announced;
        self.announced = true;
        let pos = pos.filter(|p| p.is_finite() && *p >= 0.0);
        if let (Some(pos), Some((last, at))) = (pos, self.last) {
            let elapsed = now.saturating_duration_since(at).as_secs_f64();
            let step = pos - last;
            // RelTime is commonly rounded to seconds. Permit rounding, but
            // cap credit by elapsed time and reject long gaps/large jumps.
            if elapsed <= 8.0 && step > 0.0 && step <= elapsed + 1.0 {
                self.heard += step.min(elapsed);
            }
        }
        self.last = pos.map(|p| (p, now));
        announce
    }

    fn interrupt(&mut self) {
        self.last = None;
    }
}

impl NativeQueueRemote {
    fn queue_json(&self) -> serde_json::Value {
        serde_json::json!({"items": self.items, "currentIndex": self.index,
            "sourceId": self.source_id, "sourceName": self.source_name,
            "shuffle": self.shuffle, "repeat": "off", "dynamic": false, "autoplay": false, "native": true})
    }
    fn playback_json(&self, volume: i64, reverb: impl serde::Serialize) -> serde_json::Value {
        serde_json::json!({
            "now": self.items.get(self.index).map(|item| AppState::now_playing_json(item, "dlna", false)),
            "paused": !self.playing, "position": self.position, "duration": self.duration,
            "volume": volume, "dlna": self.renderer, "speed": 1.0, "semitones": 0,
            "reverb": reverb
        })
    }
}

fn playlist_parts(id: &str) -> Result<(String, String, String), String> {
    let raw = id.strip_prefix(DLNA_PLAYLIST_PREFIX).ok_or("Not a DLNA playlist")?;
    let (server, folder, name): (String, String, String) =
        serde_json::from_str(raw).map_err(|_| "Invalid DLNA playlist ID")?;
    if server.is_empty()
        || folder.is_empty()
        || server.len() > 4096
        || folder.len() > 4096
        || name.len() > 4096
    {
        return Err("Invalid DLNA playlist ID".into());
    }
    Ok((server, folder, name))
}

fn artwork_key(kind: &str, server: &MediaServer, value: &str) -> String {
    use sha2::{Digest, Sha256};
    let identity = serde_json::json!([kind, server.udn, server.address, value]);
    format!("{:x}", Sha256::digest(identity.to_string().as_bytes()))
}

fn cached_artwork(dir: &std::path::Path, key: &str) -> Option<String> {
    ["jpg", "png", "webp"].iter().find_map(|ext| {
        let path = dir.join(format!("dlna-{key}.{ext}"));
        let meta = std::fs::symlink_metadata(&path).ok()?;
        (meta.is_file() && meta.len() > 0 && meta.len() <= 2 * 1024 * 1024)
            .then(|| path.to_string_lossy().into_owned())
    })
}

fn native_rows(
    id: &str,
    server: &MediaServer,
    dir: &std::path::Path,
    entries: &[limusic_dlna::MediaEntry],
) -> Vec<SongItem> {
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| SongItem {
            video_id: format!("{DLNA_TRACK_PREFIX}{}", serde_json::json!([id, index, entry.id])),
            title: entry.title.clone(),
            artists: entry.artist.clone(),
            thumbnail: entry
                .artwork
                .as_ref()
                .and_then(|url| cached_artwork(dir, &artwork_key("image", server, url)))
                .or_else(|| cached_artwork(dir, &artwork_key("embedded", server, &entry.id))),
            album: entry.album.clone(),
            duration: entry.duration.as_deref().and_then(seconds).map(|s| {
                let s = s as u64;
                if s >= 3600 {
                    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
                } else {
                    format!("{}:{:02}", s / 60, s % 60)
                }
            }),
            ..Default::default()
        })
        .collect()
}

#[derive(Default)]
struct Session {
    renderer: Option<Renderer>,
    track: Option<Track>,
    #[cfg(target_os = "linux")]
    volume_mirror: Option<crate::system_volume::Mirror>,
}

struct Prepared {
    video_id: String,
    generation: u64,
    directory: tempfile::TempDir,
    duration: f64,
}

struct Track {
    relay: Mp3Relay,
    generation: u64,
    duration: f64,
    renderer_duration: Option<f64>,
    position: f64,
    playing: bool,
    seen_playing: bool,
    failures: u8,
    stopped_samples: u8,
    paused_samples: u8,
    foreign_samples: u8,
    recovery_attempted: bool,
    // Only a confirmed control outage permits reloading a lost renderer session.
    connection_lost: bool,
    reconnect_attempts: u8,
    reconnect_at: std::time::Instant,
    started: std::time::Instant,
}

impl Session {
    #[cfg(target_os = "linux")]
    async fn restore_system_volume(&mut self) {
        if let Some(mirror) = self.volume_mirror.take() {
            if let Err(error) = mirror.restore().await {
                tracing::warn!(%error, "Could not restore previous local system volume");
                self.volume_mirror = Some(mirror);
            }
        }
    }

    // Do not stop a different controller's stream. Always release our relay, even if a speaker
    // has disappeared or rejects Stop, so a failed handover cannot leave the HTTP listener alive.
    async fn stop_owned(&mut self) -> anyhow::Result<()> {
        let Some(track) = self.track.take() else { return Ok(()) };
        let result = if let Some(renderer) = &self.renderer {
            match renderer.current_uri().await {
                Ok(uri) if uri == track.relay.url() => match renderer.stop().await {
                    Err(error) => {
                        // A rejected or lost Stop response doesn't prove playback
                        // continued. Reconcile before aborting the next track.
                        match transport_snapshot(renderer).await {
                            Ok((state, uri))
                                if idle_transport(&state)
                                    || (!uri.is_empty() && uri != track.relay.url()) =>
                            {
                                Ok(())
                            }
                            _ => Err(error),
                        }
                    }
                    result => result,
                },
                Ok(_) => Ok(()),
                Err(error) => Err(error),
            }
        } else {
            Ok(())
        };
        track.relay.shutdown().await;
        result
    }
}

const MANUAL: &str = "dlna_manual_locations";
const KNOWN: &str = "dlna_known_renderers";
const LAST_OUTPUT: &str = "dlna_last_output";
const MAX_KNOWN: usize = 16;
const MAX_MP3: u64 = 128 * 1024 * 1024;
const STARTUP_QUIET: Duration = Duration::from_secs(3);
const STARTUP_SETTLE: Duration = Duration::from_secs(8);

// Retry read-only reconnection indefinitely, but never flood a rebooting speaker.
fn reconnect_delay(attempt: u8) -> Duration {
    Duration::from_secs((2u64 << attempt.saturating_sub(1).min(4)).min(30))
}

#[derive(Debug, PartialEq, Eq)]
enum ReconnectAction {
    AlreadyPlaying,
    PlayOwned,
    Reload,
    Yield,
    Wait,
}

fn reconnect_action(status: &str, current_uri: &str, relay_uri: &str) -> ReconnectAction {
    if current_uri == relay_uri {
        match status {
            "PLAYING" => ReconnectAction::AlreadyPlaying,
            "STOPPED" | "NO_MEDIA_PRESENT" => ReconnectAction::PlayOwned,
            "PAUSED_PLAYBACK" => ReconnectAction::Yield,
            _ => ReconnectAction::Wait,
        }
    } else if current_uri.is_empty() && idle_transport(status) {
        ReconnectAction::Reload
    } else if !current_uri.is_empty() {
        // Another controller's URI must never be replaced.
        ReconnectAction::Yield
    } else {
        ReconnectAction::Wait
    }
}

fn saved_output(value: Option<&str>) -> Option<(String, String)> {
    let (udn, location): (String, String) = serde_json::from_str(value?).ok()?;
    (!udn.is_empty() && !location.is_empty()).then_some((udn, location))
}

fn startup_already_playing(state: &str, current_uri: &str, requested_uri: &str) -> bool {
    state == "PLAYING" && !requested_uri.is_empty() && current_uri == requested_uri
}

fn idle_transport(state: &str) -> bool {
    matches!(state, "STOPPED" | "NO_MEDIA_PRESENT")
}

// Some renderers report the previous URI or TRANSITIONING while opening a new resource.
// Only command a renderer that has adopted our URI and is ready to accept Play.
fn startup_ready(state: &str, current_uri: &str, requested_uri: &str) -> Option<bool> {
    if startup_already_playing(state, current_uri, requested_uri) {
        Some(true)
    } else if !requested_uri.is_empty()
        && current_uri == requested_uri
        && (idle_transport(state) || state == "PAUSED_PLAYBACK")
    {
        Some(false)
    } else {
        None
    }
}

// SetAVTransportURI can briefly report the requested URI as idle before
// firmware starts it automatically. Require a longer stable-idle window because
// some renderers start the resource themselves after a delayed decoder handoff.
const STARTUP_IDLE_SAMPLES: u8 = 4;

#[derive(Default)]
struct StartupReadiness {
    idle_samples: u8,
}

impl StartupReadiness {
    fn observe(&mut self, state: &str, current_uri: &str, requested_uri: &str) -> Option<bool> {
        match startup_ready(state, current_uri, requested_uri) {
            Some(true) => {
                self.idle_samples = 0;
                Some(true)
            }
            Some(false) => {
                self.idle_samples = self.idle_samples.saturating_add(1);
                (self.idle_samples >= STARTUP_IDLE_SAMPLES).then_some(false)
            }
            None => {
                self.idle_samples = 0;
                None
            }
        }
    }
}

fn transport_701(action: &str, error: &str) -> bool {
    error.starts_with(&format!("{action}: HTTP 500 ")) && error.contains(", 701 ")
}

// Cancel only read-only background requests; never cancel or replay a transport write.
async fn interruptible_poll<T>(
    interrupt: impl std::future::Future<Output = ()>,
    poll: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = interrupt => None,
        result = poll => Some(result),
    }
}

fn startup_quiet(elapsed: Duration) -> bool {
    elapsed < STARTUP_QUIET
}

// A renderer can briefly report STOPPED or PAUSED while its decoder starts. Never
// interpret such a sample as a playback command or retry after Play was accepted.
fn interruption_confirmed(elapsed: Duration, consecutive: bool, finished: bool) -> bool {
    consecutive && (finished || elapsed >= STARTUP_SETTLE)
}

fn port(name: &str, default: u16) -> Result<u16, String> {
    match std::env::var(name) {
        Ok(value) => value.parse().map_err(|_| format!("Invalid {name}")),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(_) => Err(format!("Invalid {name}")),
    }
}

fn seconds(value: &str) -> Option<f64> {
    let parts: Vec<&str> = value.trim().split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let h = parts[0].parse::<u64>().ok()?;
    let m = parts[1].parse::<u64>().ok()?;
    let s = parts[2].parse::<f64>().ok()?;
    if m >= 60 || !(0.0..60.0).contains(&s) {
        return None;
    }
    Some(h as f64 * 3600.0 + m as f64 * 60.0 + s)
}

// UPnP error 701 (Transition not available) is reported by Libratone as "Seek not
// allowed" during startup. Only this specific SOAP fault merits a retry.
fn startup_seek_retryable(error: &str) -> bool {
    transport_701("Seek", error)
}

// Never replay a transient startup sample, a paused session, or another
// controller's resource. A confirmed owned stop gets one attempt per track.
fn recoverable_stop(
    status: &str,
    owned: bool,
    wanted: bool,
    attempted: bool,
    elapsed: Duration,
) -> bool {
    idle_transport(status) && owned && wanted && !attempted && elapsed >= STARTUP_SETTLE
}

fn recovery_seek_offset(previous: f64, actual: Option<f64>, duration: f64) -> Option<u64> {
    (previous.is_finite()
        && previous >= 1.0
        && previous < duration
        && actual.is_some_and(|position| position + 3.0 < previous))
    .then_some(previous as u64)
}

// Keep the essential state and ownership reads separate from optional position
// information: a slow GetPositionInfo must not discard a valid STOPPED sample.
async fn transport_snapshot(renderer: &Renderer) -> anyhow::Result<(String, String)> {
    tokio::time::timeout(Duration::from_secs(2), async {
        Ok::<_, anyhow::Error>((renderer.state().await?, renderer.current_uri().await?))
    })
    .await
    .map_err(|_| anyhow::anyhow!("DLNA status timeout"))?
}

fn ended(playing_seen: bool, previous: f64, duration: f64) -> bool {
    // The renderer's final position can lag a few seconds behind EOF.
    playing_seen && duration > 0.0 && previous > 0.0 && previous + 6.0 >= duration
}

fn confirmed(samples: &mut u8, observed: bool) -> bool {
    *samples = if observed { samples.saturating_add(1) } else { 0 };
    *samples >= 2
}

impl AppState {
    pub(crate) async fn dlna_autonomous_status(&self) -> Result<serde_json::Value, String> {
        #[cfg(target_os = "linux")]
        {
            let root = self.autonomous_root().map_err(|e| e.to_string())?;
            let session = crate::dlna_autonomous::status(&root).map_err(|e| e.to_string())?;
            Ok(serde_json::json!({
                "supported": true,
                "name": session.as_ref().map(|s| &s.name),
                "tracks": session.as_ref().map_or(0, |s| s.tracks),
            }))
        }
        #[cfg(not(target_os = "linux"))]
        Ok(serde_json::json!({"supported": false, "name": null, "tracks": 0}))
    }

    #[cfg(target_os = "linux")]
    fn autonomous_root(&self) -> anyhow::Result<std::path::PathBuf> {
        crate::dlna_autonomous::root(&self.app.path().app_data_dir()?)
    }

    pub(crate) async fn dlna_autonomous_stop(&self) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        {
            let root = self.autonomous_root().map_err(|e| e.to_string())?;
            crate::dlna_autonomous::stop(&root).await.map_err(|e| e.to_string())
        }
        #[cfg(not(target_os = "linux"))]
        Err("Autonomous playback is currently Linux-only".into())
    }

    pub(crate) async fn dlna_autonomous_start(
        self: &Arc<Self>,
        udn: &str,
        count: usize,
    ) -> Result<usize, String> {
        #[cfg(target_os = "linux")]
        {
            self.autonomous_handoff(udn, count).await.map_err(|e| e.to_string())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (udn, count);
            Err("Autonomous playback is currently Linux-only".into())
        }
    }

    #[cfg(target_os = "linux")]
    async fn autonomous_handoff(
        self: &Arc<Self>,
        udn: &str,
        count: usize,
    ) -> anyhow::Result<usize> {
        use crate::dlna_autonomous as autonomous;
        anyhow::ensure!((1..=64).contains(&count), "Choose between 1 and 64 tracks");
        let _switch = self.dlna.switch.lock().await;
        anyhow::ensure!(
            !self.showing_remote() && !self.lt.in_room().await,
            "Leave shared listening first"
        );
        let (speed, semitones, reverb) = self.player.playback_params();
        anyhow::ensure!(
            speed == 1.0 && semitones == 0 && !reverb.enabled && !self.karaoke_active(),
            "Turn off tempo, pitch, reverb and karaoke effects first"
        );
        let root = self.autonomous_root()?;
        let _lease = autonomous::prepare_lease(&root)?;
        autonomous::reset(&root)?;
        let candidate = self
            .dlna
            .devices
            .lock()
            .await
            .iter()
            .find(|r| r.udn == udn)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Speaker not found; refresh devices"))?;
        let renderer = limusic_dlna::renderer_at(candidate.description_url()).await?;
        anyhow::ensure!(renderer.udn == candidate.udn, "Speaker identity changed; refresh devices");
        let relay_port = port("LIMUSIC_DLNA_RELAY_PORT", 8765).map_err(|e| anyhow::anyhow!(e))?;
        let (gen, items) = {
            let q = self.queue.lock().await;
            let items: Vec<_> = q.items.iter().skip(q.current).take(count).cloned().collect();
            anyhow::ensure!(!items.is_empty(), "Queue is empty");
            (self.generation.fetch_add(1, Ordering::SeqCst) + 1, items)
        };
        let _loading = LoadInFlight::new(&self.loading, gen);
        let _reload = self.reload_mutex.lock().await;
        anyhow::ensure!(self.generation.load(Ordering::SeqCst) == gen, "Playback superseded");
        {
            let mut session = self.dlna.session.lock().await;
            session.stop_owned().await?;
            // Block mpv playback events before stopping the local output.
            self.dlna.active.store(true, Ordering::SeqCst);
            if let Err(error) = self.player.stop() {
                self.dlna.active.store(session.renderer.is_some(), Ordering::SeqCst);
                return Err(anyhow::anyhow!(error.to_string()));
            }
            session.renderer = Some(renderer.clone());
            #[cfg(target_os = "linux")]
            self.dlna.volume_selection.fetch_add(1, Ordering::SeqCst);
            let _ = self.app.emit("dlna-output", session.renderer.clone());
        }
        self.dlna_play_state(false);
        self.queue.lock().await.forget_lookahead();
        self.dlna.prepared.lock().await.take();
        self.persist_queue().await;

        // Each existing conversion produces CBR 44.1 kHz stereo MP3 frames without tags or
        // Xing headers. Append the complete frame streams in queue order, with a shared cap.
        // No account headers, source URLs or file paths are passed to the detached worker.
        let mut prepared = tempfile::NamedTempFile::new_in(&root)?;
        let mut bytes = 0u64;
        for (index, item) in items.iter().enumerate() {
            anyhow::ensure!(self.generation.load(Ordering::SeqCst) == gen, "Playback superseded");
            let _ = self.app.emit(
                "dlna-autonomous-progress",
                serde_json::json!({
                    "current": index + 1, "total": items.len(),
                }),
            );
            let data = self
                .resolve(
                    &item.video_id,
                    item.is_upload,
                    parse_duration_ms(item.duration.as_deref()) / 1000,
                )
                .await?;
            let (dir, _) = self.prepare_mp3(&data, gen).await?;
            let mut file = std::fs::File::open(dir.path().join("track.mp3"))?;
            let size = file.metadata()?.len();
            anyhow::ensure!(
                size > 0 && size <= MAX_MP3 - bytes,
                "Autonomous playlist exceeds 128 MiB; choose fewer tracks"
            );
            bytes += std::io::copy(&mut file, prepared.as_file_mut())?;
            anyhow::ensure!(bytes <= MAX_MP3, "Autonomous playlist exceeds 128 MiB");
        }
        anyhow::ensure!(self.generation.load(Ordering::SeqCst) == gen, "Playback superseded");
        prepared.as_file().sync_all()?;
        prepared.persist(root.join("audio.mp3"))?;
        let request = autonomous::Request {
            id: format!("{:016x}{:016x}", rand::random::<u64>(), rand::random::<u64>()),
            description: renderer.description_url().to_owned(),
            udn: renderer.udn.clone(),
            name: renderer.name.clone(),
            port: relay_port,
            tracks: items.len(),
        };
        let result =
            autonomous::launch(&root, &request, || self.generation.load(Ordering::SeqCst) == gen)
                .await;
        if let Err(error) = result {
            // The worker closes its own relay on cancellation. If it never started,
            // do not leave prepared audio behind. A late worker is cancelled by the marker.
            let _ = std::fs::remove_file(root.join("audio.mp3"));
            return Err(error);
        }
        // The helper now owns its URI and relay. Normal desktop quit must not stop it.
        let mut session = self.dlna.session.lock().await;
        if self.generation.load(Ordering::SeqCst) != gen {
            // A newer desktop play request won the race after the worker became ready.
            drop(session);
            let _ =
                std::fs::OpenOptions::new().write(true).create_new(true).open(root.join("stop"));
            anyhow::bail!("Playback superseded");
        }
        // A successful detached handoff also counts as the last chosen remote speaker.
        self.remember_dlna_output(Some(&renderer));
        #[cfg(target_os = "linux")]
        session.restore_system_volume().await;
        session.renderer = None;
        self.dlna.active.store(false, Ordering::SeqCst);
        let _ = self.app.emit("dlna-output", Option::<Renderer>::None);
        drop(session);
        self.dlna_play_state(false);
        let _ = self.app.emit("volume", self.output_volume());
        Ok(items.len())
    }

    pub(crate) fn dlna_active(&self) -> bool {
        self.dlna.active.load(Ordering::SeqCst)
    }

    pub(super) fn dlna_wants_playback(&self, gen: u64) -> bool {
        self.dlna_active()
            && self.generation.load(Ordering::SeqCst) == gen
            && self.dlna.paused_generation.load(Ordering::SeqCst) != gen
    }

    pub(super) fn dlna_claim_retry(&self, gen: u64) -> bool {
        self.dlna_wants_playback(gen) && self.dlna.claim_retry(gen)
    }

    pub(crate) async fn dlna_selected(&self) -> Option<Renderer> {
        self.dlna.session.lock().await.renderer.clone()
    }

    pub(crate) fn output_volume(&self) -> i64 {
        if self.dlna_active() {
            self.dlna.volume.load(Ordering::Relaxed)
        } else {
            self.player.volume()
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn system_volume_target(&self) -> Option<u64> {
        (self.dlna_active()
            && !self.showing_remote()
            && self.db.get_setting("dlna_system_volume").as_deref() == Some("true"))
        .then(|| self.dlna.volume_selection.load(Ordering::SeqCst))
    }

    // The existing switch/session locks serialize mirror writes with output handover
    // and ordinary volume controls. Background reads never wait behind a track load.
    #[cfg(target_os = "linux")]
    pub(crate) async fn sync_system_volume(
        &self,
        target: u64,
        backend: crate::system_volume::Backend,
        sample: crate::system_volume::Sample,
        read_remote: bool,
    ) -> anyhow::Result<()> {
        let Ok(_switch) = self.dlna.switch.try_lock() else { return Ok(()) };
        let Ok(mut session) = self.dlna.session.try_lock() else { return Ok(()) };
        if self.system_volume_target() != Some(target) || self.current_loading() {
            return Ok(());
        }
        if session.track.as_ref().is_some_and(|track| startup_quiet(track.started.elapsed())) {
            return Ok(());
        }
        if self.dlna.native_queue.lock().await.as_ref().is_some_and(|queue| {
            queue.generation == self.generation.load(Ordering::SeqCst)
                && (startup_quiet(queue.started.elapsed())
                    || (queue.playing && queue.position < 3.0))
        }) {
            return Ok(());
        }
        let Some(renderer) = session.renderer.clone() else { return Ok(()) };
        let volume = if session
            .volume_mirror
            .as_ref()
            .is_some_and(|m| m.matches(target, backend, &sample))
        {
            session
                .volume_mirror
                .as_mut()
                .expect("checked mirror")
                .sync(sample, &renderer, read_remote)
                .await?
        } else {
            // Restore an earlier sink before adopting the current speaker. A new
            // default sink never inherits the saved volume of an unrelated device.
            if let Some(old) = session.volume_mirror.take() {
                if let Err(error) = old.restore().await {
                    session.volume_mirror = Some(old);
                    return Err(error);
                }
                // Restoring may have changed the baseline; re-read on the next tick.
                return Ok(());
            }
            let mirror =
                crate::system_volume::Mirror::start(target, backend, sample, &renderer).await?;
            let volume = mirror.volume();
            session.volume_mirror = Some(mirror);
            volume
        };
        if self.dlna.volume.swap(volume, Ordering::Relaxed) != volume {
            if volume > 0 {
                crate::hotkeys::LAST_NONZERO_VOLUME.store(volume, Ordering::Relaxed);
            }
            self.emit_own("volume", volume);
            self.media_set_volume(volume);
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn restore_system_volume_if_inactive(&self) {
        let Ok(_switch) = self.dlna.switch.try_lock() else { return };
        let Ok(mut session) = self.dlna.session.try_lock() else { return };
        if self.system_volume_target().is_none() {
            session.restore_system_volume().await;
        }
    }

    async fn mixer_renderer(&self, udn: &str) -> Result<Renderer, String> {
        let renderer = self.dlna_selected().await.ok_or("No speaker selected")?;
        if renderer.udn != udn || self.showing_remote() || self.lt.in_room().await {
            return Err("Select the DLNA group first".into());
        }
        Ok(renderer)
    }

    pub(crate) async fn dlna_group_volumes(
        &self,
        udn: &str,
    ) -> Result<Vec<limusic_dlna::libratone_volume::MemberVolume>, String> {
        let mut slot = self.dlna.group_mixer.lock().await;
        let renderer = self.mixer_renderer(udn).await?;
        if slot.as_ref().is_none_or(|m| !m.matches(&renderer)) {
            *slot = Some(
                limusic_dlna::libratone_volume::Mixer::new(&renderer).map_err(|e| e.to_string())?,
            );
        }
        let mixer = slot.as_mut().expect("mixer initialized");
        mixer.validate_group(&renderer).await.map_err(|e| e.to_string())?;
        let rows = mixer.refresh().await.map_err(|e| e.to_string())?;
        let current = self.mixer_renderer(udn).await?;
        if !mixer.matches(&current) {
            return Err("Speaker selection changed".into());
        }
        Ok(rows)
    }

    pub(crate) async fn dlna_set_member_volume(
        &self,
        udn: &str,
        member_id: &str,
        volume: u8,
    ) -> Result<u8, String> {
        let mut slot = self.dlna.group_mixer.lock().await;
        let _switch = self.dlna.switch.lock().await;
        let renderer = self.mixer_renderer(udn).await?;
        let mixer = slot.as_mut().ok_or("Open the group mixer first")?;
        mixer.validate_group(&renderer).await.map_err(|e| e.to_string())?;
        mixer.set(member_id, volume).await.map_err(|e| e.to_string())
    }

    pub(crate) async fn set_output_volume(&self, volume: i64) -> Result<(), String> {
        self.dlna.poll_interrupt.notify_waiters();
        let volume = volume.clamp(0, 100);
        if let Some(result) = self.native_control("volume", Some(volume as u32)).await {
            return result;
        }
        let session = self.dlna.session.lock().await;
        if let Some(renderer) = &session.renderer {
            renderer.set_volume(volume as u8).await.map_err(|e| e.to_string())?;
            self.dlna.volume.store(volume, Ordering::Relaxed);
            Ok(())
        } else {
            self.player.set_volume(volume).map_err(|e| e.to_string())
        }
    }

    pub(crate) async fn dlna_discover(&self) -> Result<Discovery, String> {
        let mut scan = self.dlna.scan.lock().await;
        // A second picker or startup restore may have waited for the same scan.
        // Reuse only a just-completed, freshly validated snapshot.
        if let Some(output) = Output::recent_discovery(&scan, std::time::Instant::now()) {
            return Ok(output);
        }
        let interface = match std::env::var("LIMUSIC_DLNA_INTERFACE") {
            Ok(ip) => Some(ip.parse::<Ipv4Addr>().map_err(|_| "Invalid LIMUSIC_DLNA_INTERFACE")?),
            Err(std::env::VarError::NotPresent) => None,
            Err(_) => return Err("Invalid LIMUSIC_DLNA_INTERFACE".into()),
        };
        let reply_port = port("LIMUSIC_DLNA_SSDP_PORT", 1901)?;
        let verbose = std::env::var("LIMUSIC_DLNA_VERBOSE").as_deref() == Ok("1");
        let mut known: Vec<(String, String)> = self
            .db
            .get_setting(KNOWN)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        known.truncate(MAX_KNOWN);
        let locations: Vec<String> = self
            .db
            .get_setting(MANUAL)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let mut tasks = tokio::task::JoinSet::new();
        for url in locations.into_iter().take(16) {
            tasks.spawn(async move { (None, limusic_dlna::renderer_at(&url).await) });
        }
        // Known descriptions bypass multicast, but a reused IP must still return the same UDN.
        for (udn, url) in known.iter().cloned() {
            tasks.spawn(async move { (Some(udn), limusic_dlna::renderer_at(&url).await) });
        }
        let (mut output, scan_error) =
            match limusic_dlna::discover_devices(interface, reply_port, verbose).await {
                Ok(output) => (output, None),
                Err(error) => (Discovery::default(), Some(error)),
            };
        let devices = &mut output.renderers;
        while let Some(task) = tasks.join_next().await {
            match task {
                Ok((expected, Ok(device))) => {
                    if expected.as_ref().is_some_and(|id| id != &device.udn) {
                        continue;
                    }
                    if !devices.iter().any(|d| d.udn == device.udn) {
                        devices.push(device);
                    }
                }
                Ok((_, Err(error))) => {
                    if verbose {
                        eprintln!("DLNA saved endpoint: {error:#}");
                    }
                }
                Err(error) => eprintln!("DLNA endpoint task: {error}"),
            }
        }
        // Never show cached devices as online without a fresh description response.
        for device in devices.iter() {
            known.retain(|(id, _)| id != &device.udn);
            known.insert(0, (device.udn.clone(), device.description_url().to_owned()));
        }
        known.truncate(MAX_KNOWN);
        if let Ok(json) = serde_json::to_string(&known) {
            self.db.set_setting(KNOWN, &json);
        }
        tracing::info!(
            renderers = devices.len(),
            servers = output.servers.len(),
            "DLNA discovery complete"
        );
        devices.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        output.servers.sort_by_key(|server| server.name.to_lowercase());
        {
            let mut previous = self.dlna.servers.lock().await;
            for server in &mut output.servers {
                if let Some(old) = previous.iter().find(|old| old.udn == server.udn) {
                    server.reuse_recovery_index(old);
                }
            }
            *previous = output.servers.clone();
        }
        *self.dlna.devices.lock().await = devices.clone();
        if devices.is_empty() {
            if let Some(e) = scan_error {
                return Err(format!("DLNA discovery: {e}"));
            }
        }
        // Group names are advertised by the leader, not manufactured by this app.
        // Discovery must not queue behind a slow transport/volume operation.
        // Playback revalidates the selected description before a new load.
        if let Ok(mut session) = self.dlna.session.try_lock() {
            let idle = session.track.is_none();
            if let Some(current) = session.renderer.as_mut() {
                if let Some(updated) = devices.iter().find(|d| d.udn == current.udn) {
                    // A native group can change its control endpoint. Do not retarget an active
                    // relay, but an idle selection should use the freshly validated description.
                    if idle {
                        *current = updated.clone();
                    } else if updated.address == current.address {
                        current.name = updated.name.clone();
                    }
                    let _ = self.app.emit("dlna-output", Some(current.clone()));
                }
            }
        }
        *scan = Some((std::time::Instant::now(), output.clone()));
        Ok(output)
    }

    pub(crate) async fn dlna_search_playlists(
        &self,
        server_id: &str,
        folder: &str,
        offset: u32,
        generic: bool,
    ) -> Result<MediaPage, String> {
        let server = self.native_server(server_id).await?;
        let page =
            server.search_playlists(folder, offset, generic).await.map_err(|e| e.to_string())?;
        let mut hints = self.dlna.artwork_hints.lock().await;
        for entry in &page.entries {
            if let Some(url) = &entry.artwork {
                if hints.len() >= 4096 {
                    hints.clear();
                }
                hints.insert((server.udn.clone(), entry.id.clone()), url.clone());
            }
        }
        Ok(page)
    }

    pub(crate) async fn dlna_browse_server(
        &self,
        server_id: &str,
        folder: &str,
        offset: u32,
        requested_count: Option<u32>,
    ) -> Result<MediaPage, String> {
        let server = self
            .dlna
            .servers
            .lock()
            .await
            .iter()
            .find(|s| s.udn == server_id)
            .cloned()
            .ok_or("Media server is no longer available. Refresh devices.")?;
        let page = server
            .browse_library(folder, offset, requested_count.unwrap_or(32))
            .await
            .map_err(|error| error.to_string())?;
        // Some servers expose art in BrowseDirectChildren but omit it from
        // BrowseMetadata. Remember these validated URLs without fetching images.
        let mut hints = self.dlna.artwork_hints.lock().await;
        for entry in page.entries.iter().filter(|e| e.folder) {
            let key = (server.udn.clone(), entry.id.clone());
            if let Some(url) = &entry.artwork {
                if hints.len() >= 4096 {
                    hints.clear();
                }
                hints.insert(key, url.clone());
            } else {
                hints.remove(&key);
            }
        }
        Ok(page)
    }

    pub(super) fn native_active(&self) -> bool {
        self.dlna.native_generation.load(Ordering::SeqCst) == self.generation.load(Ordering::SeqCst)
    }

    pub(super) fn native_position(&self) -> f64 {
        f64::from_bits(self.dlna.native_position.load(Ordering::Relaxed))
    }

    async fn native_remote(&self) -> Option<NativeQueueRemote> {
        self.dlna
            .native_queue
            .lock()
            .await
            .clone()
            .filter(|q| q.generation == self.generation.load(Ordering::SeqCst))
    }

    pub(super) async fn native_queue_snapshot(&self) -> Option<serde_json::Value> {
        self.native_remote().await.map(|q| q.queue_json())
    }

    pub(super) async fn native_playback_snapshot(&self) -> Option<serde_json::Value> {
        self.native_remote()
            .await
            .map(|q| q.playback_json(self.output_volume(), self.player.playback_params().2))
    }

    async fn native_server(&self, server_id: &str) -> Result<MediaServer, String> {
        if let Some(server) =
            self.dlna.servers.lock().await.iter().find(|s| s.udn == server_id).cloned()
        {
            return Ok(server);
        }
        let _ = self.dlna_discover().await?;
        self.dlna
            .servers
            .lock()
            .await
            .iter()
            .find(|s| s.udn == server_id)
            .cloned()
            .ok_or("Media server is no longer available. Refresh DLNA library.".into())
    }

    fn expose_dlna_artwork(&self, path: String) -> Option<String> {
        // The cover directory may not have existed at startup. Scope exactly this generated file.
        let scope = self.app.asset_protocol_scope();
        scope.allow_file(&path).ok()?;
        if let Ok(real) = std::path::Path::new(&path).canonicalize() {
            scope.allow_file(real).ok()?;
        }
        Some(path)
    }

    async fn cache_dlna_artwork(
        &self,
        server: &MediaServer,
        url: &str,
        key: &str,
    ) -> Option<String> {
        let dir = crate::local::covers_dir(&self.app);
        if let Some(path) = cached_artwork(&dir, key) {
            return self.expose_dlna_artwork(path);
        }
        let _slot = self.dlna.artwork_slots.acquire().await.ok()?;
        if let Some(path) = cached_artwork(&dir, key) {
            return self.expose_dlna_artwork(path);
        }
        let (bytes, ext) = server.download_artwork(url).await.ok()?;
        self.store_dlna_artwork(key, &bytes, ext)
    }

    fn store_dlna_artwork(&self, key: &str, bytes: &[u8], ext: &str) -> Option<String> {
        use std::io::Write;
        let dir = crate::local::covers_dir(&self.app);
        std::fs::create_dir_all(&dir).ok()?;
        let out = dir.join(format!("dlna-{key}.{ext}"));
        let mut temp = tempfile::NamedTempFile::new_in(&dir).ok()?;
        temp.write_all(bytes).ok()?;
        // Never follow or overwrite an existing cache entry, including a symlink.
        let _ = temp.persist_noclobber(&out);
        cached_artwork(&dir, key).and_then(|path| self.expose_dlna_artwork(path))
    }

    async fn dlna_artwork_index(
        &self,
        server: &MediaServer,
    ) -> Option<std::sync::Arc<limusic_dlna::ArtworkIndex>> {
        let key = (server.udn.clone(), server.address);
        let mut indexes = self.dlna.artwork_indexes.lock().await;
        if let Some((created, index)) = indexes.get(&key) {
            if created.elapsed() < Duration::from_secs(300) {
                return Some(index.clone());
            }
        }
        let index = tokio::time::timeout(Duration::from_secs(8), server.indexed_artwork())
            .await
            .ok()?
            .ok()?;
        let index = std::sync::Arc::new(index);
        if indexes.len() >= 32 {
            indexes.clear();
        }
        indexes.insert(key, (std::time::Instant::now(), index.clone()));
        Some(index)
    }

    pub(crate) async fn dlna_playlist_cover(&self, id: &str) -> Result<Option<String>, String> {
        let (server_id, folder, _) = playlist_parts(id)?;
        let server = self.native_server(&server_id).await?;
        let dir = crate::local::covers_dir(&self.app);
        let key = artwork_key("folder", &server, &folder);
        if let Some(path) = cached_artwork(&dir, &key) {
            return Ok(self.expose_dlna_artwork(path));
        }
        let hint = self
            .dlna
            .artwork_hints
            .lock()
            .await
            .get(&(server.udn.clone(), folder.clone()))
            .cloned();
        if let Some(url) = hint {
            if let Some(path) = self.cache_dlna_artwork(&server, &url, &key).await {
                return Ok(Some(path));
            }
        }
        // Limit metadata lookups as well as downloads, but don't hold a slot across both.
        let (candidates, samples) = {
            let _slot = self.dlna.artwork_slots.acquire().await.map_err(|e| e.to_string())?;
            server.folder_artwork(&folder).await.map_err(|e| e.to_string())?
        };
        for url in candidates {
            if let Some(path) = self.cache_dlna_artwork(&server, &url, &key).await {
                return Ok(Some(path));
            }
        }
        if let Some(index) = self.dlna_artwork_index(&server).await {
            for entry in &samples {
                if let Some(url) = index.cover(entry) {
                    if let Some(path) = self.cache_dlna_artwork(&server, &url, &key).await {
                        return Ok(Some(path));
                    }
                }
            }
        }
        // Some servers do not advertise albumArtURI at all. Sample only the
        // first three supported tracks; reuse the first real embedded cover.
        for entry in samples {
            let track_key = artwork_key("embedded", &server, &entry.id);
            let _slot = self.dlna.artwork_slots.acquire().await.map_err(|e| e.to_string())?;
            if let Some(path) = cached_artwork(&dir, &key) {
                return Ok(self.expose_dlna_artwork(path));
            }
            if let Some(path) = cached_artwork(&dir, &track_key) {
                if let (Ok(bytes), Some(ext)) = (
                    std::fs::read(&path),
                    std::path::Path::new(&path).extension().and_then(|v| v.to_str()),
                ) {
                    if let Some(path) = self.store_dlna_artwork(&key, &bytes, ext) {
                        return Ok(Some(path));
                    }
                }
            }
            if let Ok(Some((bytes, ext))) = server.embedded_artwork(&entry).await {
                let _ = self.store_dlna_artwork(&track_key, &bytes, ext);
                if let Some(path) = self.store_dlna_artwork(&key, &bytes, ext) {
                    return Ok(Some(path));
                }
            }
        }
        tracing::debug!("DLNA playlist has no usable advertised or embedded cover");
        Ok(None)
    }

    async fn cache_track_artwork(&self, server: &MediaServer, url: Option<&String>) {
        if let Some(url) = url {
            let key = artwork_key("image", server, url);
            let _ = self.cache_dlna_artwork(server, url, &key).await;
        }
    }

    async fn cache_track_artworks(&self, server: &MediaServer, urls: &[String]) {
        for batch in urls.chunks(4) {
            tokio::join!(
                self.cache_track_artwork(server, batch.first()),
                self.cache_track_artwork(server, batch.get(1)),
                self.cache_track_artwork(server, batch.get(2)),
                self.cache_track_artwork(server, batch.get(3)),
            );
        }
    }

    pub(crate) async fn native_playlist_page(
        &self,
        id: &str,
    ) -> Result<innertube::PlaylistPage, String> {
        let (server_id, folder, title) = playlist_parts(id)?;
        let server = self.native_server(&server_id).await?;
        // Recovered folders may exceed the renderer's native queue capacity.
        // Display all indexed tracks; the handoff path still checks its limits.
        let mut entries = if folder.starts_with("limusic-recovered:") {
            server.browse_library(&folder, 0, 0).await.map_err(|e| e.to_string())?.entries
        } else {
            server.native_playlist(&folder).await.map_err(|e| e.to_string())?.entries().to_vec()
        };
        let dir = crate::local::covers_dir(&self.app);
        // Best effort: missing or slow images must not block opening a playlist indefinitely.
        let mut seen = std::collections::HashSet::new();
        if entries.iter().any(|entry| entry.artwork.is_none()) {
            if let Some(index) = self.dlna_artwork_index(&server).await {
                for entry in &mut entries {
                    if entry.artwork.is_none() {
                        entry.artwork = index.cover(entry);
                    }
                }
            }
        }
        let urls: Vec<String> = entries
            .iter()
            .filter_map(|entry| entry.artwork.clone())
            .filter(|url| seen.insert(url.clone()))
            .collect();
        // Fixed-size batches avoid the higher-ranked borrowed async closure in
        // for_each_concurrent that prevented the Tauri command future from being Send.
        let artwork = self.cache_track_artworks(&server, &urls);
        let _ = tokio::time::timeout(Duration::from_secs(6), async {
            tokio::join!(artwork, self.dlna_playlist_cover(id))
        })
        .await;
        let items = native_rows(id, &server, &dir, &entries);
        let thumbnail = cached_artwork(&dir, &artwork_key("folder", &server, &folder))
            .and_then(|path| self.expose_dlna_artwork(path))
            .or_else(|| items.iter().find_map(|item| item.thumbnail.clone()));
        crate::local::allow_covers(&self.app, &items);
        let source = match server.recovered_original_available(&folder).await {
            Some(true) => " • Original M3U",
            Some(false) => " • Recovered directory (M3U unavailable)",
            None => "",
        };
        Ok(innertube::PlaylistPage {
            title: Some(title),
            subtitle: Some(format!("{} • {} tracks{source}", server.name, items.len())),
            thumbnail,
            description: None,
            privacy: None,
            cover: None,
            items,
            continuation: None,
            owned: false,
            collaborative: false,
            contributor: false,
            sort_menu: None,
            suggestions: None,
        })
    }

    pub(crate) async fn dlna_play_server_playlist(
        &self,
        server_id: &str,
        folder: &str,
        speaker_id: &str,
    ) -> Result<usize, String> {
        let id = format!(
            "{DLNA_PLAYLIST_PREFIX}{}",
            serde_json::json!([server_id, folder, "DLNA playlist"])
        );
        self.play_native(&id, None, None, false, Some(speaker_id)).await
    }

    pub(crate) async fn play_native(
        &self,
        id: &str,
        requested: Option<&[SongItem]>,
        start: Option<usize>,
        shuffle: bool,
        speaker_id: Option<&str>,
    ) -> Result<usize, String> {
        let requested_gen = self.generation.load(Ordering::SeqCst);
        let (server_id, folder, title) = playlist_parts(id)?;
        let server = self.native_server(&server_id).await?;
        let playlist = server.native_playlist(&folder).await.map_err(|e| e.to_string())?;
        // No artwork I/O on the handoff path: reuse files fetched while browsing.
        let rows =
            native_rows(id, &server, &crate::local::covers_dir(&self.app), playlist.entries());
        crate::local::allow_covers(&self.app, &rows);
        let mut order: Vec<usize> = (0..rows.len()).collect();
        if let Some(requested) = requested {
            order = requested
                .iter()
                .map(|row| {
                    rows.iter()
                        .position(|r| r.video_id == row.video_id)
                        .ok_or("Playlist changed; refresh it before playing")
                })
                .collect::<Result<Vec<_>, _>>()?;
        }
        let start = start.unwrap_or(0);
        if start >= order.len() {
            return Err("Invalid playlist start".into());
        }
        let start = if shuffle {
            use rand::seq::SliceRandom;
            order.shuffle(&mut rand::thread_rng());
            0
        } else {
            start
        };
        let playlist = playlist.reordered(&server, &order).map_err(|e| e.to_string())?;
        let items: Vec<_> = order.iter().map(|i| rows[*i].clone()).collect();
        let _switch = self.dlna.switch.lock().await;
        if self.showing_remote() || self.lt.in_room().await {
            return Err("Leave shared listening first".into());
        }
        #[cfg(target_os = "linux")]
        if self.dlna_autonomous_status().await?["name"].is_string() {
            return Err("Stop the desktop autonomous playback first".into());
        }
        let _load = self.reload_mutex.lock().await;
        let mut session = self.dlna.session.lock().await;
        let selected = session
            .renderer
            .as_ref()
            .filter(|r| speaker_id.is_none_or(|id| id == r.udn))
            .ok_or("Select a DLNA speaker first.")?;
        let renderer = limusic_dlna::renderer_at(selected.description_url())
            .await
            .map_err(|e| e.to_string())?;
        if renderer.udn != selected.udn {
            return Err("Speaker identity changed. Refresh devices.".into());
        }
        renderer.check_native_playlist(&playlist).await.map_err(|e| e.to_string())?;
        let gen = requested_gen + 1;
        self.generation
            .compare_exchange(requested_gen, gen, Ordering::SeqCst, Ordering::SeqCst)
            .map_err(|_| "Playback changed while opening the playlist.")?;
        self.dlna.native_generation.store(u64::MAX, Ordering::SeqCst);
        if let Some(old) = self.dlna.native_queue.lock().await.take() {
            self.lastfm.end_native(old.generation);
        }
        let result = session.stop_owned().await;
        self.dlna_play_state(false);
        result.map_err(|e| e.to_string())?;
        let result = async {
            if !self.dlna_wants_playback(gen) {
                return Err("Playback superseded".into());
            }
            let state = renderer.state().await.map_err(|e| e.to_string())?;
            if !self.dlna_wants_playback(gen) {
                return Err("Playback superseded".into());
            }
            if !matches!(state.as_str(), "STOPPED" | "NO_MEDIA_PRESENT") {
                renderer.stop().await.map_err(|e| e.to_string())?;
            }
            renderer
                .play_native_playlist_at(&playlist, start, || self.dlna_wants_playback(gen))
                .await
                .map_err(|e| e.to_string())
        }
        .await;
        drop(session);
        let uri = match result {
            Ok(uri) => uri,
            Err(error) => {
                if self.generation.load(Ordering::SeqCst) == gen {
                    self.emit_own_playback().await;
                }
                return Err(error);
            }
        };
        let queue = NativeQueueRemote {
            renderer,
            uri,
            generation: gen,
            source_id: id.into(),
            source_name: title,
            items,
            index: start,
            playing: true,
            position: 0.0,
            duration: 0.0,
            shuffle,
            unavailable: false,
            listen: NativeListenClock::default(),
            started: std::time::Instant::now(),
        };
        self.dlna.native_position.store(0, Ordering::Relaxed);
        *self.dlna.native_queue.lock().await = Some(queue.clone());
        self.dlna.native_generation.store(gen, Ordering::SeqCst);
        self.publish_native(&queue, true);
        Ok(playlist.len())
    }

    fn publish_native(&self, queue: &NativeQueueRemote, changed: bool) {
        if self.generation.load(Ordering::SeqCst) != queue.generation {
            return;
        }
        self.dlna.native_position.store(queue.position.to_bits(), Ordering::Relaxed);
        if changed {
            self.emit_own("queue-changed", queue.queue_json());
            if let Some(item) = queue.items.get(queue.index) {
                self.emit_own("now-playing", Self::now_playing_json(item, "dlna", false));
                crate::windowtitle::apply(&self.app, Some(item));
                self.media_show(item);
            }
        }
        self.emit_own("position", serde_json::json!({"position": queue.position}));
        self.emit_own("duration", serde_json::json!({"duration": queue.duration}));
        self.emit_own("playback-state", if queue.playing { "playing" } else { "paused" });
        self.media_set_playing(queue.playing);
        crate::tray::set_playing(&self.app, queue.playing);
        if let Some(m) = &self.media {
            m.set_duration(queue.duration, 1.0);
        }
    }

    async fn poll_native(&self) {
        let interrupt = self.dlna.poll_interrupt.notified();
        let Ok(_switch) = self.dlna.switch.try_lock() else { return };
        let Some(mut queue) = self.native_remote().await else { return };
        if startup_quiet(queue.started.elapsed()) {
            return;
        }
        let poll = tokio::time::timeout(Duration::from_secs(5), async {
            let position = queue.renderer.native_queue_position(&queue.uri).await?;
            // Avoid extra RenderingControl traffic while the decoder starts a track.
            let volume = if position.1 == queue.index + 1
                && position.2.as_deref().and_then(seconds).is_some_and(|p| p >= 3.0)
            {
                tokio::time::timeout(Duration::from_millis(300), queue.renderer.volume())
                    .await
                    .ok()
                    .and_then(Result::ok)
            } else {
                None
            };
            Ok::<_, anyhow::Error>((position, volume))
        });
        let Some(sample) = interruptible_poll(interrupt, poll).await else { return };
        let old_index = queue.index;
        let mut observation = None;
        match sample {
            Ok(Ok(((state, track, position, duration), volume))) => {
                let position = position.as_deref().and_then(seconds);
                if track > 0 && track <= queue.items.len() {
                    queue.index = track - 1;
                    observation = Some(position);
                }
                queue.position = position.unwrap_or(0.0);
                queue.duration = duration
                    .as_deref()
                    .and_then(seconds)
                    .filter(|d| *d > 0.0)
                    .unwrap_or_else(|| {
                        queue
                            .items
                            .get(queue.index)
                            .map(|item| parse_duration_ms(item.duration.as_deref()) as f64 / 1000.0)
                            .unwrap_or(0.0)
                    });
                queue.playing = state == "PLAYING";
                queue.unavailable = false;
                if let Some(volume) = volume {
                    self.dlna.volume.store(volume as i64, Ordering::Relaxed);
                    self.emit_own("volume", volume as i64);
                    self.media_set_volume(volume as i64);
                }
            }
            _ => {
                if !queue.unavailable {
                    self.emit_notice("Native speaker queue unavailable; playback controls will verify ownership before sending commands.");
                }
                queue.unavailable = true;
                queue.playing = false;
            }
        }
        let mut slot = self.dlna.native_queue.lock().await;
        if self.generation.load(Ordering::SeqCst) != queue.generation {
            return;
        }
        if let Some(position) = observation {
            if queue.listen.index.is_some() && queue.listen.index != Some(queue.index) {
                self.lastfm.end_native(queue.generation);
            }
            let announce = queue.listen.observe(
                queue.index,
                queue.playing,
                position,
                std::time::Instant::now(),
            );
            if announce {
                if let Some(item) = queue.items.get(queue.index) {
                    self.lastfm.set_native_track(
                        queue.generation,
                        queue.index,
                        item,
                        queue.duration,
                    );
                }
            }
            if queue.playing && position.is_some() {
                self.lastfm.native_progress(
                    queue.generation,
                    queue.index,
                    queue.listen.heard,
                    queue.duration,
                );
            }
        } else {
            queue.listen.interrupt();
        }
        *slot = Some(queue.clone());
        drop(slot);
        self.publish_native(&queue, old_index != queue.index);
    }

    pub(crate) async fn dlna_native_queue_status(&self) -> Result<serde_json::Value, String> {
        Ok(self.native_remote().await.map(|q| serde_json::json!({
            "uri": q.uri, "speaker": q.renderer.name, "titles": q.items.iter().map(|i| &i.title).collect::<Vec<_>>(),
            "track": q.index + 1, "state": if q.playing { "PLAYING" } else { "PAUSED_PLAYBACK" },
            "position": q.position, "duration": q.duration, "volume": self.output_volume()
        })).unwrap_or(serde_json::Value::Null))
    }

    pub(super) async fn native_control(
        &self,
        action: &str,
        value: Option<u32>,
    ) -> Option<Result<(), String>> {
        let q = self.native_remote().await?;
        Some(self.dlna_native_queue_control(&q.uri, action, value).await)
    }

    pub(crate) async fn dlna_native_queue_control(
        &self,
        uri: &str,
        action: &str,
        value: Option<u32>,
    ) -> Result<(), String> {
        self.dlna.poll_interrupt.notify_waiters();
        let _switch = self.dlna.switch.lock().await;
        let queue = self
            .native_remote()
            .await
            .filter(|q| q.uri == uri)
            .ok_or("Native queue is no longer selected")?;
        if self.showing_remote() || self.lt.in_room().await {
            return Err("Leave shared listening first".into());
        }
        let selected =
            self.dlna_selected().await.ok_or("Select the native queue's speaker first")?;
        if selected.udn != queue.renderer.udn {
            return Err("Select the native queue's speaker first".into());
        }
        let r = &queue.renderer;
        let (state, track, position, _) =
            r.native_queue_position(uri).await.map_err(|e| e.to_string())?;
        if !self.native_active() {
            return Err("Playback superseded".into());
        }
        if track == 0 || track > queue.items.len() {
            return Err("Speaker did not report a valid queue position".into());
        }
        // A transport request can move the clock even if the SOAP response is lost.
        if action != "volume" {
            if let Some(current) = self
                .dlna
                .native_queue
                .lock()
                .await
                .as_mut()
                .filter(|q| q.generation == queue.generation && q.uri == queue.uri)
            {
                current.listen.interrupt();
            }
        }
        let result = match action {
            "previous"
                if position.as_deref().and_then(seconds).unwrap_or(0.0) > PREV_REWIND_SECS =>
            {
                r.seek(0).await
            }
            "previous" if track > 1 => r.native_queue_seek_track(track - 1).await,
            "previous" => r.seek(0).await,
            "next" if track < queue.items.len() => r.native_queue_seek_track(track + 1).await,
            "next" => return Ok(()),
            "track" => {
                let target = value.ok_or("Missing track number")? as usize;
                if target == 0 || target > queue.items.len() {
                    return Err("Track outside native queue".into());
                }
                r.native_queue_seek_track(target).await.map_err(|e| e.to_string())?;
                if state != "PLAYING"
                    && self.native_active()
                    && r.current_uri().await.ok().as_deref() == Some(uri)
                {
                    r.play().await
                } else {
                    Ok(())
                }
            }
            "toggle" if state == "PLAYING" => r.pause().await,
            "toggle" if state == "PAUSED_PLAYBACK" || state == "STOPPED" => r.play().await,
            "pause" if state == "PLAYING" => r.pause().await,
            "pause" => return Ok(()),
            "seek" => r.seek(value.ok_or("Missing seek position")? as u64).await,
            "volume" => {
                let v = value.filter(|v| *v <= 100).ok_or("Invalid volume")?;
                r.set_volume(v as u8).await.map_err(|e| e.to_string())?;
                self.dlna.volume.store(v as i64, Ordering::Relaxed);
                Ok(())
            }
            _ => return Err("Unsupported native queue action or transport state".into()),
        };
        result.map_err(|e| e.to_string())
    }

    pub(crate) async fn dlna_play_server_track(
        &self,
        server_id: &str,
        folder: &str,
        offset: u32,
        track_id: &str,
        speaker_id: &str,
    ) -> Result<Option<bool>, String> {
        let requested_gen = self.generation.load(Ordering::SeqCst);
        let page = self.dlna_browse_server(server_id, folder, offset, None).await?;
        let mut tracks = page.entries.iter().filter(|entry| !entry.folder);
        let entry = tracks
            .find(|entry| entry.id == track_id)
            .ok_or("Track is no longer listed. Reopen the folder.")?;
        let next = tracks.next();
        let _switch = self.dlna.switch.lock().await;
        #[cfg(target_os = "linux")]
        if self.dlna_autonomous_status().await?["name"].is_string() {
            return Err(
                "Stop the desktop autonomous playback before handing off a server track.".into()
            );
        }
        let _load = self.reload_mutex.lock().await;
        let mut session = self.dlna.session.lock().await;
        let selected = session
            .renderer
            .as_ref()
            .filter(|renderer| renderer.udn == speaker_id)
            .ok_or("Select a DLNA speaker first.")?;
        let renderer = limusic_dlna::renderer_at(selected.description_url())
            .await
            .map_err(|error| error.to_string())?;
        if renderer.udn != speaker_id {
            return Err("Speaker identity changed. Refresh devices and select it again.".into());
        }
        let gen = requested_gen + 1;
        self.generation
            .compare_exchange(requested_gen, gen, Ordering::SeqCst, Ordering::SeqCst)
            .map_err(|_| "Playback changed while opening the track.")?;
        let result = session.stop_owned().await;
        self.dlna_play_state(false);
        result.map_err(|error| error.to_string())?;
        // The speaker pulls these URLs from the server. No relay session owns the stream.
        if !self.dlna_wants_playback(gen) {
            return Err("Playback superseded.".into());
        }
        renderer.load_server_track(entry).await.map_err(|error| error.to_string())?;
        if !self.dlna_wants_playback(gen) {
            return Err("Playback superseded.".into());
        }
        renderer.play().await.map_err(|error| error.to_string())?;
        if !self.dlna_wants_playback(gen) {
            if renderer.owns_server_track(entry).await.unwrap_or(false) {
                let _ = renderer.stop().await;
            }
            return Err("Playback superseded.".into());
        }
        if let Some(next) = next.filter(|_| self.dlna_wants_playback(gen)) {
            if !renderer.owns_server_track(entry).await.unwrap_or(false)
                || !self.dlna_wants_playback(gen)
            {
                return Ok(Some(false));
            }
            match renderer.queue_server_track(next).await {
                Ok(()) => return Ok(Some(true)),
                Err(error) => {
                    tracing::debug!(%error, "DLNA speaker rejected direct next track");
                    return Ok(Some(false));
                }
            }
        }
        Ok(None)
    }

    pub(crate) async fn dlna_add_renderer(&self, location: &str) -> Result<Renderer, String> {
        let mut scan = self.dlna.scan.lock().await;
        let device = limusic_dlna::renderer_at(location).await.map_err(|e| e.to_string())?;
        let mut urls: Vec<String> = self
            .db
            .get_setting(MANUAL)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if !urls.iter().any(|u| u == location) {
            if urls.len() >= 16 {
                return Err("At most 16 manual renderer URLs are supported".into());
            }
            urls.push(location.to_owned());
            self.db.set_setting(MANUAL, &serde_json::to_string(&urls).map_err(|e| e.to_string())?);
        }
        let mut devices = self.dlna.devices.lock().await;
        devices.retain(|d| d.udn != device.udn);
        devices.push(device.clone());
        *scan = None;
        Ok(device)
    }

    fn remember_dlna_output(&self, renderer: Option<&Renderer>) {
        let value = renderer
            .and_then(|r| serde_json::to_string(&(&r.udn, r.description_url())).ok())
            .unwrap_or_default();
        if let Err(error) = self.db.try_set_setting(LAST_OUTPUT, &value) {
            tracing::warn!(%error, "Could not remember DLNA output");
        }
    }

    pub(crate) fn cancel_dlna_restore(&self) {
        self.dlna.restore_cancelled.store(true, Ordering::SeqCst);
    }

    pub(crate) fn forget_dlna_output(&self) {
        self.cancel_dlna_restore();
        self.remember_dlna_output(None);
    }

    fn can_restore_dlna(&self) -> bool {
        !self.dlna.restore_cancelled.load(Ordering::SeqCst)
            && self.generation.load(Ordering::SeqCst) == 0
            && !self.dlna_active()
            && !self.showing_remote()
            && !self.current_loading()
            && self.player.is_idle()
    }

    /// Restore the selected endpoint, not the speaker's playback session. Returning false
    /// suppresses startup autoplay if the remembered destination is unavailable or in use.
    pub(crate) async fn restore_dlna_output(&self) -> bool {
        let Some((udn, location)) = saved_output(self.db.get_setting(LAST_OUTPUT).as_deref())
        else {
            return self.can_restore_dlna();
        };
        if !self.can_restore_dlna() {
            return false;
        }
        let direct =
            tokio::time::timeout(Duration::from_secs(3), limusic_dlna::renderer_at(&location))
                .await
                .ok()
                .and_then(Result::ok)
                .filter(|r| r.udn == udn);
        let renderer = match direct {
            Some(renderer) => Some(renderer),
            None if self.can_restore_dlna() => {
                tokio::time::timeout(Duration::from_secs(10), self.dlna_discover())
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .and_then(|d| d.renderers.into_iter().find(|r| r.udn == udn))
            }
            None => None,
        };
        let Some(renderer) = renderer else {
            tracing::info!("Remembered DLNA output unavailable; leaving local playback selected");
            return false;
        };
        // Query only RenderingControl, and AVTransport state for the existing opt-in autoplay.
        // Never stop, start, or replace a stream during reconnection.
        let volume = tokio::time::timeout(Duration::from_secs(2), renderer.volume())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(50);
        let idle = if self.db.get_setting("play_on_start").as_deref() == Some("true") {
            tokio::time::timeout(Duration::from_secs(2), renderer.state())
                .await
                .ok()
                .and_then(Result::ok)
                .is_some_and(|s| matches!(s.as_str(), "STOPPED" | "NO_MEDIA_PRESENT"))
        } else {
            false
        };
        let _switch = self.dlna.switch.lock().await;
        let _reload = self.reload_mutex.lock().await;
        if !self.can_restore_dlna() || self.lt.in_room().await {
            return false;
        }
        let (speed, semitones, reverb) = self.player.playback_params();
        if speed != 1.0 || semitones != 0 || reverb.enabled || self.karaoke_active() {
            return false;
        }
        let mut session = self.dlna.session.lock().await;
        if !self.can_restore_dlna() || session.renderer.is_some() {
            return false;
        }
        session.renderer = Some(renderer.clone());
        self.dlna.active.store(true, Ordering::SeqCst);
        #[cfg(target_os = "linux")]
        self.dlna.volume_selection.fetch_add(1, Ordering::SeqCst);
        self.dlna.volume.store(volume as i64, Ordering::Relaxed);
        self.remember_dlna_output(Some(&renderer));
        let _ = self.app.emit("dlna-output", session.renderer.clone());
        let _ = self.app.emit("volume", self.output_volume());
        drop(session);
        let mut devices = self.dlna.devices.lock().await;
        if !devices.iter().any(|r| r.udn == renderer.udn) {
            devices.push(renderer.clone());
        }
        tracing::info!(speaker = %renderer.name, "Restored last DLNA output");
        idle
    }

    /// The device picker hands over the queue, not its contents. A paused queue stays paused.
    /// No new local audio starts unless the old relay has been released.
    pub(crate) async fn dlna_select(
        self: &Arc<Self>,
        udn: Option<&str>,
        resume: bool,
    ) -> Result<(), String> {
        self.cancel_dlna_restore();
        self.dlna.poll_interrupt.notify_waiters();
        let _switch = self.dlna.switch.lock().await;
        let target = match udn {
            Some(id) => {
                if self.showing_remote() || self.lt.in_room().await {
                    return Err("Select This computer and leave shared listening first".into());
                }
                let (speed, semitones, reverb) = self.player.playback_params();
                if speed != 1.0 || semitones != 0 || reverb.enabled || self.karaoke_active() {
                    return Err("Turn off tempo, pitch, reverb and karaoke effects before selecting a speaker".into());
                }
                Some(
                    self.dlna
                        .devices
                        .lock()
                        .await
                        .iter()
                        .find(|d| d.udn == id)
                        .cloned()
                        .ok_or("Speaker not found; refresh devices")?,
                )
            }
            None => None,
        };
        if self.dlna_selected().await.as_ref().map(|r| r.udn.as_str()) == udn {
            if udn.is_none() {
                self.remember_dlna_output(None);
            }
            return Ok(());
        }
        // The independent relay may hold the fixed LAN port. Stop it explicitly before
        // selecting a regular speaker; selecting This computer does not stop the handoff.
        #[cfg(target_os = "linux")]
        if udn.is_some() {
            self.dlna_autonomous_stop().await?;
        }
        let was_native = self.native_active();
        let loading = self.current_loading();
        let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let guard = self.reload_mutex.lock().await;
        if self.generation.load(Ordering::SeqCst) != gen {
            return Err("Playback selection superseded".into());
        }
        let position = f64::from_bits(self.latest_position.load(Ordering::Relaxed));
        let was_playing = !was_native && (loading || self.is_playing.load(Ordering::Relaxed));
        self.dlna.native_generation.store(u64::MAX, Ordering::SeqCst);
        if let Some(old) = self.dlna.native_queue.lock().await.take() {
            self.lastfm.end_native(old.generation);
        }
        let mut session = self.dlna.session.lock().await;
        if let Err(error) = session.stop_owned().await {
            self.dlna_play_state(false);
            return Err(format!(
                "Could not stop speaker: {error}. Audio relay closed; select the output again."
            ));
        }
        if target.is_some() {
            self.dlna.active.store(true, Ordering::SeqCst);
            if let Err(error) = self.player.stop() {
                self.dlna.active.store(session.renderer.is_some(), Ordering::SeqCst);
                return Err(error.to_string());
            }
        }
        #[cfg(target_os = "linux")]
        session.restore_system_volume().await;
        session.renderer = target;
        #[cfg(target_os = "linux")]
        self.dlna.volume_selection.fetch_add(1, Ordering::SeqCst);
        self.dlna.active.store(session.renderer.is_some(), Ordering::SeqCst);
        self.remember_dlna_output(session.renderer.as_ref());
        if let Some(renderer) = &session.renderer {
            // Never push the computer's volume to a newly selected speaker.
            let volume = renderer.volume().await.unwrap_or(50);
            self.dlna.volume.store(volume as i64, Ordering::Relaxed);
        }
        let _ = self.app.emit("dlna-output", session.renderer.clone());
        let _ = self.app.emit("volume", self.output_volume());
        drop(session);
        self.dlna_play_state(false);
        self.queue.lock().await.forget_lookahead();
        self.dlna.prepared.lock().await.take();
        if let Some(item) = self.current_item().await {
            *self.pending_seek.lock().unwrap() = Some((item.video_id, position.max(0.0)));
        }
        drop(guard);
        drop(_switch);
        if was_native {
            self.emit_own_playback().await;
        }
        if resume && was_playing && self.generation.load(Ordering::SeqCst) == gen {
            if self.start_current(gen).await {
                self.prime_lookahead(gen).await;
            } else {
                return Err(
                    "Playback could not be transferred. Select an output or press Play to retry."
                        .into(),
                );
            }
        }
        Ok(())
    }

    fn dlna_play_state(&self, playing: bool) {
        self.media_set_playing(playing);
        self.emit_own("playback-state", if playing { "playing" } else { "paused" });
        crate::tray::set_playing(&self.app, playing);
        if !playing {
            self.flush_position();
        }
    }

    pub(crate) async fn dlna_before_load(&self, gen: u64) -> bool {
        self.dlna.poll_interrupt.notify_waiters();
        let mut session = self.dlna.session.lock().await;
        if self.generation.load(Ordering::SeqCst) != gen {
            return false;
        }
        // An ordinary desktop/relay play supersedes the native observer.
        {
            let mut slot = self.dlna.native_queue.lock().await;
            if slot.as_ref().is_some_and(|q| q.generation != gen) {
                if let Some(old) = slot.take() {
                    self.lastfm.end_native(old.generation);
                }
            }
        }
        let result = session.stop_owned().await;
        self.dlna_play_state(false);
        if let Err(error) = result {
            self.emit_error("", &format!("DLNA stop: {error}"));
            return false;
        }
        true
    }

    /// One bounded, private next-track conversion. Never enqueues in mpv or sends a SOAP command.
    pub(super) async fn dlna_prime(self: &Arc<Self>, gen: u64) {
        let Some(_turn) = self.dlna.prime_turn(&self.generation, gen).await else { return };
        if !self.dlna_active()
            || self.generation.load(Ordering::SeqCst) != gen
            || self.current_loading()
        {
            return;
        }
        let next = {
            let q = self.queue.lock().await;
            next_index(q.items.len(), q.current, q.repeat)
                .and_then(|index| q.items.get(index).cloned())
        };
        let Some(item) = next else { return };
        // Do not cache local files: a user may replace or edit one before the next play.
        if crate::local::song_path(&item.video_id).is_some() {
            return;
        }
        {
            let mut slot = self.dlna.prepared.lock().await;
            if slot.as_ref().is_some_and(|p| p.generation == gen && p.video_id == item.video_id) {
                return;
            }
            *slot = None;
        }
        let data = match self
            .resolve(
                &item.video_id,
                item.is_upload,
                parse_duration_ms(item.duration.as_deref()) / 1000,
            )
            .await
        {
            Ok(data) => data,
            Err(_) => return, // the ordinary load owns error reporting and skip policy
        };
        if !self.dlna_active() || self.generation.load(Ordering::SeqCst) != gen {
            return;
        }
        if let Ok((directory, duration)) = self.prepare_mp3(&data, gen).await {
            let still_next = {
                let q = self.queue.lock().await;
                next_index(q.items.len(), q.current, q.repeat)
                    .and_then(|index| q.items.get(index))
                    .is_some_and(|next| next.video_id == item.video_id)
            };
            let mut slot = self.dlna.prepared.lock().await;
            if still_next && self.dlna_active() && self.generation.load(Ordering::SeqCst) == gen {
                *slot = Some(Prepared {
                    video_id: item.video_id,
                    generation: gen,
                    directory,
                    duration,
                });
                tracing::debug!("DLNA next-track MP3 ready");
            }
        }
    }

    async fn prepare_mp3(
        &self,
        data: &PlaybackData,
        gen: u64,
    ) -> anyhow::Result<(tempfile::TempDir, f64)> {
        anyhow::ensure!(
            !data.live && !player::is_hls(&data.stream_url),
            "Live/HLS audio is not supported on DLNA"
        );
        let dir = tempfile::Builder::new().prefix("limusic-dlna-").tempdir()?;
        let path = dir.path().join("track.mp3");
        let (input, protocols) = if let Some(path) = crate::local::song_path(&data.video_id) {
            (std::path::Path::new(path).canonicalize()?.to_string_lossy().into_owned(), "file")
        } else {
            // The existing proxy keeps cookies/headers and signed YouTube URLs inside Limusic.
            // Never hand them to a renderer, external executable or log.
            let url =
                crate::audioproxy::register(&data.stream_url, &data.headers).ok_or_else(|| {
                    anyhow::anyhow!("The local audio proxy is unavailable for this track")
                })?;
            (url, "http,tcp")
        };
        // AppImage's bundled libraries can be incompatible with the host FFmpeg executable.
        #[cfg(target_os = "linux")]
        let executable = if std::path::Path::new("/usr/bin/ffmpeg").is_file() {
            "/usr/bin/ffmpeg"
        } else {
            "ffmpeg"
        };
        #[cfg(not(target_os = "linux"))]
        let executable = "ffmpeg";
        let mut command = tokio::process::Command::new(executable);
        #[cfg(target_os = "linux")]
        if std::env::var_os("APPIMAGE").is_some() {
            command.env_remove("LD_LIBRARY_PATH").env_remove("LD_PRELOAD");
        }
        let stderr_path = dir.path().join("ffmpeg.stderr");
        let stderr_file = std::fs::File::create(&stderr_path)?;
        command
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::from(stderr_file));
        tracing::info!("DLNA: preparing MP3 with system FFmpeg");
        for key in
            ["http_proxy", "HTTP_PROXY", "https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]
        {
            command.env_remove(key);
        }
        command.env("NO_PROXY", "127.0.0.1").env("no_proxy", "127.0.0.1");
        command
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-protocol_whitelist",
                protocols,
                "-i",
            ])
            .arg(input)
            .args([
                "-map",
                "0:a:0",
                "-vn",
                "-sn",
                "-dn",
                "-map_metadata",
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
                "-fs",
                "134217728",
                "-f",
                "mp3",
            ])
            .arg(&path);
        let mut child =
            command.spawn().map_err(|e| anyhow::anyhow!("Could not start system ffmpeg: {e}"))?;
        let status = tokio::time::timeout(Duration::from_secs(180), async {
            loop {
                if self.generation.load(Ordering::SeqCst) != gen {
                    anyhow::bail!("Playback superseded");
                }
                if let Some(status) = child.try_wait()? {
                    return Ok::<_, anyhow::Error>(status);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await??;
        if !status.success() {
            // Read a bounded error prefix; do not emit raw FFmpeg output containing filenames or URLs.
            use std::io::Read;
            let mut diagnostic = String::new();
            if let Ok(file) = std::fs::File::open(&stderr_path) {
                let _ = file.take(8192).read_to_string(&mut diagnostic);
            }
            let reason = if diagnostic.contains("error while loading shared libraries")
                || diagnostic.contains("symbol lookup error")
            {
                "system FFmpeg library loading failed"
            } else if diagnostic.contains("not on whitelist") {
                "input protocol is not supported"
            } else if diagnostic.contains("403 Forbidden")
                || diagnostic.contains("401 Unauthorized")
            {
                "audio source rejected the request"
            } else if diagnostic.contains("Invalid data") {
                "audio source returned invalid data"
            } else {
                "audio conversion failed"
            };
            anyhow::bail!("FFmpeg: {reason} ({status})");
        }
        let size = std::fs::metadata(&path)?.len();
        anyhow::ensure!(size > 0 && size < MAX_MP3, "Converted MP3 is empty or too large");
        // CBR MP3 without tags or Xing headers: duration is byte count / 192 kbit/s.
        tracing::info!(bytes = size, "DLNA: MP3 prepared");
        Ok((dir, size as f64 / 24_000.0))
    }

    pub(super) async fn dlna_start_current(
        self: &Arc<Self>,
        gen: u64,
        item: &mut SongItem,
        data: &PlaybackData,
        seek: Option<f64>,
    ) -> bool {
        let result = self.dlna_load(gen, data, seek).await;
        let (position, duration) = match result {
            Ok(value) => value,
            Err(error) => {
                if self.generation.load(Ordering::SeqCst) == gen {
                    if let Some(position) = seek {
                        *self.pending_seek.lock().unwrap() =
                            Some((item.video_id.clone(), position));
                    }
                    self.dlna_play_state(false);
                    self.emit_error(&item.video_id, &format!("DLNA: {error}"));
                }
                return false;
            }
        };
        if self.generation.load(Ordering::SeqCst) != gen {
            return false;
        }
        backfill_metadata(
            item,
            data.duration.as_deref(),
            data.artists.as_deref(),
            data.is_video,
            data.is_episode,
        );
        // This output is audio only; don't attach a video surface or start karaoke jobs.
        item.is_video = false;
        {
            let mut q = self.queue.lock().await;
            if self.generation.load(Ordering::SeqCst) != gen {
                return false;
            }
            q.forget_lookahead();
            q.current_client = Some(data.stream_client.clone());
            q.current_loudness_db = None;
            q.current_is_karaoke = false;
            q.current_karaoke_model = None;
            q.karaoke_cur = None;
            q.karaoke_next = None;
            q.karaoke_next2 = None;
            q.playback_ping = data.playback_ping.clone();
            q.live = false;
            q.duration = duration;
            let cur = q.current;
            if let Some(qi) = q.items.get_mut(cur) {
                if qi.video_id == item.video_id {
                    backfill_metadata(
                        qi,
                        data.duration.as_deref(),
                        data.artists.as_deref(),
                        data.is_video,
                        data.is_episode,
                    );
                }
            }
            self.new_play(&mut q);
        }
        self.latest_position.store(position.to_bits(), Ordering::SeqCst);
        self.emit_now_playing(item, &data.stream_client, false);
        self.on_duration(duration).await;
        self.emit_own("duration", serde_json::json!({"duration": duration}));
        self.emit_own("position", serde_json::json!({"position": position}));
        self.dlna_play_state(true);
        self.lt_broadcast_current_track((position * 1000.0) as i64, true).await;
        self.refresh_from_next(&item.video_id, gen);
        self.emit_queue().await;
        self.persist_queue().await;
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            me.extend_queue_radio(gen).await;
            me.top_up_suggestions().await;
        });
        true
    }

    // Wait for the loaded URI to settle before Play. Retry only an explicit transition
    // rejection, never an accepted Play or a network timeout with an unknown outcome.
    async fn dlna_play_loaded(
        &self,
        renderer: &Renderer,
        uri: &str,
        gen: u64,
    ) -> anyhow::Result<()> {
        for attempt in 0..2 {
            let already_playing = tokio::time::timeout(Duration::from_secs(4), async {
                let mut readiness = StartupReadiness::default();
                loop {
                    tokio::time::sleep(Duration::from_millis(350)).await;
                    anyhow::ensure!(self.dlna_wants_playback(gen), "Playback superseded");
                    let state = renderer.state().await?;
                    let current_uri = renderer.current_uri().await?;
                    tracing::debug!(
                        generation = gen,
                        %state,
                        owns_uri = current_uri == uri,
                        "DLNA: startup readiness sample"
                    );
                    if let Some(playing) = readiness.observe(&state, &current_uri, uri) {
                        return Ok::<_, anyhow::Error>(playing);
                    }
                }
            })
            .await
            .map_err(|_| anyhow::anyhow!("Speaker did not become ready for the loaded track"))??;
            anyhow::ensure!(self.dlna_wants_playback(gen), "Playback superseded");
            if already_playing {
                tracing::info!(
                    generation = gen,
                    "DLNA: renderer already playing loaded URI; skipping Play"
                );
                return Ok(());
            }

            // Close the race between the last readiness sample and the Play write:
            // a renderer may begin playback automatically during that interval.
            let (state, current_uri) = transport_snapshot(renderer).await?;
            anyhow::ensure!(
                current_uri == uri,
                "Speaker changed track before startup; refusing a stale Play command"
            );
            anyhow::ensure!(self.dlna_wants_playback(gen), "Playback superseded");
            if startup_already_playing(&state, &current_uri, uri) {
                tracing::info!(
                    generation = gen,
                    "DLNA: renderer started during final readiness check; skipping Play"
                );
                return Ok(());
            }
            anyhow::ensure!(
                idle_transport(&state) || state == "PAUSED_PLAYBACK",
                "Speaker left the ready state before Play"
            );
            tracing::info!(generation = gen, attempt = attempt + 1, "DLNA: sending Play");
            match renderer.play().await {
                Ok(()) => return Ok(()),
                Err(error) => {
                    // A SOAP response can be lost even though the renderer started.
                    // Confirm ownership and playback before retrying or tearing down the relay.
                    if self.dlna_wants_playback(gen)
                        && transport_snapshot(renderer).await.is_ok_and(|(state, current_uri)| {
                            startup_already_playing(&state, &current_uri, uri)
                        })
                    {
                        tracing::info!(generation = gen, "DLNA: Play confirmed by readback");
                        return Ok(());
                    }
                    if attempt != 0 || !transport_701("Play", &error.to_string()) {
                        return Err(error);
                    }
                    tracing::debug!(
                        generation = gen,
                        "DLNA: waiting after Play transition rejection"
                    );
                }
            }
        }
        unreachable!("second Play attempt always returns")
    }

    async fn dlna_load(
        &self,
        gen: u64,
        data: &PlaybackData,
        seek: Option<f64>,
    ) -> anyhow::Result<(f64, f64)> {
        let prepared = self.dlna.prepared.lock().await.take();
        let (dir, duration) = match prepared {
            Some(p) if p.generation.checked_add(1) == Some(gen) && p.video_id == data.video_id => {
                tracing::info!("DLNA: using prepared next-track MP3");
                (p.directory, p.duration)
            }
            _ => self.prepare_mp3(data, gen).await?,
        };
        anyhow::ensure!(self.generation.load(Ordering::SeqCst) == gen, "Playback superseded");
        let mut session = self.dlna.session.lock().await;
        let selected =
            session.renderer.clone().ok_or_else(|| anyhow::anyhow!("No speaker selected"))?;
        let candidate = self
            .dlna
            .devices
            .lock()
            .await
            .iter()
            .find(|device| device.udn == selected.udn)
            .cloned()
            .unwrap_or(selected);
        // Group/ungroup may replace the service URLs. Check the actual description just before
        // playback and refuse to send commands if that endpoint now belongs to another device.
        let renderer =
            limusic_dlna::renderer_at(candidate.description_url()).await.map_err(|error| {
                anyhow::anyhow!(
                    "Speaker {} ({}) is unavailable: {error}",
                    candidate.name,
                    candidate.address
                )
            })?;
        anyhow::ensure!(
            renderer.udn == candidate.udn,
            "Speaker identity changed; refresh devices and select the group again"
        );
        anyhow::ensure!(self.generation.load(Ordering::SeqCst) == gen, "Playback superseded");
        if self.dlna.retried_generation.load(Ordering::SeqCst) == gen {
            let status = renderer.state().await?;
            anyhow::ensure!(
                matches!(status.as_str(), "STOPPED" | "NO_MEDIA_PRESENT"),
                "Speaker is busy; automatic retry cancelled"
            );
        }
        anyhow::ensure!(self.dlna_wants_playback(gen), "Playback superseded");
        session.renderer = Some(renderer.clone());
        let _ = self.app.emit("dlna-output", Some(renderer.clone()));
        let relay_port = port("LIMUSIC_DLNA_RELAY_PORT", 8765).map_err(|e| anyhow::anyhow!(e))?;
        let relay =
            Mp3Relay::start(&dir.path().join("track.mp3"), renderer.address, relay_port).await?;
        // Relay owns bounded in-memory bytes; the private temporary directory can be removed now.
        drop(dir);
        // Use the previously hardware-tested empty metadata first. On an explicit UPnP
        // rejection try standard DIDL-Lite once, not on a network timeout.
        tracing::info!(speaker = %renderer.name, generation = gen, "DLNA: loading relay");
        if let Err(error) = renderer.load(relay.url()).await {
            if !error.to_string().contains("HTTP 500") {
                // A lost response can hide an accepted URI. Continue only on
                // positive readback, never repeat an ambiguous transport write.
                if !transport_snapshot(&renderer).await.is_ok_and(|(_, uri)| uri == relay.url()) {
                    relay.shutdown().await;
                    return Err(error);
                }
                tracing::info!(generation = gen, "DLNA: URI load confirmed by readback");
            } else {
                if !self.dlna_wants_playback(gen) {
                    relay.shutdown().await;
                    anyhow::bail!("Playback superseded");
                }
                if let Err(error) = renderer.load_mp3(relay.url()).await {
                    relay.shutdown().await;
                    return Err(error);
                }
            }
        }
        if self.generation.load(Ordering::SeqCst) != gen {
            if renderer.current_uri().await.ok().as_deref() == Some(relay.url()) {
                let _ = renderer.stop().await;
            }
            relay.shutdown().await;
            anyhow::bail!("Playback superseded");
        }
        let play_result = self.dlna_play_loaded(&renderer, relay.url(), gen).await;
        if let Err(error) = play_result {
            // Some renderers accept the URI without metadata but reject Play (716).
            // Retry only for that explicit resource rejection and only while we own the URI.
            let retry = error.to_string().contains("716")
                && self.generation.load(Ordering::SeqCst) == gen
                && renderer.current_uri().await.ok().as_deref() == Some(relay.url());
            let result = if retry {
                match renderer.load_mp3(relay.url()).await {
                    Ok(()) if self.dlna_wants_playback(gen) => {
                        self.dlna_play_loaded(&renderer, relay.url(), gen).await
                    }
                    Ok(()) => Err(anyhow::anyhow!("Playback superseded")),
                    Err(error) => Err(error),
                }
            } else {
                Err(error)
            };
            if let Err(error) = result {
                if renderer.current_uri().await.ok().as_deref() == Some(relay.url()) {
                    let _ = renderer.stop().await;
                }
                relay.shutdown().await;
                return Err(error);
            }
        }
        tracing::info!(speaker = %renderer.name, generation = gen, "DLNA: Play accepted");
        let mut position = 0.0;
        if let Some(offset) = seek.filter(|p| p.is_finite() && *p >= 1.0 && *p < duration) {
            // Play acceptance does not mean the renderer can seek yet. Give the group time to
            // initialize, and retry only a startup-specific 701. Bound the total wait, including
            // network requests, so a failed seek never prevents ordinary playback indefinitely.
            let resume = tokio::time::timeout(Duration::from_secs(8), async {
                loop {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    anyhow::ensure!(self.generation.load(Ordering::SeqCst) == gen, "Playback superseded");
                    let state = renderer.state().await?;
                    let uri = renderer.current_uri().await?;
                    if !uri.is_empty() && uri != relay.url() {
                        return Ok::<_, anyhow::Error>(false);
                    }
                    if state != "PLAYING" || uri != relay.url() { continue; }
                    anyhow::ensure!(self.generation.load(Ordering::SeqCst) == gen, "Playback superseded");
                    match renderer.seek(offset as u64).await {
                        Ok(()) => return Ok(true),
                        Err(error) if startup_seek_retryable(&error.to_string()) => {
                            tracing::debug!(speaker = %renderer.name, "DLNA: waiting for startup seek");
                        }
                        Err(error) => return Err(error),
                    }
                }
            }).await;
            if self.generation.load(Ordering::SeqCst) == gen {
                match resume {
                    Ok(Ok(true)) => {
                        position = offset.floor();
                        tracing::info!(position, "DLNA: resumed at previous position");
                    }
                    Ok(Ok(false)) => {
                        relay.shutdown().await;
                        anyhow::bail!("Another controller changed the speaker's stream");
                    }
                    Ok(Err(error)) => self.emit_notice(&format!(
                        "Speaker could not resume at the previous position: {error}"
                    )),
                    Err(_) => self.emit_notice("Speaker is not ready to seek; playback continues"),
                }
                // Failed resume is nonfatal. Report the actual playhead, not the requested offset.
                if position == 0.0 {
                    if let Ok(Ok(actual)) =
                        tokio::time::timeout(Duration::from_secs(1), renderer.position()).await
                    {
                        position = seconds(&actual).filter(|p| *p <= duration).unwrap_or(0.0);
                    }
                }
            }
        }
        session.track = Some(Track {
            relay,
            generation: gen,
            duration,
            renderer_duration: None,
            position,
            playing: true,
            seen_playing: false,
            failures: 0,
            stopped_samples: 0,
            paused_samples: 0,
            foreign_samples: 0,
            recovery_attempted: false,
            connection_lost: false,
            reconnect_attempts: 0,
            reconnect_at: std::time::Instant::now(),
            started: std::time::Instant::now(),
        });
        if self.generation.load(Ordering::SeqCst) != gen {
            let _ = session.stop_owned().await;
            anyhow::bail!("Playback superseded");
        }
        Ok((position, duration))
    }

    pub(crate) async fn dlna_toggle(self: &Arc<Self>) {
        self.dlna.poll_interrupt.notify_waiters();
        if let Some(result) = self.native_control("toggle", None).await {
            if let Err(e) = result {
                self.emit_notice(&e);
            }
            return;
        }
        if self.current_loading() {
            self.generation.fetch_add(1, Ordering::SeqCst);
            let _ = self.dlna_before_load(self.generation.load(Ordering::SeqCst)).await;
            return;
        }
        let mut session = self.dlna.session.lock().await;
        let Some(renderer) = session.renderer.clone() else { return };
        let Some(track) = session.track.as_mut() else {
            drop(session);
            let (index, exists) = {
                let q = self.queue.lock().await;
                (q.current, !q.items.is_empty())
            };
            if exists {
                self.play_index(index).await;
            }
            return;
        };
        let playing = !track.playing;
        if !playing {
            self.dlna.paused_generation.store(track.generation, Ordering::SeqCst);
        }
        if renderer.current_uri().await.ok().as_deref() != Some(track.relay.url()) {
            self.emit_notice("The speaker is no longer playing Limusic's stream; select it again.");
            return;
        }
        let result = if playing { renderer.play().await } else { renderer.pause().await };
        if let Err(error) = result {
            self.emit_notice(&format!("DLNA: {error}"));
            return;
        }
        track.playing = playing;
        if playing {
            let _ = self.dlna.paused_generation.compare_exchange(
                track.generation,
                u64::MAX,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
        drop(session);
        self.dlna_play_state(playing);
        self.lt_on_play_state(playing).await;
    }

    pub(crate) async fn pause_output(&self) {
        self.dlna.poll_interrupt.notify_waiters();
        if let Some(result) = self.native_control("pause", None).await {
            if let Err(e) = result {
                self.emit_notice(&e);
            }
            return;
        }
        if !self.dlna_active() {
            let _ = self.player.pause();
            return;
        }
        let gen = self.generation.load(Ordering::SeqCst);
        self.dlna.paused_generation.store(gen, Ordering::SeqCst);
        if self.current_loading() {
            let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
            self.dlna_before_load(gen).await;
            return;
        }
        let mut session = self.dlna.session.lock().await;
        let Some(renderer) = session.renderer.clone() else { return };
        if let Some(track) = session.track.as_mut() {
            if track.playing {
                if renderer.current_uri().await.ok().as_deref() != Some(track.relay.url()) {
                    self.emit_notice("The speaker is no longer playing Limusic's stream.");
                    return;
                }
                if let Err(error) = renderer.pause().await {
                    self.emit_notice(&format!("DLNA: {error}"));
                    return;
                }
                track.playing = false;
            }
        }
        drop(session);
        self.dlna_play_state(false);
        self.lt_on_play_state(false).await;
    }

    pub(crate) async fn dlna_seek(&self, position: f64) -> Result<(), String> {
        self.dlna.poll_interrupt.notify_waiters();
        if !position.is_finite() {
            return Err("Invalid seek position".into());
        }
        if let Some(result) = self.native_control("seek", Some(position.max(0.0) as u32)).await {
            return result;
        }
        if self.current_loading() {
            return Err("Wait for the speaker to load the track".into());
        }
        let mut session = self.dlna.session.lock().await;
        let renderer = session.renderer.clone().ok_or("No speaker selected")?;
        let position = position.max(0.0);
        if let Some(track) = session.track.as_mut() {
            let position = position.min((track.duration - 1.0).max(0.0)).floor();
            if renderer.current_uri().await.ok().as_deref() != Some(track.relay.url()) {
                return Err("The speaker is no longer playing Limusic's stream".into());
            }
            renderer.seek(position as u64).await.map_err(|e| e.to_string())?;
            track.position = position;
            self.record_position(position);
            self.emit_own("position", serde_json::json!({"position": position}));
            self.link.publish(Playback::at(PlaybackKind::Seek, (position * 1000.0) as i64));
        } else if let Some(item) = self.current_item().await {
            *self.pending_seek.lock().unwrap() = Some((item.video_id, position));
            self.latest_position.store(position.to_bits(), Ordering::SeqCst);
        }
        Ok(())
    }

    pub(crate) fn spawn_dlna_monitor(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Some(state) = me.upgrade() else { break };
                if state.native_active() {
                    state.poll_native().await;
                } else if state.dlna_active() {
                    state.dlna_poll().await;
                    // Three SOAP requests per sample can burden older renderer
                    // firmware. Retain native polling and space relay polls out.
                    drop(state);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        });
    }

    // The existing relay is still valid. Recheck the transport just before
    // issuing a single Play; don't reload the URI, reconvert, or create a new play.
    async fn dlna_recover_stopped(&self, renderer: &Renderer, track: &mut Track, previous: f64) {
        let gen = track.generation;
        let interrupt = self.dlna.poll_interrupt.notified();
        let Some(Ok((state, uri))) =
            interruptible_poll(interrupt, transport_snapshot(renderer)).await
        else {
            return;
        };
        if !self.dlna_wants_playback(gen) || !idle_transport(&state) || uri != track.relay.url() {
            return;
        }
        track.recovery_attempted = true;
        track.stopped_samples = 0;
        track.paused_samples = 0;
        track.started = std::time::Instant::now();
        track.seen_playing = false;
        tracing::info!(generation = gen, position = previous, "DLNA: recovering confirmed stop");
        self.emit_notice("DLNA speaker stopped unexpectedly; attempting to resume");
        let interrupt = self.dlna.poll_interrupt.notified();
        let result = renderer.play().await;
        track.started = std::time::Instant::now();
        if let Err(error) = result {
            // The write may have succeeded despite a lost response. Keep the
            // relay until subsequent observations establish what happened.
            tracing::warn!(generation = gen, %error, "DLNA: recovery Play response failed");
            return;
        }
        // Some renderers resume in place, others restart from zero. Seek only
        // after positive readback, and only when the playhead actually reset.
        let ready = interruptible_poll(interrupt, async {
            tokio::time::timeout(Duration::from_secs(4), async {
                loop {
                    tokio::time::sleep(Duration::from_millis(350)).await;
                    if !self.dlna_wants_playback(gen) {
                        return None;
                    }
                    let (state, uri) = transport_snapshot(renderer).await.ok()?;
                    if !uri.is_empty() && uri != track.relay.url() {
                        return None;
                    }
                    if startup_already_playing(&state, &uri, track.relay.url()) {
                        let actual = renderer.position().await.ok().as_deref().and_then(seconds);
                        let offset = recovery_seek_offset(previous, actual, track.duration)?;
                        // Check ownership again before writing; never seek another stream.
                        return transport_snapshot(renderer)
                            .await
                            .is_ok_and(|(state, uri)| {
                                startup_already_playing(&state, &uri, track.relay.url())
                            })
                            .then_some(offset);
                    }
                }
            })
            .await
            .ok()
            .flatten()
        })
        .await
        .flatten();
        if let Some(offset) = ready.filter(|_| self.dlna_wants_playback(gen)) {
            if let Err(error) = renderer.seek(offset).await {
                tracing::warn!(generation = gen, %error, "DLNA: recovery seek failed");
            }
        }
        // The regular monitor confirms the actual position and playback state.
    }

    // A renderer reboot may forget our AVTransport URI while its private relay
    // remains live. Revalidate the exact speaker before restoring that URI; never
    // replace an external stream or replay after a user pause/output switch.
    async fn dlna_reconnect_if_due(&self, session: &mut Session) {
        let Some(renderer) = session.renderer.clone() else { return };
        let Some(track) = session.track.as_mut() else { return };
        let gen = track.generation;
        if !track.connection_lost || !track.playing || !self.dlna_wants_playback(gen) {
            return;
        }
        let now = std::time::Instant::now();
        if now < track.reconnect_at {
            return;
        }
        track.reconnect_attempts = track.reconnect_attempts.saturating_add(1);
        track.reconnect_at = now + reconnect_delay(track.reconnect_attempts);

        // These are read-only probes and may be interrupted by user commands.
        let interrupt = self.dlna.poll_interrupt.notified();
        let refreshed = interruptible_poll(interrupt, async {
            tokio::time::timeout(
                Duration::from_secs(3),
                limusic_dlna::renderer_at(renderer.description_url()),
            )
            .await
            .ok()
            .and_then(Result::ok)
        })
        .await
        .flatten();
        let Some(refreshed) = refreshed else { return };
        if refreshed.udn != renderer.udn || refreshed.address != renderer.address {
            // The old relay accepts HTTP only from the original speaker IP.
            // A different identity or IP requires an explicit new output selection.
            tracing::warn!(speaker = %renderer.name, "DLNA: renderer identity or address changed during reconnect");
            return;
        }

        let interrupt = self.dlna.poll_interrupt.notified();
        let Some(Ok((status, uri))) =
            interruptible_poll(interrupt, transport_snapshot(&refreshed)).await
        else {
            return;
        };
        let action = reconnect_action(&status, &uri, track.relay.url());
        if action == ReconnectAction::Wait {
            return;
        }
        if action == ReconnectAction::Yield {
            // The speaker was externally paused or taken over. Let the normal
            // monitor observe it without writing or stealing its session.
            track.connection_lost = false;
            track.reconnect_attempts = 0;
            session.renderer = Some(refreshed);
            return;
        }
        if action == ReconnectAction::AlreadyPlaying {
            track.connection_lost = false;
            track.failures = 0;
            track.reconnect_attempts = 0;
            session.renderer = Some(refreshed.clone());
            let _ = self.app.emit("dlna-output", Some(refreshed));
            tracing::info!(
                generation = gen,
                "DLNA: speaker reconnected with our relay still playing"
            );
            return;
        }

        if !self.dlna_wants_playback(gen) {
            return;
        }
        if action == ReconnectAction::Reload {
            tracing::info!(generation = gen, "DLNA: restoring relay URI after renderer disconnect");
            if let Err(error) = refreshed.load(track.relay.url()).await {
                let accepted = transport_snapshot(&refreshed)
                    .await
                    .is_ok_and(|(_, uri)| uri == track.relay.url());
                if !accepted {
                    if !error.to_string().contains("HTTP 500") || !self.dlna_wants_playback(gen) {
                        tracing::warn!(generation = gen, %error, "DLNA: reconnect load failed");
                        return;
                    }
                    if let Err(error) = refreshed.load_mp3(track.relay.url()).await {
                        if !transport_snapshot(&refreshed)
                            .await
                            .is_ok_and(|(_, uri)| uri == track.relay.url())
                        {
                            tracing::warn!(generation = gen, %error, "DLNA: reconnect metadata load failed");
                            return;
                        }
                    }
                }
            }
            // Never send Play on an ambiguous/foreign URI, even when Load returned OK.
            if !transport_snapshot(&refreshed).await.is_ok_and(|(_, uri)| uri == track.relay.url())
            {
                return;
            }
        }
        if !self.dlna_wants_playback(gen) {
            return;
        }
        if let Err(error) = self.dlna_play_loaded(&refreshed, track.relay.url(), gen).await {
            tracing::warn!(generation = gen, %error, "DLNA: reconnect Play not confirmed");
            return;
        }

        // Rebooted renderers often restart the same track at zero. Restore the
        // prior playhead only after confirming that our URI is actually playing.
        let previous = track.position;
        if previous >= 1.0 && previous < track.duration {
            let resume = tokio::time::timeout(Duration::from_secs(6), async {
                loop {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    if !self.dlna_wants_playback(gen) {
                        return None;
                    }
                    let (status, uri) = transport_snapshot(&refreshed).await.ok()?;
                    if !uri.is_empty() && uri != track.relay.url() {
                        return None;
                    }
                    if !startup_already_playing(&status, &uri, track.relay.url()) {
                        continue;
                    }
                    let actual = refreshed.position().await.ok().as_deref().and_then(seconds);
                    let offset = recovery_seek_offset(previous, actual, track.duration)?;
                    if !self.dlna_wants_playback(gen) {
                        return None;
                    }
                    match refreshed.seek(offset).await {
                        Ok(()) => return Some(offset),
                        Err(error) if startup_seek_retryable(&error.to_string()) => continue,
                        Err(error) => {
                            tracing::warn!(generation = gen, %error, "DLNA: reconnect seek failed");
                            return None;
                        }
                    }
                }
            })
            .await;
            if let Ok(Some(offset)) = resume {
                track.position = offset as f64;
                self.emit_own("position", serde_json::json!({"position": track.position}));
            }
        }

        if !self.dlna_wants_playback(gen) {
            return;
        }
        track.connection_lost = false;
        track.reconnect_attempts = 0;
        track.failures = 0;
        track.recovery_attempted = false;
        track.stopped_samples = 0;
        track.paused_samples = 0;
        track.foreign_samples = 0;
        track.seen_playing = false;
        track.started = std::time::Instant::now();
        session.renderer = Some(refreshed.clone());
        let _ = self.app.emit("dlna-output", Some(refreshed));
        self.emit_notice("DLNA speaker reconnected; restarting playback");
        tracing::info!(generation = gen, "DLNA: recovered playback after disconnect");
    }

    async fn dlna_poll(self: &Arc<Self>) {
        let interrupt = self.dlna.poll_interrupt.notified();
        if self.current_loading() {
            return;
        }
        let Ok(mut session) = self.dlna.session.try_lock() else { return };
        let Some(renderer) = session.renderer.clone() else { return };
        let Some(track) = session.track.as_mut() else { return };
        let gen = track.generation;
        if self.generation.load(Ordering::SeqCst) != gen {
            return;
        }
        // Give the renderer time to initialize before background SOAP traffic or recovery.
        if startup_quiet(track.started.elapsed()) {
            return;
        }
        // Keep background reads from holding up interactive commands for several seconds.
        // A missing sample is not evidence that playback stopped.
        let poll = async {
            let (status, uri) = transport_snapshot(&renderer).await?;
            let (pos, duration) =
                tokio::time::timeout(Duration::from_millis(700), renderer.position_and_duration())
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
            Ok::<_, anyhow::Error>((
                status,
                pos.as_deref().and_then(seconds),
                duration.as_deref().and_then(seconds).filter(|duration| *duration > 0.0),
                uri,
            ))
        };
        let Some(result) = interruptible_poll(interrupt, poll).await else { return };
        if self.generation.load(Ordering::SeqCst) != gen {
            return;
        }
        let (status, pos, duration, uri) = match result {
            Ok(result) => {
                track.failures = 0;
                result
            }
            Err(error) => {
                tracing::warn!(speaker = %renderer.name, address = %renderer.address, %error, "DLNA status request failed");
                track.failures = track.failures.saturating_add(1);
                track.stopped_samples = 0;
                track.paused_samples = 0;
                track.foreign_samples = 0;
                // A failed SOAP sample is not proof of silence. Preserve the relay,
                // but after three consecutive failures also try to recover a rebooted
                // renderer using its verified identity and the existing audio bytes.
                if track.failures == 3 && track.playing && self.dlna_wants_playback(gen) {
                    track.connection_lost = true;
                    self.emit_notice("DLNA speaker disconnected; attempting to reconnect");
                }
                if track.connection_lost {
                    self.dlna_reconnect_if_due(&mut session).await;
                }
                return;
            }
        };
        if track.connection_lost {
            if status == "PLAYING" && uri == track.relay.url() {
                track.connection_lost = false;
                track.reconnect_attempts = 0;
                self.emit_notice("DLNA speaker connection restored");
            } else if (!uri.is_empty() && uri != track.relay.url())
                || (status == "PAUSED_PLAYBACK" && uri == track.relay.url())
            {
                // Do not recover a stream that another controller changed.
                track.connection_lost = false;
                track.reconnect_attempts = 0;
            } else {
                // A successful status after a reboot can be STOPPED with no URI.
                // Do not discard the relay before giving reconnection a chance.
                self.dlna_reconnect_if_due(&mut session).await;
                return;
            }
        }
        let stopped = matches!(status.as_str(), "STOPPED" | "NO_MEDIA_PRESENT");
        let foreign = !uri.is_empty() && uri != track.relay.url();
        if confirmed(&mut track.foreign_samples, foreign) {
            // Another controller took over this speaker. Do not send it Stop.
            if let Some(track) = session.track.take() {
                track.relay.shutdown().await;
            }
            drop(session);
            self.dlna_play_state(false);
            return;
        }
        if foreign {
            // A transient group transition must not dispose of a live relay.
            track.stopped_samples = 0;
            track.paused_samples = 0;
            return;
        }
        let stopped_confirmed = confirmed(&mut track.stopped_samples, stopped);
        let unexpected_pause = status == "PAUSED_PLAYBACK"
            && self.dlna_wants_playback(gen)
            && uri == track.relay.url();
        let pause_confirmed = confirmed(&mut track.paused_samples, unexpected_pause);
        if stopped || unexpected_pause {
            let previous = track.position.max(pos.unwrap_or(0.0));
            let duration =
                track.duration.min(track.renderer_duration.or(duration).unwrap_or(track.duration));
            let finished = ended(
                stopped && track.seen_playing && self.dlna_wants_playback(gen),
                previous,
                duration,
            );
            if !interruption_confirmed(
                track.started.elapsed(),
                if stopped { stopped_confirmed } else { pause_confirmed },
                finished,
            ) {
                return;
            }
            // EOF advances normally. Only a settled, positively owned stop can
            // recover, and only once on this relay. Never recover an external pause.
            if !finished
                && recoverable_stop(
                    &status,
                    uri == track.relay.url(),
                    track.playing && self.dlna_wants_playback(gen),
                    track.recovery_attempted,
                    track.started.elapsed(),
                )
            {
                self.dlna_recover_stopped(&renderer, track, previous).await;
                return;
            }
            if !finished && track.playing {
                tracing::info!(
                    speaker = %renderer.name,
                    generation = gen,
                    %status,
                    position = previous,
                    "DLNA: confirmed interruption; automatic recovery unavailable or exhausted"
                );
            }
            if unexpected_pause {
                if track.playing {
                    track.playing = false;
                    self.dlna_play_state(false);
                    self.emit_notice("DLNA speaker paused; press Play to resume");
                }
                return;
            }
            if let Some(track) = session.track.take() {
                track.relay.shutdown().await;
            }
            drop(session);
            if self.generation.load(Ordering::SeqCst) != gen {
                return;
            }
            self.dlna_play_state(false);
            if finished {
                let (one, index) = {
                    let q = self.queue.lock().await;
                    (q.repeat == RepeatMode::One, q.current)
                };
                if !self.dlna_wants_playback(gen) {
                    return;
                }
                if one {
                    self.play_index_at(index, Some(0.0)).await;
                } else {
                    self.on_track_ended().await;
                }
            } else if let Some(item) = self.current_item().await {
                if self.generation.load(Ordering::SeqCst) == gen {
                    *self.pending_seek.lock().unwrap() = Some((item.video_id, previous));
                    if self.dlna_wants_playback(gen) {
                        self.emit_notice(
                            "DLNA speaker stopped before the end; press Play to retry",
                        );
                    }
                }
            }
            return;
        }
        if duration.is_some() {
            track.renderer_duration = duration;
        }
        let playing = status == "PLAYING";
        if playing {
            track.seen_playing = true;
        }
        // A transitional response can reset RelTime to zero even though the
        // preceding track is about to report EOF. Retain the last real playhead.
        let pos = pos.filter(|_| matches!(status.as_str(), "PLAYING" | "PAUSED_PLAYBACK"));
        if let Some(pos) = pos {
            track.position = pos;
            self.emit_own("position", serde_json::json!({"position": pos}));
        }
        let changed =
            matches!(status.as_str(), "PLAYING" | "PAUSED_PLAYBACK") && track.playing != playing;
        if changed {
            track.playing = playing;
        }
        drop(session);
        if self.generation.load(Ordering::SeqCst) != gen {
            return;
        }
        if changed {
            self.dlna_play_state(playing);
            self.lt_on_play_state(playing).await;
        }
        if let Some(pos) = pos {
            self.on_position(pos).await;
        }
    }

    pub(crate) async fn dlna_shutdown(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(old) = self.dlna.native_queue.lock().await.take() {
            self.lastfm.end_native(old.generation);
        }
        self.dlna.prepared.lock().await.take();
        let mut session = self.dlna.session.lock().await;
        #[cfg(target_os = "linux")]
        session.restore_system_volume().await;
        let _ = session.stop_owned().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_listen_clock_counts_only_observed_playback() {
        let mut clock = NativeListenClock::default();
        let start = std::time::Instant::now();
        let at = |s| start + Duration::from_secs(s);
        assert!(clock.observe(0, true, Some(120.0), at(0)));
        assert_eq!(clock.heard, 0.0);
        assert!(!clock.observe(0, true, Some(121.0), at(1)));
        assert_eq!(clock.heard, 1.0);
        clock.observe(0, true, Some(180.0), at(2)); // seek forward
        clock.observe(0, false, Some(180.0), at(3)); // pause
        clock.observe(0, true, Some(180.0), at(10)); // resume
        clock.observe(0, true, Some(181.0), at(11));
        assert_eq!(clock.heard, 2.0);
        clock.interrupt(); // unavailable or explicit seek
        clock.observe(0, true, Some(240.0), at(12));
        clock.observe(0, true, Some(250.0), at(22)); // long observation gap
        assert_eq!(clock.heard, 2.0);
        assert!(clock.observe(1, true, Some(0.0), at(23))); // different queue entry
        assert_eq!(clock.heard, 0.0);
        assert!(!clock.observe(2, false, Some(0.0), at(24))); // paused track change
        assert!(clock.observe(2, true, Some(0.0), at(25)));
        assert!(clock.observe(0, true, None, at(26))); // replay
        assert_eq!(clock.heard, 0.0);
    }

    #[test]
    fn remembered_output_requires_a_complete_identity() {
        assert_eq!(saved_output(None), None);
        assert_eq!(saved_output(Some("")), None);
        assert_eq!(saved_output(Some(r#"["uuid:a",""]"#)), None);
        assert_eq!(saved_output(Some(r#"["","http://192.168.1.2/desc"]"#)), None);
        assert_eq!(
            saved_output(Some(r#"["uuid:a","http://192.168.1.2/desc"]"#)),
            Some(("uuid:a".into(), "http://192.168.1.2/desc".into()))
        );
    }

    #[test]
    fn startup_skips_play_only_for_the_loaded_playing_uri() {
        let uri = "http://speaker-test/track.mp3";
        assert!(startup_already_playing("PLAYING", uri, uri));
        assert!(!startup_already_playing("STOPPED", uri, uri));
        assert!(!startup_already_playing("TRANSITIONING", uri, uri));
        assert!(!startup_already_playing("PLAYING", "", uri));
        assert!(!startup_already_playing("PLAYING", "other", uri));
        assert!(!startup_already_playing("PLAYING", "", ""));
    }

    #[test]
    fn startup_waits_for_the_owned_uri_and_ready_transport() {
        let uri = "http://speaker-test/track.mp3";
        assert_eq!(startup_ready("PLAYING", uri, uri), Some(true));
        assert_eq!(startup_ready("STOPPED", uri, uri), Some(false));
        assert_eq!(startup_ready("NO_MEDIA_PRESENT", uri, uri), Some(false));
        assert_eq!(startup_ready("PAUSED_PLAYBACK", uri, uri), Some(false));
        assert_eq!(startup_ready("TRANSITIONING", uri, uri), None);
        assert_eq!(startup_ready("PLAYING", "other", uri), None);
        assert_eq!(startup_ready("STOPPED", "other", uri), None);
        assert_eq!(startup_ready("STOPPED", "", uri), None);
        assert_eq!(startup_ready("STOPPED", "", ""), None);
    }

    #[test]
    fn startup_waits_for_stable_idle_and_detects_automatic_playback() {
        let uri = "http://speaker-test/track.mp3";
        let mut readiness = StartupReadiness::default();
        assert_eq!(readiness.observe("STOPPED", uri, uri), None);
        assert_eq!(readiness.observe("PLAYING", uri, uri), Some(true));

        assert_eq!(readiness.observe("STOPPED", uri, uri), None);
        assert_eq!(readiness.observe("TRANSITIONING", uri, uri), None);
        assert_eq!(readiness.observe("STOPPED", uri, uri), None);
        assert_eq!(readiness.observe("STOPPED", "old", uri), None);
        assert_eq!(readiness.observe("STOPPED", uri, uri), None);
        assert_eq!(readiness.observe("STOPPED", uri, uri), None);
        assert_eq!(readiness.observe("STOPPED", uri, uri), None);
        assert_eq!(readiness.observe("STOPPED", uri, uri), Some(false));

        let mut paused = StartupReadiness::default();
        assert_eq!(paused.observe("PAUSED_PLAYBACK", uri, uri), None);
        assert_eq!(paused.observe("PAUSED_PLAYBACK", uri, uri), None);
        assert_eq!(paused.observe("PAUSED_PLAYBACK", uri, uri), None);
        assert_eq!(paused.observe("PAUSED_PLAYBACK", uri, uri), Some(false));
    }

    #[test]
    fn transition_retry_is_specific_to_the_rejected_command() {
        assert!(transport_701(
            "Play",
            "Play: HTTP 500 Internal Server Error, 701 Transition not available"
        ));
        assert!(transport_701(
            "Stop",
            "Stop: HTTP 500 Internal Server Error, 701 Transition not available"
        ));
        assert!(!transport_701(
            "Play",
            "Stop: HTTP 500 Internal Server Error, 701 Transition not available"
        ));
        assert!(!transport_701(
            "Play",
            "Play: HTTP 500 Internal Server Error, 716 Resource not found"
        ));
        assert!(!transport_701("Play", "Play to speaker failed: timeout"));
        assert!(idle_transport("STOPPED"));
        assert!(idle_transport("NO_MEDIA_PRESENT"));
        assert!(!idle_transport("TRANSITIONING"));
        assert!(!idle_transport("PLAYING"));
    }

    #[tokio::test]
    async fn interactive_command_preempts_background_poll() {
        let notify = tokio::sync::Notify::new();
        let interrupt = notify.notified();
        notify.notify_waiters();
        assert_eq!(interruptible_poll(interrupt, std::future::ready(42)).await, None);
        let sample = interruptible_poll(notify.notified(), std::future::ready(42)).await;
        assert_eq!(sample, Some(42));
    }

    #[test]
    fn startup_polling_is_deferred_only_briefly() {
        assert!(startup_quiet(Duration::ZERO));
        assert!(startup_quiet(Duration::from_millis(2999)));
        assert!(!startup_quiet(Duration::from_secs(3)));
        assert!(!startup_quiet(Duration::from_secs(10)));
    }

    #[test]
    fn transient_startup_states_do_not_trigger_interruption_handling() {
        assert!(!interruption_confirmed(Duration::from_secs(3), true, false));
        assert!(!interruption_confirmed(Duration::from_secs(7), true, false));
        assert!(!interruption_confirmed(Duration::from_secs(30), false, false));
        assert!(interruption_confirmed(Duration::from_secs(8), true, false));
        // A short track can genuinely finish before the startup grace interval ends.
        assert!(interruption_confirmed(Duration::from_secs(4), true, true));
        assert!(!interruption_confirmed(Duration::from_secs(4), false, true));
    }

    #[tokio::test]
    async fn next_preparation_waits_for_previous_generation_and_rechecks_identity() {
        let output = Output::default();
        let generation = AtomicU64::new(1);
        let old = output.prime_turn(&generation, 1).await.unwrap();
        generation.store(2, Ordering::SeqCst);
        let next = output.prime_turn(&generation, 2);
        tokio::pin!(next);
        tokio::select! {
            biased;
            _ = &mut next => panic!("preparation must wait for the previous worker"),
            _ = std::future::ready(()) => {}
        }
        drop(old);
        let turn = next.await.unwrap();
        let stale = output.prime_turn(&generation, 2);
        tokio::pin!(stale);
        tokio::select! {
            biased;
            _ = &mut stale => panic!("preparation must wait for the previous worker"),
            _ = std::future::ready(()) => {}
        }
        generation.store(3, Ordering::SeqCst);
        drop(turn);
        assert!(stale.await.is_none());
        assert!(output.prime_turn(&generation, 2).await.is_none());
        assert!(output.prime_turn(&generation, 3).await.is_some());
    }

    #[test]
    fn automatic_retry_is_claimed_at_most_once_per_generation() {
        let output = Output::default();
        assert!(output.claim_retry(1));
        assert!(!output.claim_retry(1));
        assert!(output.claim_retry(2));
        assert!(!output.claim_retry(1));
        assert!(!output.claim_retry(2));
    }
    #[test]
    fn startup_seek_retries_only_upnp_701() {
        assert!(startup_seek_retryable(
            "Seek: HTTP 500 Internal Server Error, 701 Seek not allowed"
        ));
        assert!(!startup_seek_retryable(
            "Seek: HTTP 500 Internal Server Error, 710 Seek mode not supported"
        ));
        assert!(!startup_seek_retryable(
            "Play: HTTP 500 Internal Server Error, 701 Transition not available"
        ));
        assert!(!startup_seek_retryable(
            "Seek to 192.168.42.132:49152 failed: error sending request"
        ));
    }

    #[test]
    fn discovery_reuses_only_recent_completed_snapshots() {
        let now = std::time::Instant::now();
        let scan = Some((now, Discovery::default()));
        assert!(Output::recent_discovery(&None, now).is_none());
        assert!(Output::recent_discovery(&scan, now).is_some());
        assert!(Output::recent_discovery(&scan, now + Duration::from_secs(4)).is_some());
        assert!(Output::recent_discovery(&scan, now + Duration::from_secs(5)).is_none());
    }

    #[test]
    fn reconnect_only_replays_idle_owned_or_empty_transport() {
        let own = "http://192.168.1.1:8765/private/test.mp3";
        assert_eq!(reconnect_action("PLAYING", own, own), ReconnectAction::AlreadyPlaying);
        assert_eq!(reconnect_action("STOPPED", own, own), ReconnectAction::PlayOwned);
        assert_eq!(reconnect_action("NO_MEDIA_PRESENT", "", own), ReconnectAction::Reload);
        assert_eq!(reconnect_action("STOPPED", "", own), ReconnectAction::Reload);
        assert_eq!(reconnect_action("PAUSED_PLAYBACK", own, own), ReconnectAction::Yield);
        assert_eq!(reconnect_action("PLAYING", "http://other/track", own), ReconnectAction::Yield);
        assert_eq!(reconnect_action("TRANSITIONING", "", own), ReconnectAction::Wait);
        assert_eq!(reconnect_action("PLAYING", "", own), ReconnectAction::Wait);
    }

    #[test]
    fn reconnect_retries_back_off_without_overflowing() {
        assert_eq!(reconnect_delay(1), Duration::from_secs(2));
        assert_eq!(reconnect_delay(2), Duration::from_secs(4));
        assert_eq!(reconnect_delay(3), Duration::from_secs(8));
        assert_eq!(reconnect_delay(4), Duration::from_secs(16));
        assert_eq!(reconnect_delay(5), Duration::from_secs(30));
        assert_eq!(reconnect_delay(u8::MAX), Duration::from_secs(30));
    }

    #[test]
    fn recovery_requires_a_settled_owned_stop_and_is_bounded() {
        let ready = Duration::from_secs(8);
        assert!(recoverable_stop("STOPPED", true, true, false, ready));
        assert!(recoverable_stop("NO_MEDIA_PRESENT", true, true, false, ready));
        assert!(!recoverable_stop("STOPPED", false, true, false, ready));
        assert!(!recoverable_stop("STOPPED", true, false, false, ready));
        assert!(!recoverable_stop("STOPPED", true, true, true, ready));
        assert!(!recoverable_stop("STOPPED", true, true, false, Duration::from_secs(7)));
        assert!(!recoverable_stop("PAUSED_PLAYBACK", true, true, false, ready));
        assert!(!recoverable_stop("TRANSITIONING", true, true, false, ready));
        assert!(!recoverable_stop("PLAYING", true, true, false, ready));
    }

    #[test]
    fn recovery_seeks_only_when_the_renderer_playhead_reset() {
        assert_eq!(recovery_seek_offset(40.0, Some(0.0), 100.0), Some(40));
        assert_eq!(recovery_seek_offset(40.0, Some(39.0), 100.0), None);
        assert_eq!(recovery_seek_offset(40.0, Some(42.0), 100.0), None);
        assert_eq!(recovery_seek_offset(40.0, None, 100.0), None);
        assert_eq!(recovery_seek_offset(100.0, Some(0.0), 100.0), None);
    }

    #[test]
    fn renderer_times_and_end_of_track() {
        assert_eq!(seconds("01:02:03.5"), Some(3723.5));
        assert_eq!(seconds("NOT_IMPLEMENTED"), None);
        assert_eq!(seconds("00:00:NaN"), None);
        assert_eq!(seconds("00:60:00"), None);
        assert!(ended(true, 98.0, 100.0));
        assert!(!ended(true, 20.0, 100.0));
        assert!(!ended(false, 99.0, 100.0));
        assert!(ended(true, 95.0, 100.0));
        assert!(!ended(true, 93.0, 100.0));
    }

    #[test]
    fn transient_stop_or_foreign_uri_needs_confirmation() {
        let mut samples = 0;
        assert!(!confirmed(&mut samples, true));
        assert!(!confirmed(&mut samples, false));
        assert!(!confirmed(&mut samples, true));
        assert!(confirmed(&mut samples, true));
        assert!(!confirmed(&mut samples, false));
        samples = u8::MAX;
        assert!(confirmed(&mut samples, true));
    }
}
