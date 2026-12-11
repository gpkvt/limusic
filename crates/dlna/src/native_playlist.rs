//! Native QPlay handoff of finite, server-hosted audio; no desktop relay.
use super::{response_field, soap, validate_url, MediaEntry, MediaServer, Renderer, MAX_XML};
use anyhow::{ensure, Context, Result};
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_TRACKS: usize = 200;
const MAX_PAGES: usize = 64;
const MP3_PROTOCOL: &str = "http-get:*:audio/mpeg:DLNA.ORG_PN=MP3;DLNA.ORG_OP=01;";

/// Validated snapshot of a server container, in server order.
pub struct NativePlaylist {
    payload: String,
    entries: Vec<MediaEntry>,
    count: usize,
    titles: Vec<String>,
}

impl NativePlaylist {
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn titles(&self) -> &[String] {
        &self.titles
    }

    pub fn entries(&self) -> &[MediaEntry] {
        &self.entries
    }

    /// Only indices of validated server entries may be used, never a URL supplied by the UI.
    pub fn reordered(&self, server: &MediaServer, order: &[usize]) -> Result<Self> {
        let mut seen = std::collections::HashSet::new();
        ensure!(
            order.len() == self.len() && order.iter().all(|i| *i < self.len() && seen.insert(*i)),
            "Playlist changed; refresh it before playing"
        );
        let entries: Vec<_> = order.iter().map(|i| self.entries[*i].clone()).collect();
        Self::from_entries(server, &entries)
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn from_entries(server: &MediaServer, entries: &[MediaEntry]) -> Result<Self> {
        ensure!((1..=MAX_TRACKS).contains(&entries.len()), "Expected 1–200 playlist tracks");
        let mut tracks = Vec::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            let audio =
                entry.audio.as_ref().context("Playlist contains a folder or non-audio item")?;
            validate_url(&audio.uri, server.address)?;
            let duration = audio
                .duration
                .as_deref()
                .map(normalize_duration)
                .transpose()?
                .unwrap_or_else(|| "0:00:00".into());
            let protocol = if audio.protocol.split(':').nth(2) == Some("audio/mpeg") {
                MP3_PROTOCOL
            } else {
                audio.protocol.as_str()
            };
            tracks.push(json!({
                "trackURIs": [audio.uri.as_str()],
                "title": entry.title,
                "creator": entry.artist,
                "album": entry.album.as_deref().unwrap_or(""),
                "albumArtURI": "",
                "songID": (index + 1).to_string(),
                "duration": duration,
                "protocolInfo": protocol,
                "HQ": false,
                "SQ": false
            }));
        }
        let payload = serde_json::to_string(&json!({"TracksMetaData": tracks}))?;
        ensure!(
            super::escape(&payload).len() <= MAX_XML / 2,
            "Native playlist metadata is too large"
        );
        Ok(Self {
            payload,
            entries: entries.to_vec(),
            count: entries.len(),
            titles: entries.iter().map(|entry| entry.title.clone()).collect(),
        })
    }
}

fn normalize_duration(value: &str) -> Result<String> {
    let parts: Vec<_> = value.split(':').collect();
    ensure!(parts.len() == 3, "Invalid server track duration");
    let h: u64 = parts[0].parse()?;
    let m: u64 = parts[1].parse()?;
    let s: f64 = parts[2].parse()?;
    ensure!(m < 60 && (0.0..60.0).contains(&s), "Invalid server track duration");
    Ok(format!("{h}:{m:02}:{:02}", s as u64))
}

impl MediaServer {
    /// Resolve every page; do not silently truncate or skip unsupported items.
    pub async fn native_playlist(&self, folder: &str) -> Result<NativePlaylist> {
        let mut offset = 0;
        let mut total = None;
        let mut entries = Vec::new();
        for _ in 0..MAX_PAGES {
            let page = self.browse(folder, offset).await?;
            ensure!(
                page.complete,
                "Server playlist contains unsupported items or an incomplete page"
            );
            ensure!(
                total.is_none() || total == Some(page.total),
                "Server playlist changed during browsing"
            );
            total = Some(page.total);
            ensure!(page.total as usize <= MAX_TRACKS, "Playlist exceeds 200 tracks");
            ensure!(
                page.entries.iter().all(|e| !e.folder),
                "Open a playlist containing tracks, not subfolders"
            );
            entries.extend(page.entries);
            match page.next_offset {
                Some(next) if next > offset => offset = next,
                Some(_) => anyhow::bail!("Server playlist pagination did not advance"),
                None => {
                    ensure!(entries.len() == page.total as usize, "Incomplete server playlist");
                    return NativePlaylist::from_entries(self, &entries);
                }
            }
        }
        anyhow::bail!("Playlist pagination limit exceeded")
    }
}

