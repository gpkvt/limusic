//! User-initiated browser-assisted API account setup. This window has no app IPC capabilities.
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindowBuilder};

use super::{Keys, KeysSource};
use crate::state::AppState;

const ACCOUNT_URL: &str = "https://www.last.fm/api/accounts";
const IMPORT_TIMEOUT: Duration = Duration::from_secs(600);

fn trusted_site(url: &Url) -> bool {
    url.scheme() == "https"
        && matches!(url.host_str(), Some("www.last.fm" | "last.fm"))
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
}

// Wry's GTK navigation callback also sees iframe navigations. Last.fm's login
// needs Google's reCAPTCHA frames; restricting every navigation to Last.fm
// prevented the challenge from rendering. These extra URLs never qualify for
// credential extraction (which still requires account_page + the JS check).
fn allowed_navigation(url: &Url) -> bool {
    if trusted_site(url) || url.as_str() == "about:blank" {
        return true;
    }
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some("www.google.com" | "recaptcha.google.com" | "www.recaptcha.net" | "recaptcha.net" | "www.gstatic.com")
        )
        && url.path().starts_with("/recaptcha/")
}

fn account_page(url: &Url) -> bool {
    if !trusted_site(url) {
        return false;
    }
    let mut parts = url.path().split('/').filter(|s| !s.is_empty());
    let first = parts.next();
    let api = match first {
        Some("api") => true,
        Some(lang) if lang.len() == 2 || lang.len() == 5 => parts.next() == Some("api"),
        _ => false,
    };
    api && matches!(parts.next(), Some("account" | "accounts"))
}

#[derive(serde::Deserialize)]
struct Pair {
    key: String,
    secret: String,
}

fn valid_value(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Pair {
    fn valid(&self) -> bool {
        valid_value(&self.key) && valid_value(&self.secret)
    }
}

/// Close only this attempt's window, including on cancellation or timeout.
pub(super) struct ImportWindow {
    app: AppHandle,
    label: String,
}

impl Drop for ImportWindow {
    fn drop(&mut self) {
        let app = self.app.clone();
        let label = self.label.clone();
        let _ = self.app.run_on_main_thread(move || {
            if let Some(window) = app.get_webview_window(&label) {
                let _ = window.destroy();
            }
        });
    }
}

pub(super) async fn open(app: &AppHandle, gen: u64) -> Result<ImportWindow, String> {
    let label = format!("lastfm-api-setup-{gen}");
    let setup = ImportWindow { app: app.clone(), label: label.clone() };
    let app2 = app.clone();
    let url = Url::parse(ACCOUNT_URL).map_err(|_| "Invalid Last.fm account URL")?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let result = crate::http::proxied(
            WebviewWindowBuilder::new(&app2, &label, WebviewUrl::External(url))
                .title("Last.fm API setup — sign in and choose your Limusic API account")
                .inner_size(900.0, 750.0)
                .incognito(true)
                .on_navigation(|url| {
                    let allowed = allowed_navigation(url);
                    if !allowed {
                        // Never log paths or query strings: they may carry account tokens.
                        tracing::debug!(host = url.host_str().unwrap_or("(none)"), "blocked Last.fm setup navigation");
                    }
                    allowed
                })
                .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
                .on_download(|_, _| false),
        ).build();
        match result {
            Ok(window) => {
                if tx.send(Ok(())).is_err() {
                    let _ = window.destroy();
                }
            }
            Err(_) => {
                let _ = tx.send(Err("Could not open Last.fm API account window".to_owned()));
            }
        }
    }).map_err(|_| "Could not open Last.fm API account window".to_owned())?;
    tokio::time::timeout(Duration::from_secs(15), rx).await
        .map_err(|_| "Last.fm setup window did not open".to_owned())?
        .map_err(|_| "Last.fm setup window did not open".to_owned())??;
    Ok(setup)
}

