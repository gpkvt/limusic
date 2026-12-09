//! QPlay queue support using the hardware-verified Libratone sequence.
//! Native HTTP resources only. Do not send signed HTTPS URLs or credentials.
use super::{response_field, soap, Renderer, MAX_XML};
use anyhow::{ensure, Context, Result};
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

const PROTOCOL: &str = "http-get:*:audio/mpeg:DLNA.ORG_PN=MP3;DLNA.ORG_OP=01;";

/// A prepared MP3 resource reachable by the renderer.
pub struct QPlayTrack {
    pub uri: String,
    pub title: String,
    pub creator: String,
    pub album: String,
    /// Zero is permitted for an indefinite radio stream.
    pub duration_seconds: u64,
}

/// Ownership marker: the speaker's AVTransport URI must match before issuing commands.
pub struct QPlayQueue {
    uri: String,
}

fn idle(state: &str) -> bool {
    matches!(state, "STOPPED" | "NO_MEDIA_PRESENT")
}

fn metadata(tracks: &[QPlayTrack]) -> Result<String> {
    ensure!((1..=200).contains(&tracks.len()), "expected 1 to 200 QPlay tracks");
    let mut entries = Vec::with_capacity(tracks.len());
    for (i, track) in tracks.iter().enumerate() {
        let url = reqwest::Url::parse(&track.uri).context("invalid QPlay media URL")?;
        ensure!(url.scheme() == "http" && url.host_str().is_some()
            && url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
            "QPlay requires an independently reachable HTTP MP3 URL without credentials");
        let s = track.duration_seconds;
        entries.push(json!({
            "trackURIs": [&track.uri],
            "title": &track.title,
            "creator": &track.creator,
            "album": &track.album,
            "albumArtURI": "",
            "songID": (i + 1).to_string(),
            "duration": format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
            "protocolInfo": PROTOCOL,
            "HQ": false,
            "SQ": false
        }));
    }
    let payload = serde_json::to_string(&json!({"TracksMetaData": entries}))?;
    // XML escaping increases size; keep control requests comfortably below the response cap.
    ensure!(super::escape(&payload).len() <= MAX_XML / 2, "QPlay metadata too large");
    Ok(payload)
}

impl Renderer {
    pub fn supports_qplay(&self) -> bool { self.qplay.is_some() }

    async fn qplay(&self, action: &str, args: &[(&str, &str)]) -> Result<String> {
        soap(self.qplay.as_ref().context("renderer has no QPlay service")?, action, args).await
    }

    /// Caller explicitly replaces a stopped queue. No mutation if busy or unsupported.
    /// On any failure after initialization, attempt to stop only this queue.
    pub async fn start_qplay(&self, tracks: &[QPlayTrack]) -> Result<QPlayQueue> {
        let payload = metadata(tracks)?;
        ensure!(self.supports_qplay(), "renderer has no QPlay service");
        ensure!(idle(&self.state().await?), "stop current playback before replacing the queue");
        let max: usize = response_field(&self.qplay("GetMaxTracks", &[]).await?, "MaxTracks")?.parse()?;
        ensure!(tracks.len() <= max, "queue exceeds renderer capacity");
        let id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().to_string();
        let queue = QPlayQueue { uri: format!("qplay://{id}") };
        let result = async {
            self.load(&queue.uri).await?;
            let reply = self.qplay("SetTracksInfo", &[
                ("QueueID", &id), ("StartingIndex", "-1"), ("NextIndex", "-1"),
                ("TracksMetaData", &payload),
            ]).await?;
            let inserted: usize = response_field(&reply, "NumberOfSuccess")?.parse()?;
            let count: usize = response_field(&self.qplay("GetTracksCount", &[]).await?, "NrTracks")?.parse()?;
            ensure!(inserted == tracks.len() && count == tracks.len(), "QPlay queue registration failed");
            queue.ensure_owned(self).await?;
            self.transport("Seek", &[("Unit", "TRACK_NR"), ("Target", "1")]).await?;
            let pos = self.transport("GetPositionInfo", &[]).await?;
            ensure!(response_field(&pos, "Track")? == "1"
                && response_field(&pos, "TrackURI")? == tracks[0].uri,
                "QPlay track activation failed");
            queue.ensure_owned(self).await?;
            self.play().await?;
            Ok::<(), anyhow::Error>(())
        }.await;
        if let Err(error) = result {
            if let Err(cleanup) = queue.stop(self).await {
                eprintln!("QPlay cleanup: {cleanup}");
            }
            return Err(error);
        }
        Ok(queue)
    }

    pub async fn qplay_track_number(&self) -> Result<usize> {
        Ok(response_field(&self.transport("GetPositionInfo", &[]).await?, "Track")?.parse()?)
    }
}

impl QPlayQueue {
    pub fn uri(&self) -> &str { &self.uri }

    pub async fn ensure_owned(&self, renderer: &Renderer) -> Result<()> {
        ensure!(renderer.current_uri().await? == self.uri, "QPlay queue ownership changed");
        Ok(())
    }

    pub async fn stop(&self, renderer: &Renderer) -> Result<()> {
        self.ensure_owned(renderer).await?;
        if !idle(&renderer.state().await?) {
            self.ensure_owned(renderer).await?;
            renderer.stop().await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn track(uri: &str) -> QPlayTrack {
        QPlayTrack { uri: uri.into(), title: "Test & title".into(), creator: "Test".into(),
            album: "Album".into(), duration_seconds: 12 }
    }

    #[test]
    fn verified_metadata() {
        let t = track("http://192.168.42.127:8765/track1.mp3");
        let v: serde_json::Value = serde_json::from_str(&metadata(&[t]).unwrap()).unwrap();
        let entry = &v["TracksMetaData"][0];
        assert_eq!(entry["trackURIs"][0], "http://192.168.42.127:8765/track1.mp3");
        assert_eq!(entry["creator"], "Test");
        assert_eq!(entry["duration"], "0:00:12");
        assert_eq!(entry["songID"], "1");
        assert_eq!(entry["HQ"], false);
        assert_eq!(entry["protocolInfo"], PROTOCOL);
    }

    #[test]
    fn unsupported_transport_and_credentials_rejected() {
        for uri in ["https://example.com/a.mp3", "http://user:pass@example.com/a.mp3", "file:///tmp/a.mp3"] {
            assert!(metadata(&[track(uri)]).is_err());
        }
        assert!(metadata(&[]).is_err());
    }
}
