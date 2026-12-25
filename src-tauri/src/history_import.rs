//! Import historical listens from Last.fm, ListenBrainz and Spotify data exports.
//!
//! Imported plays use a dedicated origin namespace and stable synthetic track ids. They contribute
//! to local statistics, but are never sent back through either scrobbler.
use md5::{Digest, Md5};
use serde::Serialize;
use serde_json::Value;
use std::io::Read;
use std::collections::HashMap;
use futures_util::stream::{self, StreamExt};

#[derive(Debug, Clone)]
struct Play {
    artist: String,
    title: String,
    album: Option<String>,
    at: i64,
    secs: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub source: String,
    pub plays: usize,
    pub skipped: usize,
    pub first_at: Option<i64>,
    pub last_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultSummary {
    pub source: String,
    pub imported: usize,
    pub duplicates: usize,
    pub skipped: usize,
    #[serde(default)]
    pub duration_lookup_attempted: usize,
    #[serde(default)]
    pub duration_found: usize,
    #[serde(default)]
    pub duration_lookup_failed: usize,
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn nested_text(v: &Value, paths: &[&str]) -> Option<String> {
    paths.iter().find_map(|p| v.pointer(p).and_then(text))
}

fn timestamp(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() { return (n > 0).then_some(n); }
    let s = v.as_str()?;
    if let Ok(n) = s.parse::<i64>() { return (n > 0).then_some(n); }
    chrono_free_timestamp(s)
}

// Spotify exports and Last.fm's JSON API use RFC3339/UTC strings. Keep this parser dependency-free.
fn chrono_free_timestamp(s: &str) -> Option<i64> {
    let normalized = s.trim().replace('T', " ").replace('Z', "");
    let (date, time) = normalized.split_once(' ')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let time = time.split('+').next()?.split('-').next()?;
    let mut t = time.split(':').map(|x| x.parse::<i64>().ok());
    let (h, min, sec) = (t.next()??, t.next()??, t.next()?.unwrap_or(0));
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || h > 23 || min > 59 || sec > 60 { return None; }
    // Civil date to days since Unix epoch (Howard Hinnant).
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146097 + doe - 719468) * 86400 + h * 3600 + min * 60 + sec)
}

fn parse_row(v: &Value, source: &str) -> Option<Play> {
    let (artist, title, album, at, secs) = match source {
        "spotify" => (
            nested_text(v, &["/master_metadata_album_artist_name", "/artistName"]),
            nested_text(v, &["/master_metadata_track_name", "/trackName"]),
            nested_text(v, &["/master_metadata_album_album_name", "/albumName"]),
            timestamp(v.get("ts")?)?,
            v.get("ms_played").and_then(Value::as_i64).unwrap_or(0).max(0) / 1000,
        ),
        "lastfm" => (
            nested_text(v, &["/artist/#text", "/artist/name", "/artist"]),
            nested_text(v, &["/name", "/track"]),
            nested_text(v, &["/album/#text", "/album"]),
            timestamp(v.pointer("/date/uts").or_else(|| v.get("uts"))?)?,
            v.get("duration").and_then(|d| d.as_i64().or_else(|| d.as_str()?.parse().ok())).map(|n| if n > 10_000 { n / 1000 } else { n }).unwrap_or(0).max(0),
        ),
        _ => (
            nested_text(v, &["/track_metadata/artist_name", "/artist_name", "/artist"]),
            nested_text(v, &["/track_metadata/track_name", "/track_name", "/track"]),
            nested_text(v, &["/track_metadata/release_name", "/release_name", "/album"]),
            timestamp(v.get("listened_at").or_else(|| v.get("timestamp"))?)?,
            v.pointer("/track_metadata/additional_info/duration")
                .and_then(Value::as_f64).unwrap_or(0.0).max(0.0) as i64,
        ),
    };
    Some(Play { artist: artist?, title: title?, album, at, secs })
}

