//! Network music uses the existing LOCAL queue semantics without treating server IDs as paths.
use crate::{db::Db, orchestrator::PlaybackData};
use innertube::SongItem;
use limusic_dlna::media_server::{self, Audio, MediaServer};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;

const PREFIX: &str = "LOCAL:DLNA:";
const SERVERS: &str = "dlna_media_servers";
const MAX_SERVERS: usize = 32;
static SERVER_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
static DISCOVER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Server {
    pub key: String,
    pub name: String,
    udn: String,
    pub location: String,
    pub address: Ipv4Addr,
}

#[derive(Serialize)]
pub(crate) struct Folder { id: String, title: String }

#[derive(Serialize)]
pub(crate) struct Page {
    folders: Vec<Folder>,
    songs: Vec<SongItem>,
    next: Option<u32>,
}

pub(crate) fn is_network_song(id: &str) -> bool { id.starts_with(PREFIX) }

fn server_key(udn: &str) -> String { format!("{:x}", Md5::digest(udn.as_bytes())) }

fn stored(db: &Db) -> Vec<Server> {
    db.get_setting(SERVERS).and_then(|s| serde_json::from_str::<Vec<Server>>(&s).ok())
        .unwrap_or_default().into_iter().take(MAX_SERVERS).collect()
}

fn remember(db: &Db, server: &MediaServer) -> Server {
    let s = Server {
        key: server_key(&server.udn), name: server.name.clone(), udn: server.udn.clone(),
        location: server.description_url().to_owned(), address: server.address,
    };
    let _write = SERVER_WRITE.lock().unwrap();
    let before = stored(db);
    let mut list = before.clone();
    list.retain(|old| old.key != s.key);
    list.insert(0, s.clone());
    list.truncate(MAX_SERVERS);
    if list != before {
        if let Ok(json) = serde_json::to_string(&list) { db.set_setting(SERVERS, &json); }
    }
    s
}

async fn verified(s: &Server) -> Result<MediaServer, String> {
    let server = media_server::at(&s.location).await.map_err(|e| e.to_string())?;
    if server.udn != s.udn || s.key != server_key(&server.udn) {
        return Err("Media server identity changed; discover again".into());
    }
    Ok(server)
}

async fn lookup(db: &Db, key: &str) -> Result<MediaServer, String> {
    let saved = stored(db).into_iter().find(|s| s.key == key)
        .ok_or("Media server is not known; discover again")?;
    verified(&saved).await
}

pub(crate) async fn discover(db: &Db) -> Result<Vec<Server>, String> {
    let _scan = DISCOVER.lock().await;
    let interface = match std::env::var("LIMUSIC_DLNA_INTERFACE") {
        Ok(ip) => Some(ip.parse::<Ipv4Addr>().map_err(|_| "Invalid LIMUSIC_DLNA_INTERFACE")?),
        Err(std::env::VarError::NotPresent) => None,
        Err(_) => return Err("Invalid LIMUSIC_DLNA_INTERFACE".into()),
    };
    // Use a separate port from output discovery: both may run at the same time.
    let port = match std::env::var("LIMUSIC_DLNA_MEDIA_SSDP_PORT") {
        Ok(value) => value.parse::<u16>().map_err(|_| "Invalid LIMUSIC_DLNA_MEDIA_SSDP_PORT")?,
        Err(std::env::VarError::NotPresent) => 1902,
        Err(_) => return Err("Invalid LIMUSIC_DLNA_MEDIA_SSDP_PORT".into()),
    };
    let known = stored(db);
    let mut tasks = tokio::task::JoinSet::new();
    for server in known {
        tasks.spawn(async move { verified(&server).await });
    }
    let discovered = media_server::discover(interface, port).await;
    let mut result = std::collections::BTreeMap::new();
    if let Ok(servers) = &discovered {
        for server in servers.iter().take(MAX_SERVERS) {
            let s = remember(db, server);
            result.insert(s.key.clone(), s);
        }
    }
    while let Some(task) = tasks.join_next().await {
        if let Ok(Ok(server)) = task {
            let key = server_key(&server.udn);
            if result.len() < MAX_SERVERS && !result.contains_key(&key) {
                result.insert(key, remember(db, &server));
            }
        }
    }
    if result.is_empty() { discovered.map_err(|e| e.to_string())?; }
    let mut servers: Vec<_> = result.into_values().collect();
    servers.sort_by(|a,b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(servers)
}

pub(crate) async fn add(db: &Db, location: &str) -> Result<Server, String> {
    let server = media_server::at(location).await.map_err(|e| e.to_string())?;
    Ok(remember(db, &server))
}

fn song(key: &str, audio: Audio) -> SongItem {
    SongItem {
        video_id: format!("{PREFIX}{key}:{}", audio.id),
        title: audio.title,
        artists: if audio.artist.is_empty() { crate::local::UNKNOWN_ARTIST.into() } else { audio.artist },
        album: (!audio.album.is_empty()).then_some(audio.album),
        duration: audio.duration,
        ..Default::default()
    }
}

pub(crate) async fn browse(db: &Db, key: &str, id: &str, start: u32) -> Result<Page, String> {
    let server = lookup(db, key).await?;
    let page = server.browse(id, start).await.map_err(|e| e.to_string())?;
    Ok(Page {
        folders: page.folders.into_iter().map(|f| Folder { id: f.id, title: f.title }).collect(),
        songs: page.audio.into_iter().map(|a| song(key, a)).collect(),
        next: page.next,
    })
}

fn split_id(id: &str) -> Option<(&str, &str)> {
    let (key, object) = id.strip_prefix(PREFIX)?.split_once(':')?;
    (key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()) && !object.is_empty() && object.len() <= 1024)
        .then_some((key, object))
}

pub(crate) async fn resolve(db: &Db, id: &str, dlna_output: bool) -> Result<PlaybackData, String> {
    if crate::http::has_proxy() && !dlna_output {
        return Err("Disable Limusic's custom HTTP proxy to play network music locally".into());
    }
    let (key, object) = split_id(id).ok_or("Invalid network music track ID")?;
    let server = lookup(db, key).await?;
    let audio = server.audio(object).await.map_err(|e| e.to_string())?;
    let url = crate::audioproxy::register_lan(&audio).await?;
    Ok(PlaybackData {
        video_id: id.into(), stream_url: url, itag: 0, headers: Default::default(),
        expires_in_seconds: 3600, loudness_db: None, playback_ping: None,
        title: Some(audio.title), artists: (!audio.artist.is_empty()).then_some(audio.artist), duration: audio.duration,
        thumbnail: None, is_video: Some(false), is_episode: None, live: false,
        stream_client: "dlna-source".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn network_ids_are_local_but_not_files_or_urls() {
        let key = server_key("uuid:example");
        let id = format!("{PREFIX}{key}:music:123");
        assert_eq!(split_id(&id), Some((key.as_str(), "music:123")));
        assert!(crate::local::is_local_song(&id));
        assert!(crate::local::song_path(&id).is_none());
        assert_eq!(crate::local::song_path("LOCAL:/music/song.mp3"), Some("/music/song.mp3"));
        assert!(split_id("LOCAL:DLNA:http://192.168.1.1").is_none());
    }
}
