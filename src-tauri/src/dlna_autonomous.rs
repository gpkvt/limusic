//! Linux-only independent playback worker. No database, account, UI or upstream URLs.
use anyhow::{ensure, Context, Result};
use limusic_dlna::{Mp3Relay, Renderer};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

const START_TIMEOUT: Duration = Duration::from_secs(90);
const STOP_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_SESSION: Duration = Duration::from_secs(12 * 60 * 60);

#[derive(Serialize, Deserialize)]
pub(crate) struct Request {
    pub id: String,
    pub description: String,
    pub udn: String,
    pub name: String,
    pub port: u16,
    pub tracks: usize,
}

pub(crate) fn root(data_dir: &Path) -> Result<PathBuf> {
    let path = data_dir.join("dlna-autonomous");
    match DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    private_dir(&path)?;
    Ok(path)
}

fn private_dir(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "Autonomous playback directory must be private and owned by this user"
    );
    Ok(())
}

// The kernel releases this lease even if the worker crashes. Never signal a stored PID.
fn try_lock(root: &Path, name: &str) -> Result<Option<File>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(root.join(name))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(error.into())
    }
}

fn running(root: &Path) -> Result<bool> {
    Ok(try_lock(root, "worker.lock")?.is_none())
}

pub(crate) fn prepare_lease(root: &Path) -> Result<File> {
    try_lock(root, "prepare.lock")?.context("Autonomous playback is already being prepared")
}

fn remove_file(path: PathBuf) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

// Call only while holding prepare.lock. Do not remove either lock file.
pub(crate) fn reset(root: &Path) -> Result<()> {
    ensure!(!running(root)?, "Stop the active autonomous playback first");
    for name in ["audio.mp3", "request.json", "ready", "stop", "failed"] {
        remove_file(root.join(name))?;
    }
    Ok(())
}

pub(crate) fn status(root: &Path) -> Result<Option<Request>> {
    if !running(root)? {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&fs::read(root.join("request.json"))?)?))
}

fn marker(root: &Path, name: &str, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut file =
        OpenOptions::new().write(true).create_new(true).mode(0o600).open(root.join(name))?;
    file.write_all(data)?;
    Ok(())
}

fn cancelled(root: &Path) -> bool {
    root.join("stop").exists()
}

fn request_stop(root: &Path) -> Result<()> {
    if !cancelled(root) {
        marker(root, "stop", b"stop")?;
    }
    Ok(())
}

pub(crate) async fn stop(root: &Path) -> Result<()> {
    let _lease = prepare_lease(root)?;
    // A previous desktop could have exited before the worker acquired its lease.
    // Cancel a pending request too; a late worker will see the marker or a different id.
    if root.join("request.json").exists() {
        request_stop(root)?;
    }
    let deadline = Instant::now() + STOP_TIMEOUT;
    while running(root)? {
        ensure!(Instant::now() < deadline, "Relay is still stopping; try again shortly");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Ok(())
}

struct Pending<'a> {
    root: &'a Path,
    committed: bool,
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = request_stop(self.root);
        }
    }
}