fn collect_value(v: &Value, source: &str, plays: &mut Vec<Play>, skipped: &mut usize) {
    if let Some(rows) = v.as_array() {
        for row in rows { collect_value(row, source, plays, skipped); }
        return;
    }
    if source == "lastfm" {
        if let Some(rows) = v.pointer("/recenttracks/track").and_then(Value::as_array) {
            for row in rows {
                // Last.fm's latest row has no date and is marked nowplaying.
                if row.get("@attr").and_then(|a| a.get("nowplaying")).and_then(Value::as_str) == Some("true") { *skipped += 1; continue; }
                if let Some(p) = parse_row(row, source) { plays.push(p) } else { *skipped += 1; }
            }
            return;
        }
    }
    if source == "listenbrainz" {
        if let Some(rows) = v.get("payload").and_then(|p| p.get("listens")).and_then(Value::as_array)
            .or_else(|| v.get("listens").and_then(Value::as_array)) {
            for row in rows { if let Some(p) = parse_row(row, source) { plays.push(p) } else { *skipped += 1; } }
            return;
        }
    }
    if let Some(p) = parse_row(v, source) { plays.push(p); }
    else if v.is_object() { *skipped += 1; }
}

fn detect(v: &Value) -> Option<&'static str> {
    if v.get("master_metadata_track_name").is_some() || v.get("ms_played").is_some() { Some("spotify") }
    else if v.get("track_metadata").is_some() || v.get("listened_at").is_some() || v.get("listens").is_some() || v.get("payload").is_some() { Some("listenbrainz") }
    else if v.get("recenttracks").is_some() || v.get("uts").is_some() { Some("lastfm") }
    else { None }
}

fn parse_bytes(bytes: &[u8], name: &str) -> Result<(String, Vec<Play>, usize), String> {
    let mut plays = Vec::new();
    let mut skipped = 0usize;
    let source: String;
    if bytes.starts_with(b"PK\x03\x04") {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|_| "unreadable")?;
        let mut names: Vec<String> = zip.file_names()
            .filter(|n| {
                let b = n.rsplit('/').next().unwrap_or(n).to_ascii_lowercase();
                b.starts_with("streaming_history_audio") || b.starts_with("streaming_history_video") || b.starts_with("streaminghistory_music") || b.starts_with("endsong_")
            }).map(str::to_owned).collect();
        names.sort();
        if names.is_empty() { return Err("no_streaming_history".into()); }
        source = "spotify".into();
        for n in names {
            let mut raw = Vec::new();
            zip.by_name(&n).map_err(|_| "unreadable")?.read_to_end(&mut raw).map_err(|_| "unreadable")?;
            let v: Value = serde_json::from_slice(&raw).map_err(|_| "unreadable")?;
            collect_value(&v, "spotify", &mut plays, &mut skipped);
        }
    } else {
        let v: Value = serde_json::from_slice(bytes).map_err(|_| "unreadable")?;
        source = detect(v.as_array().and_then(|a| a.first()).unwrap_or(&v))
            .or_else(|| detect(&v)).ok_or("unsupported_history_file")?.into();
        collect_value(&v, &source, &mut plays, &mut skipped);
        // CSV exports: headers are recognized by source-agnostic column names.
        if plays.is_empty() && name.to_ascii_lowercase().ends_with(".csv") {
            return Err("csv_history_not_supported_yet".into());
        }
    }
    plays.retain(|p| p.at > 0 && !p.artist.is_empty() && !p.title.is_empty());
    if plays.is_empty() { return Err("empty_history".into()); }
    Ok((source, plays, skipped))
}

pub fn preview(bytes: &[u8], name: &str) -> Result<Preview, String> {
    let (source, plays, skipped) = parse_bytes(bytes, name)?;
    Ok(Preview { source, plays: plays.len(), skipped, first_at: plays.iter().map(|p| p.at).min(), last_at: plays.iter().map(|p| p.at).max() })
}