impl ImportWindow {
    async fn pair(&self) -> Option<Pair> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let slot = std::sync::Mutex::new(Some(tx));
        {
            let window = self.app.get_webview_window(&self.label)?;
            // Native and JS checks must both pass; navigation can race evaluation.
            if !account_page(&window.url().ok()?) {
                return None;
            }
            window.eval_with_callback(include_str!("lastfm_key_import.js"), move |raw| {
                if let Some(tx) = slot.lock().unwrap().take() {
                    // Never include raw JS results or credentials in an error or log.
                    let pair = serde_json::from_str::<Pair>(&raw).ok().filter(Pair::valid);
                    let _ = tx.send(pair);
                }
            }).ok()?;
        }
        tokio::time::timeout(Duration::from_secs(3), rx).await.ok()?.ok()?
    }

    pub(super) async fn read(&self, state: &AppState, gen: u64) -> Result<Keys, String> {
        let deadline = Instant::now() + IMPORT_TIMEOUT;
        loop {
            if state.lastfm.gen() != gen {
                return Err("Last.fm setup cancelled".into());
            }
            if self.app.get_webview_window(&self.label).is_none() {
                return Err("Last.fm API setup was closed. Connect again to retry.".into());
            }
            if Instant::now() >= deadline {
                return Err("Last.fm did not provide a confirmed API key and shared secret. Open the API account details (or create one on Last.fm) and choose Use this API account for Limusic.".into());
            }
            if let Some(pair) = self.pair().await {
                if state.lastfm.gen() != gen {
                    return Err("Last.fm setup cancelled".into());
                }
                let path = super::KEYS.get()
                    .map(|k| k.path.clone())
                    .ok_or("Last.fm configuration path is unavailable")?;
                return Ok(Keys { key: pair.key, secret: pair.secret, source: KeysSource::File, path });
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

/// Only persist after Last.fm has returned an authorized session for these exact keys.
/// The same private file format as upstream; no new dependencies or credential store.
pub(super) fn save(keys: &Keys) -> Result<(), String> {
    use std::io::Write;
    if !valid_value(&keys.key) || !valid_value(&keys.secret) {
        return Err("Invalid Last.fm API credentials".into());
    }
    let parent = keys.path.parent().ok_or("Last.fm configuration path is unavailable")?;
    std::fs::create_dir_all(parent).map_err(|_| "Could not create Last.fm configuration directory")?;
    // If the user independently supplied a valid pair since startup, do not overwrite it.
    if let Ok(existing) = std::fs::read_to_string(&keys.path) {
        if let (Some(key), Some(secret)) = super::parse_keys(&existing) {
            if key != keys.key || secret != keys.secret {
                return Err("Last.fm credentials changed during setup; restart Limusic".into());
            }
        }
    }
    let mut file = tempfile::NamedTempFile::new_in(parent)
        .map_err(|_| "Could not create private Last.fm credentials file")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file().set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|_| "Could not protect Last.fm credentials file")?;
    }
    writeln!(file, "{}={}\n{}={}", super::ENV_KEY, keys.key, super::ENV_SECRET, keys.secret)
        .map_err(|_| "Could not write Last.fm credentials")?;
    file.as_file().sync_all().map_err(|_| "Could not save Last.fm credentials")?;
    file.persist(&keys.path).map_err(|_| "Could not install Last.fm credentials file")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_https_lastfm_account_pages_are_read() {
        for url in [
            "https://www.last.fm/api/accounts",
            "https://last.fm/api/account/create",
            "https://www.last.fm/de/api/account/123",
        ] {
            assert!(account_page(&Url::parse(url).unwrap()));
        }
        for url in [
            "https://www.last.fm/login",
            "https://www.last.fm/api/auth",
            "https://www.last.fm/api/accounts-evil",
            "https://last.fm.example.com/api/accounts",
            "http://www.last.fm/api/accounts",
            "https://www.last.fm:444/api/accounts",
            "https://user@www.last.fm/api/accounts",
        ] {
            assert!(!account_page(&Url::parse(url).unwrap()));
        }
    }

    #[test]
    fn captcha_frames_can_load_but_cannot_supply_credentials() {
        for url in [
            "https://www.last.fm/login",
            "https://www.google.com/recaptcha/api2/anchor",
            "https://www.google.com/recaptcha/api2/bframe",
            "https://www.recaptcha.net/recaptcha/api2/anchor",
            "https://recaptcha.google.com/recaptcha/api2/anchor",
            "https://www.gstatic.com/recaptcha/releases/example/recaptcha__en.js",
            "about:blank",
        ] {
            let url = Url::parse(url).unwrap();
            assert!(allowed_navigation(&url));
            assert!(!account_page(&url));
        }
        for url in [
            "https://www.google.com/search",
            "https://www.google.com.evil.example/recaptcha/api2/anchor",
            "https://www.google.com:444/recaptcha/api2/anchor",
            "https://user@www.google.com/recaptcha/api2/anchor",
            "http://www.google.com/recaptcha/api2/anchor",
            "https://www.google.com/recaptcha-evil",
            "file:///tmp/credentials",
            "https://example.org/api/accounts",
        ] {
            assert!(!allowed_navigation(&Url::parse(url).unwrap()));
        }
    }

    #[test]
    fn credentials_are_saved_in_existing_format_and_private() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("lastfm.keys");
        let keys = Keys {
            key: "a".repeat(32),
            secret: "b".repeat(32),
            source: KeysSource::File,
            path: path.clone(),
        };
        save(&keys).unwrap();
        assert_eq!(
            super::super::parse_keys(&std::fs::read_to_string(&path).unwrap()),
            (Some(keys.key.clone()), Some(keys.secret.clone())),
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let different = Keys {
            key: "c".repeat(32),
            ..keys.clone()
        };
        assert!(save(&different).is_err());
        assert_eq!(
            super::super::parse_keys(&std::fs::read_to_string(&path).unwrap()),
            (Some(keys.key.clone()), Some(keys.secret.clone())),
        );
        assert!(!valid_value("bad"));
        assert!(!valid_value(&"g".repeat(32)));
    }
}