fn idle(state: &str) -> bool {
    matches!(state, "STOPPED" | "NO_MEDIA_PRESENT")
}

impl Renderer {
    async fn qplay(&self, action: &str, args: &[(&str, &str)]) -> Result<String> {
        soap(self.qplay.as_ref().context("Speaker has no native QPlay queue")?, action, args).await
    }

    /// Check capacity before interrupting current playback.
    pub async fn check_native_playlist(&self, playlist: &NativePlaylist) -> Result<()> {
        let max: usize =
            response_field(&self.qplay("GetMaxTracks", &[]).await?, "MaxTracks")?.parse()?;
        ensure!(
            playlist.len() <= max,
            "Playlist has {} tracks; speaker supports only {max}",
            playlist.len()
        );
        Ok(())
    }

    /// Use the established HTTP QPlay sequence. Do not retry with a desktop queue.
    /// Caller explicitly requested replacement of playback on this renderer.
    pub async fn play_native_playlist(
        &self,
        playlist: &NativePlaylist,
        still_requested: impl Fn() -> bool,
    ) -> Result<String> {
        self.play_native_playlist_at(playlist, 0, still_requested).await
    }

    pub async fn play_native_playlist_at(
        &self,
        playlist: &NativePlaylist,
        start: usize,
        still_requested: impl Fn() -> bool,
    ) -> Result<String> {
        let first = playlist
            .entries
            .get(start)
            .and_then(|e| e.audio.as_ref())
            .context("Invalid playlist start")?;
        let track_number = (start + 1).to_string();
        ensure!(still_requested(), "Playback superseded");
        ensure!(idle(&self.state().await?), "Stop current speaker playback first");
        ensure!(still_requested(), "Playback superseded");
        let id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().to_string();
        let uri = format!("qplay://{id}");
        let result = async {
            self.load(&uri).await?;
            ensure!(still_requested(), "Playback superseded");
            let reply = self
                .qplay(
                    "SetTracksInfo",
                    &[
                        ("QueueID", &id),
                        ("StartingIndex", "-1"),
                        ("NextIndex", "-1"),
                        ("TracksMetaData", &playlist.payload),
                    ],
                )
                .await?;
            let inserted: usize = response_field(&reply, "NumberOfSuccess")?.parse()?;
            let count: usize =
                response_field(&self.qplay("GetTracksCount", &[]).await?, "NrTracks")?.parse()?;
            ensure!(
                inserted == playlist.len() && count == playlist.len(),
                "Speaker accepted only part of the playlist"
            );
            ensure!(
                still_requested() && self.current_uri().await? == uri,
                "Native queue ownership changed"
            );
            self.transport("Seek", &[("Unit", "TRACK_NR"), ("Target", &track_number)]).await?;
            let pos = self.transport("GetPositionInfo", &[]).await?;
            ensure!(
                response_field(&pos, "Track")? == track_number
                    && response_field(&pos, "TrackURI")? == first.uri.as_str(),
                "Speaker did not activate the requested playlist track"
            );
            ensure!(
                self.current_uri().await? == uri && still_requested(),
                "Native queue ownership changed"
            );
            self.play().await?;
            ensure!(still_requested(), "Playback superseded");
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if result.is_err() && self.current_uri().await.ok().as_deref() == Some(uri.as_str()) {
            let _ = self.stop().await;
        }
        result.map(|()| uri)
    }

    /// Read native queue position only when its identity still matches the handoff.
    pub async fn native_queue_position(
        &self,
        uri: &str,
    ) -> Result<(String, usize, Option<String>, Option<String>)> {
        ensure!(self.current_uri().await? == uri, "Speaker queue was replaced");
        let state = self.state().await?;
        let xml = self.transport("GetPositionInfo", &[]).await?;
        let doc = roxmltree::Document::parse(&xml)?;
        let track = super::document_field(&doc, "Track").and_then(|v| v.parse().ok()).unwrap_or(0);
        let position = super::document_field(&doc, "RelTime");
        let duration = super::document_field(&doc, "TrackDuration");
        ensure!(self.current_uri().await? == uri, "Speaker queue was replaced");
        Ok((state, track, position, duration))
    }

    pub async fn native_queue_seek_track(&self, track: usize) -> Result<()> {
        ensure!(track > 0, "Invalid track number");
        self.transport("Seek", &[("Unit", "TRACK_NR"), ("Target", &track.to_string())]).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{escape, parse_devices, parse_media_page};
    use reqwest::Url;

    #[test]
    fn native_playlist_preserves_order_duplicates_and_server_urls() {
        let url = Url::parse("http://192.168.42.1:49000/description.xml").unwrap();
        let ip = url.host_str().unwrap().parse().unwrap();
        let xml = r#"<root><device><deviceType>urn:schemas-upnp-org:device:MediaServer:1</deviceType><friendlyName>FRITZ</friendlyName><UDN>uuid:fritz</UDN><serviceList><service><serviceType>urn:schemas-upnp-org:service:ContentDirectory:1</serviceType><controlURL>/control</controlURL></service></serviceList></device></root>"#;
        let server = parse_devices(xml, &url, ip).unwrap().servers.remove(0);
        let item = |id: &str, file: &str| {
            format!(
                r#"<item id="{id}"><title>{id}</title><class>object.item.audioItem.musicTrack</class><res duration="0:02:13.123" protocolInfo="http-get:*:audio/mpeg:*">http://192.168.42.1/{file}.mp3</res></item>"#
            )
        };
        let didl = format!(
            "<DIDL-Lite>{}{}{}</DIDL-Lite>",
            item("one", "a"),
            item("two", "b"),
            item("one", "a")
        );
        let response = format!("<BrowseResponse><Result>{}</Result><NumberReturned>3</NumberReturned><TotalMatches>3</TotalMatches></BrowseResponse>", escape(&didl));
        let page = parse_media_page(&response, ip, 0).unwrap();
        assert!(page.complete);
        let playlist = NativePlaylist::from_entries(&server, &page.entries).unwrap();
        let value: serde_json::Value = serde_json::from_str(&playlist.payload).unwrap();
        let tracks = value["TracksMetaData"].as_array().unwrap();
        assert_eq!(playlist.len(), 3);
        assert!(playlist.reordered(&server, &[0, 0, 2]).is_err());
        assert!(playlist.reordered(&server, &[0, 2]).is_err());
        assert_eq!(
            playlist.reordered(&server, &[1, 2, 0]).unwrap().titles(),
            &["two", "one", "one"]
        );
        assert_eq!(tracks[0]["trackURIs"][0], "http://192.168.42.1/a.mp3");
        assert_eq!(tracks[1]["trackURIs"][0], "http://192.168.42.1/b.mp3");
        assert_eq!(tracks[2]["trackURIs"][0], "http://192.168.42.1/a.mp3");
        assert_eq!(tracks[2]["songID"], "3");
        assert_eq!(tracks[0]["duration"], "0:02:13");
        assert_eq!(tracks[0]["protocolInfo"], MP3_PROTOCOL);
        assert!(NativePlaylist::from_entries(&server, &[]).is_err());
    }

    #[test]
    fn duration_rejects_malformed_values() {
        for value in ["-1:00:00", "0:60:00", "0:00:NaN", "0:00:60", "unknown"] {
            assert!(normalize_duration(value).is_err());
        }
    }

    #[test]
    fn discovery_rejects_foreign_qplay_control() {
        let url = Url::parse("http://192.168.42.2:49152/description.xml").unwrap();
        let ip = url.host_str().unwrap().parse().unwrap();
        let xml = r#"<root><device><deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType><friendlyName>Group</friendlyName><UDN>uuid:group</UDN><serviceList><service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType><controlURL>/transport</controlURL></service><service><serviceType>urn:schemas-tencent-com:service:QPlay:1</serviceType><controlURL>/queue</controlURL></service></serviceList></device></root>"#;
        assert!(parse_devices(xml, &url, ip).unwrap().renderers[0].qplay_supported);
        assert!(
            !parse_devices(&xml.replace("/queue", "http://192.168.42.3/queue"), &url, ip)
                .unwrap()
                .renderers[0]
                .qplay_supported
        );
    }
}