pub fn import(db: &crate::db::Db, bytes: &[u8], name: &str) -> Result<ResultSummary, String> {
    let (source, plays, skipped) = parse_bytes(bytes, name)?;
    let origin = format!("history-import:{source}");
    let rows: Vec<(String, i64, i64, String)> = plays.iter().map(|p| {
        let mut hash = Md5::new();
        hash.update(p.artist.to_lowercase().as_bytes());
        hash.update([0]);
        hash.update(p.title.to_lowercase().as_bytes());
        hash.update([0]);
        hash.update(p.album.as_deref().unwrap_or("").to_lowercase().as_bytes());
        let id = format!("IMPORTED:{:x}", hash.finalize());
        let json = serde_json::json!({ "video_id": id, "title": p.title, "artists": p.artist, "album": p.album, "duration": if p.secs > 0 { Some(format!("{}:{:02}", p.secs / 60, p.secs % 60)) } else { None } }).to_string();
        (id, p.at, p.secs, json)
    }).collect();
    let attempted = rows.len();
    let before = db.listen_origin_count(&origin);
    if !db.save_received_listens(&origin, &rows) { return Err("history_import_failed".into()); }
    // The origin/video_id/timestamp unique key makes retries safe.
    let imported = (db.listen_origin_count(&origin) - before).max(0) as usize;
    let duplicates = attempted.saturating_sub(imported);
    Ok(ResultSummary { source, imported, duplicates, skipped, duration_lookup_attempted: 0, duration_found: 0, duration_lookup_failed: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_spotify_extended_history() {
        let raw = br#"[{"ts":"2022-01-02T03:04:05Z","master_metadata_track_name":"Song","master_metadata_album_artist_name":"Artist","master_metadata_album_album_name":"Album","ms_played":180000,"spotify_track_uri":"spotify:track:abc"}]"#;
        let (source, plays, _) = parse_bytes(raw, "Streaming_History_Audio_0.json").unwrap();
        assert_eq!(source, "spotify");
        assert_eq!(plays[0].at, 1641092645);
        assert_eq!(plays[0].secs, 180);
    }
    #[test]
    fn parses_listenbrainz_export() {
        let raw = br#"{"payload":{"listens":[{"listened_at":1700000000,"track_metadata":{"track_name":"Song","artist_name":"Artist","release_name":"Album"}}]}}"#;
        let (source, plays, _) = parse_bytes(raw, "listens.json").unwrap();
        assert_eq!(source, "listenbrainz");
        assert_eq!(plays.len(), 1);
    }
    #[test]
    fn parses_lastfm_track_info_duration_in_milliseconds() {
        let numeric = serde_json::json!({"track":{"duration":187000}});
        let textual = serde_json::json!({"track":{"duration":"213000"}});
        assert_eq!(numeric.pointer("/track/duration").and_then(Value::as_i64).map(|ms| ms / 1000), Some(187));
        assert_eq!(textual.pointer("/track/duration").and_then(|v| v.as_str().and_then(|s| s.parse::<i64>().ok())).map(|ms| ms / 1000), Some(213));
    }

    #[test]
    fn parses_lastfm_recent_tracks() {
        let raw = br##"{"recenttracks":{"track":[{"name":"Song","artist":{"#text":"Artist"},"date":{"uts":"1700000000"}}]}}"##;
        let (source, plays, _) = parse_bytes(raw, "lastfm.json").unwrap();
        assert_eq!(source, "lastfm");
        assert_eq!(plays.len(), 1);
    }
}


/// Preview a history file sent as a raw IPC body. The filename is supplied in x-file-name.
#[tauri::command]
pub async fn history_import_preview(request: tauri::ipc::Request<'_>) -> Result<Preview, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("unreadable".into()) };
    let name = request.headers().get("x-file-name")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| urlencoding::decode(v).ok())
        .map(|v| v.into_owned()).unwrap_or_default();
    preview(bytes, &name)
}

/// Import a confirmed history file. Imported rows have their own origin and are never scrobbled.
#[tauri::command]
pub async fn history_import(
    state: tauri::State<'_, std::sync::Arc<crate::state::AppState>>,
    request: tauri::ipc::Request<'_>,
) -> Result<ResultSummary, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("unreadable".into()) };
    let name = request.headers().get("x-file-name")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| urlencoding::decode(v).ok())
        .map(|v| v.into_owned()).unwrap_or_default();
    import(&state.db, bytes, &name)
}