/// Caller holds prepare.lock; audio.mp3 is already complete and private.
pub(crate) async fn launch(
    root: &Path,
    request: &Request,
    still_current: impl Fn() -> bool,
) -> Result<()> {
    marker(root, "request.json", &serde_json::to_vec(request)?)?;
    let image = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let executable = match &image {
        Some(path) => path.clone(),
        None => std::env::current_exe()?,
    };
    ensure!(executable.is_absolute() && executable.is_file(), "Cannot locate Limusic executable");
    let mut command = std::process::Command::new(executable);
    command
        .arg("--dlna-autonomous-worker")
        .arg(root)
        .arg(&request.id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    // Launch a fresh AppImage runtime, not an executable under the parent's temporary mount.
    if image.is_some() {
        for key in ["APPIMAGE", "APPDIR", "ARGV0", "OWD", "LD_LIBRARY_PATH", "LD_PRELOAD"] {
            command.env_remove(key);
        }
    }
    let mut child = tokio::process::Command::from(command).spawn()?;
    let mut pending = Pending { root, committed: false };
    let deadline = Instant::now() + START_TIMEOUT;
    let result = loop {
        if !still_current() {
            break Err(anyhow::anyhow!("Playback superseded"));
        }
        if fs::read_to_string(root.join("ready")).ok().as_deref() == Some(request.id.as_str())
            && running(root)?
        {
            pending.committed = true;
            break Ok(());
        }
        if child.try_wait()?.is_some() {
            let message = fs::read_to_string(root.join("failed"))
                .unwrap_or_else(|_| "Autonomous worker exited before playback started".into());
            break Err(anyhow::anyhow!(message));
        }
        if Instant::now() >= deadline {
            break Err(anyhow::anyhow!("Autonomous speaker startup timed out"));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    // Reap the child while the desktop is alive. Dropping this task does not kill the worker.
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    result
}

async fn stop_owned(renderer: &Renderer, uri: &str) {
    if renderer.current_uri().await.ok().as_deref() == Some(uri) {
        let _ = renderer.stop().await;
    }
}

async fn play(root: &Path, request: &Request) -> Result<()> {
    ensure!(!cancelled(root), "Autonomous playback cancelled");
    let renderer = limusic_dlna::renderer_at(&request.description).await?;
    ensure!(renderer.udn == request.udn, "Speaker identity changed");
    ensure!(!cancelled(root), "Autonomous playback cancelled");
    let relay = Mp3Relay::start(&root.join("audio.mp3"), renderer.address, request.port).await?;
    // Relay owns the bytes; do not retain prepared music on disk.
    remove_file(root.join("audio.mp3"))?;
    let result = async {
        ensure!(!cancelled(root), "Autonomous playback cancelled");
        if let Err(error) = renderer.load(relay.url()).await {
            if !error.to_string().contains("HTTP 500") {
                return Err(error);
            }
            renderer.load_mp3(relay.url()).await?;
        }
        ensure!(!cancelled(root), "Autonomous playback cancelled");
        if let Err(error) = renderer.play().await {
            if !error.to_string().contains("716")
                || renderer.current_uri().await.ok().as_deref() != Some(relay.url())
            {
                return Err(error);
            }
            renderer.load_mp3(relay.url()).await?;
            ensure!(!cancelled(root), "Autonomous playback cancelled");
            renderer.play().await?;
        }
        // Do not claim successful handoff merely because the SOAP command was accepted.
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            ensure!(!cancelled(root), "Autonomous playback cancelled");
            let state = renderer.state().await?;
            let uri = renderer.current_uri().await?;
            ensure!(uri.is_empty() || uri == relay.url(), "Another controller changed playback");
            if state == "PLAYING" && uri == relay.url() {
                break;
            }
            ensure!(Instant::now() < deadline, "Speaker did not enter PLAYING");
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        marker(root, "ready", request.id.as_bytes())?;
        let deadline = Instant::now() + MAX_SESSION;
        let mut inactive_samples = 0u8;
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if cancelled(root) || Instant::now() >= deadline {
                break;
            }
            // Only observe ownership/EOF; never send Next or per-track commands.
            // A group can temporarily lose its control endpoint while still fetching audio.
            // Keep the relay bounded by MAX_SESSION and wait for positive stop evidence.
            match tokio::time::timeout(Duration::from_secs(4), async {
                let uri = renderer.current_uri().await?;
                let state = renderer.state().await?;
                Ok::<_, anyhow::Error>((uri, state))
            })
            .await
            {
                Ok(Ok((uri, state))) => {
                    let inactive = (!uri.is_empty() && uri != relay.url())
                        || matches!(state.as_str(), "STOPPED" | "NO_MEDIA_PRESENT");
                    inactive_samples =
                        if inactive { inactive_samples.saturating_add(1) } else { 0 };
                    if inactive_samples >= 2 {
                        break;
                    }
                }
                _ => inactive_samples = 0,
            }
        }
        Ok(())
    }
    .await;
    stop_owned(&renderer, relay.url()).await;
    relay.shutdown().await;
    result
}

#[tokio::main]
pub(crate) async fn worker(root: PathBuf, id: String) -> Result<()> {
    private_dir(&root)?;
    let _lease = try_lock(&root, "worker.lock")?.context("Autonomous worker is already running")?;
    // A cancelled or timed-out process may launch late. Never operate on a newer request
    // or remove its files, even if the previous desktop has already exited.
    let request: Request = serde_json::from_slice(&fs::read(root.join("request.json"))?)?;
    ensure!(request.id == id, "Autonomous request superseded");
    let result = async {
        ensure!((1..=64).contains(&request.tracks), "Invalid track count");
        play(&root, &request).await
    }
    .await;
    let _ = remove_file(root.join("audio.mp3"));
    let _ = remove_file(root.join("ready"));
    if let Err(error) = &result {
        let _ = marker(&root, "failed", error.to_string().as_bytes());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_root_rejects_shared_or_symlinked_directory() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let path = root(temp.path()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(root(temp.path()).is_err());
        fs::remove_dir(&path).unwrap();
        symlink(temp.path(), &path).unwrap();
        assert!(root(temp.path()).is_err());
    }

    #[test]
    fn private_root_and_worker_lease() {
        let temp = tempfile::tempdir().unwrap();
        let root = root(temp.path()).unwrap();
        assert_eq!(fs::metadata(&root).unwrap().mode() & 0o777, 0o700);
        let prepare = prepare_lease(&root).unwrap();
        assert!(prepare_lease(&root).is_err());
        let worker = try_lock(&root, "worker.lock").unwrap().unwrap();
        assert!(running(&root).unwrap());
        assert!(reset(&root).is_err());
        drop(worker);
        assert!(!running(&root).unwrap());
        request_stop(&root).unwrap();
        reset(&root).unwrap();
        assert!(!cancelled(&root));
        drop(prepare);
        assert!(prepare_lease(&root).is_ok());
    }
}