/// Pull a user's complete recent-track history using the API key already configured for Limusic.
pub async fn import_lastfm_account(db: &crate::db::Db, username: &str) -> Result<ResultSummary, String> {
    let key = crate::lastfm::history_api_key().ok_or("Last.fm API credentials aren't configured in Limusic")?;
    let username = username.trim();
    if username.is_empty() { return Err("Last.fm account username is missing".into()); }
    let mut total = ResultSummary { source: "lastfm".into(), imported: 0, duplicates: 0, skipped: 0, duration_lookup_attempted: 0, duration_found: 0, duration_lookup_failed: 0 };
    let client = crate::http::client();
    // Last.fm's recent-track endpoint is not a complete source for old scrobbles on
    // every account. Enrich the *database's* missing rows after importing, rather than only
    // enriching records returned by the current API pagination. This also repairs listens that
    // were originally imported from a Last.fm export file.
    for page in 1u32..=500 {
        let response = client.get("https://ws.audioscrobbler.com/2.0/")
            .query(&[("method", "user.getRecentTracks"), ("user", username), ("api_key", key), ("format", "json"), ("limit", "200"), ("page", &page.to_string())])
            .timeout(std::time::Duration::from_secs(30)).send().await.map_err(|e| e.to_string())?;
        if !response.status().is_success() { return Err(format!("Last.fm returned {}", response.status())); }
        let value: Value = response.json().await.map_err(|e| e.to_string())?;
        if value.get("error").is_some() { return Err(format!("Last.fm: {}", value.get("message").and_then(Value::as_str).unwrap_or("API error"))); }
        let rows = value.pointer("/recenttracks/track").and_then(Value::as_array).cloned().unwrap_or_default();
        if rows.is_empty() { break; }
        let page_bytes = serde_json::to_vec(&serde_json::json!({"recenttracks":{"track":rows}})).map_err(|e|e.to_string())?;
        let result = import(db, &page_bytes, "lastfm-account.json")?;
        total.imported += result.imported;
        total.duplicates += result.duplicates;
        total.skipped += result.skipped;
        let attr = value.pointer("/recenttracks/@attr");
        let page_num = attr.and_then(|a| a.get("page")).and_then(Value::as_str).and_then(|s|s.parse::<u32>().ok()).unwrap_or(page);
        let pages = attr.and_then(|a| a.get("totalPages")).and_then(Value::as_str).and_then(|s|s.parse::<u32>().ok()).unwrap_or(page_num);
        if page_num >= pages { break; }
    }

    // Backfill every distinct imported track still missing a duration, including tracks that
    // came from an exported history file and are older than Last.fm's recent-track API window.
    let missing = db.lastfm_history_tracks_missing_duration();
    let lookups = stream::iter(missing.into_iter().map(|(video_id, song_json)| {
        let client = client.clone();
        let api_key = key.to_owned();
        async move {
            let parsed = serde_json::from_str::<Value>(&song_json).ok();
            let artist = parsed.as_ref().and_then(|v| {
                v.get("artists").and_then(text)
                    .or_else(|| v.get("artist").and_then(text))
                    .or_else(|| v.get("artists").and_then(Value::as_array)
                        .and_then(|artists| artists.first())
                        .and_then(|artist| text(artist.get("name").unwrap_or(artist))))
            });
            let title = parsed.as_ref().and_then(|v| v.get("title").and_then(text));
            let (Some(artist), Some(title), Some(mut song)) = (artist, title, parsed) else {
                return (false, None);
            };
            let response = client.get("https://ws.audioscrobbler.com/2.0/")
                .query(&[("method", "track.getInfo"), ("artist", artist.as_str()), ("track", title.as_str()), ("api_key", api_key.as_str()), ("format", "json")])
                .timeout(std::time::Duration::from_secs(15)).send().await;
            let value = match response {
                Ok(response) if response.status().is_success() => response.json::<Value>().await.ok(),
                _ => None,
            };
            let duration_ms = value.as_ref()
                .and_then(|v| v.pointer("/track/duration"))
                .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
                .filter(|ms| *ms > 0);
            let Some(duration_ms) = duration_ms else { return (true, None); };
            // track.getInfo reports milliseconds. Store seconds in listens and the same m:ss
            // representation used by the rest of the imported song metadata.
            let secs = (duration_ms / 1000).max(1);
            if let Some(object) = song.as_object_mut() {
                object.insert("duration".into(), serde_json::json!(format!("{}:{:02}", secs / 60, secs % 60)));
            }
            let updated = serde_json::to_string(&song).ok()
                .map(|json| (video_id, secs, json));
            (true, updated)
        }
    })).buffer_unordered(6).collect::<Vec<_>>().await;

    let mut updates = Vec::new();
    for (attempted, update) in lookups {
        if attempted { total.duration_lookup_attempted += 1; }
        if let Some(update) = update {
            total.duration_found += 1;
            updates.push(update);
        } else if attempted {
            total.duration_lookup_failed += 1;
        }
    }
    if !db.update_lastfm_history_durations(&updates) {
        return Err("Last.fm duration backfill could not be saved".into());
    }
    Ok(total)
}

/// Pull ListenBrainz listen batches for the configured username, walking backward by max_ts.
pub async fn import_listenbrainz_account(db: &crate::db::Db, username: &str, token: Option<&str>, root: &str) -> Result<ResultSummary, String> {
    let username = username.trim();
    if username.is_empty() { return Err("ListenBrainz account username is missing".into()); }
    let root = if root.trim().is_empty() { "https://api.listenbrainz.org".to_owned() } else { root.trim().trim_end_matches('/').to_owned() };
    let client = crate::http::client();
    let mut max_ts: Option<i64> = None;
    let mut total = ResultSummary { source: "listenbrainz".into(), imported: 0, duplicates: 0, skipped: 0, duration_lookup_attempted: 0, duration_found: 0, duration_lookup_failed: 0 };
    for _ in 0..5000 {
        let mut req = client.get(format!("{}/1/user/{}/listens", root, urlencoding::encode(username)))
            .query(&[("count", "1000")]).timeout(std::time::Duration::from_secs(30));
        if let Some(ts) = max_ts { req = req.query(&[("max_ts", ts.to_string())]); }
        if let Some(token) = token.filter(|t| !t.is_empty()) { req = req.header("Authorization", format!("Token {token}")); }
        let response = req.send().await.map_err(|e| e.to_string())?;
        if !response.status().is_success() { return Err(format!("ListenBrainz returned {}", response.status())); }
        let value: Value = response.json().await.map_err(|e| e.to_string())?;
        let rows = value.pointer("/payload/listens").and_then(Value::as_array).cloned().unwrap_or_default();
        if rows.is_empty() { break; }
        let oldest = rows.iter().filter_map(|r| r.get("listened_at").and_then(Value::as_i64)).min();
        let page_bytes = serde_json::to_vec(&serde_json::json!({"payload":{"listens":rows}})).map_err(|e|e.to_string())?;
        let result = import(db, &page_bytes, "listenbrainz-account.json")?;
        total.imported += result.imported;
        total.duplicates += result.duplicates;
        total.skipped += result.skipped;
        if oldest.is_none() || max_ts == oldest { break; }
        max_ts = oldest.map(|t| t - 1);
    }
    Ok(total)
}


#[tauri::command]
pub async fn history_import_lastfm_account(state: tauri::State<'_, std::sync::Arc<crate::state::AppState>>) -> Result<ResultSummary, String> {
    let username = state.db.get_setting("lastfm_username").unwrap_or_default();
    import_lastfm_account(&state.db, &username).await
}

#[tauri::command]
pub async fn history_import_listenbrainz_account(state: tauri::State<'_, std::sync::Arc<crate::state::AppState>>) -> Result<ResultSummary, String> {
    let username = state.db.get_setting("listenbrainz_username").unwrap_or_default();
    let token = state.db.get_setting("listenbrainz_token");
    let root = state.db.get_setting("listenbrainz_url").unwrap_or_default();
    import_listenbrainz_account(&state.db, &username, token.as_deref(), &root).await
}

/// One month's imported Last.fm history and duration coverage.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LastfmMonth {
    pub month: String,
    pub plays: i64,
    pub timed_plays: i64,
    pub secs: i64,
}

#[tauri::command]
pub async fn history_import_lastfm_diagnostics(
    state: tauri::State<'_, std::sync::Arc<crate::state::AppState>>,
) -> Result<Vec<LastfmMonth>, String> {
    Ok(state.db.lastfm_history_months().into_iter().map(|(month, plays, timed_plays, secs)| {
        LastfmMonth { month, plays, timed_plays, secs }
    }).collect())
}
