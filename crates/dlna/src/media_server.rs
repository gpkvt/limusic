//! Read-only UPnP ContentDirectory client (FRITZ!Box and other DLNA media servers).
//! Only same-address LAN HTTP resources; no redirects, account headers or remote URLs.
use super::*;

const TARGET: &str = "urn:schemas-upnp-org:device:MediaServer:1";
pub const PAGE_SIZE: u32 = 50;
const MAX_ID: usize = 1024;

#[derive(Clone, Debug)]
pub struct MediaServer {
    pub udn: String,
    pub name: String,
    pub address: Ipv4Addr,
    description: Url,
    base: Url,
    content: Service,
}

#[derive(Clone, Debug)]
pub struct Container {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug)]
pub struct Audio {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: Option<String>,
    // Only the validated resource chosen by the parser can be used for playback.
    url: Url,
}

impl Audio {
    pub fn url(&self) -> &Url { &self.url }
}

#[derive(Debug)]
pub struct Page {
    pub folders: Vec<Container>,
    pub audio: Vec<Audio>,
    pub next: Option<u32>,
}

fn parse_server(xml: &str, location: &Url, source: Ipv4Addr) -> Result<MediaServer> {
    validate_url(location, source)?;
    let doc = Document::parse(xml)?;
    let base_text = value(doc.root_element(), "URLBase");
    let base = if base_text.is_empty() { location.clone() } else { location.join(&base_text)? };
    validate_url(&base, source)?;
    for device in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "device") {
        if !versioned_type(&value(device, "deviceType"), "device", "MediaServer") {
            continue;
        }
        let udn = value(device, "UDN");
        let name = value(device, "friendlyName");
        if udn.is_empty() || name.is_empty() || udn.len() > MAX_ID {
            continue;
        }
        if let Some(content) = service(device, &base, source, "ContentDirectory") {
            return Ok(MediaServer { udn, name, address: source, description: location.clone(), base: base.clone(), content });
        }
    }
    bail!("no usable MediaServer ContentDirectory in description")
}

async fn fetch(http: &Client, url: Url, ip: Ipv4Addr) -> Result<MediaServer> {
    validate_url(&url, ip)?;
    let response = http.get(url.clone()).send().await
        .map_err(|e| e.without_url())?;
    ensure!(response.status().is_success(), "MediaServer description HTTP {}", response.status());
    parse_server(&limited_text(response).await?, &url, ip)
}

pub async fn at(location: &str) -> Result<MediaServer> {
    let url = Url::parse(location)?;
    let ip: Ipv4Addr = url.host_str().context("missing MediaServer IPv4 address")?.parse()?;
    fetch(&client()?, url, ip).await
}

pub async fn discover(interface: Option<Ipv4Addr>, reply_port: u16) -> Result<Vec<MediaServer>> {
    let interfaces = match interface {
        Some(ip) => vec![Some(ip)],
        None => {
            let ips = lan_interfaces().unwrap_or_default();
            if ips.is_empty() { vec![None] } else { ips.into_iter().map(Some).collect() }
        }
    };
    let mut scans = tokio::task::JoinSet::new();
    for ip in interfaces {
        scans.spawn(scan(ip, reply_port));
    }
    let mut result = BTreeMap::new();
    let mut success = false;
    let mut errors = Vec::new();
    while let Some(scan) = scans.join_next().await {
        match scan {
            Ok(Ok(servers)) => {
                success = true;
                for server in servers { result.insert(server.udn.clone(), server); }
            }
            Ok(Err(e)) => errors.push(e.to_string()),
            Err(e) => errors.push(e.to_string()),
        }
    }
    ensure!(success, "MediaServer discovery failed: {}", errors.join("; "));
    Ok(result.into_values().collect())
}

async fn scan(interface: Option<Ipv4Addr>, reply_port: u16) -> Result<Vec<MediaServer>> {
    if let Some(ip) = interface { ensure!(lan_address(ip), "expected LAN IPv4 address"); }
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.bind(&SocketAddrV4::new(interface.unwrap_or(Ipv4Addr::UNSPECIFIED), reply_port).into())?;
    if let Some(ip) = interface { socket.set_multicast_if_v4(&ip)?; }
    socket.set_multicast_ttl_v4(2)?;
    socket.set_nonblocking(true)?;
    let socket = UdpSocket::from_std(socket.into())?;
    for _ in 0..2 {
        for target in [TARGET, "urn:schemas-upnp-org:service:ContentDirectory:1"] {
            let request = format!("M-SEARCH * HTTP/1.1\r\nHOST: {SSDP}\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {target}\r\n\r\n");
            socket.send_to(request.as_bytes(), SSDP).await?;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buf = [0u8; 8192];
    let mut seen = HashSet::new();
    let http = client()?;
    let mut tasks = tokio::task::JoinSet::new();
    while let Ok(packet) = timeout_at(deadline, socket.recv_from(&mut buf)).await {
        let (size, peer) = packet?;
        let std::net::IpAddr::V4(ip) = peer.ip() else { continue };
        let Some(url) = location(&buf[..size]) else { continue };
        if validate_url(&url, ip).is_err() || seen.len() >= MAX_LOCATIONS || !seen.insert(url.clone()) {
            continue;
        }
        let http = http.clone();
        tasks.spawn(async move { fetch(&http, url, ip).await });
    }
    let mut servers = Vec::new();
    while let Some(result) = tasks.join_next().await {
        if let Ok(Ok(server)) = result { servers.push(server); }
    }
    Ok(servers)
}

fn audio_protocol(protocol: &str) -> bool {
    let mut fields = protocol.splitn(4, ':');
    if fields.next() != Some("http-get") { return false; }
    let _network = fields.next();
    // Reject HLS, playlists, arbitrary binary documents and non-audio entries.
    matches!(fields.next().unwrap_or("").to_ascii_lowercase().as_str(),
        "audio/mpeg" | "audio/mp3" | "audio/flac" | "audio/x-flac" |
        "audio/mp4" | "audio/x-m4a" | "audio/aac" | "audio/ogg" |
        "audio/opus" | "audio/wav" | "audio/x-wav" | "audio/vnd.wave" |
        "audio/x-ms-wma" | "audio/aiff" | "audio/x-aiff" | "audio/webm")
}

fn parse_entries(xml: &str, server: &MediaServer) -> Result<(Vec<Container>, Vec<Audio>)> {
    let doc = Document::parse(xml).context("invalid DIDL-Lite result")?;
    ensure!(doc.root_element().tag_name().name() == "DIDL-Lite", "missing DIDL-Lite root");
    let mut folders = Vec::new();
    let mut audio = Vec::new();
    for node in doc.root_element().children().filter(|n| n.is_element()) {
        let Some(id) = node.attribute("id").filter(|s| !s.is_empty() && s.len() <= MAX_ID) else { continue };
        let title = value(node, "title");
        if title.is_empty() { continue; }
        if node.tag_name().name() == "container" {
            folders.push(Container { id: id.into(), title });
            continue;
        }
        let class = value(node, "class");
        if node.tag_name().name() != "item" ||
            !(class == "object.item.audioItem" || class.starts_with("object.item.audioItem.")) ||
            class.starts_with("object.item.audioItem.audioBroadcast") {
            continue;
        }
        for res in node.children().filter(|n| n.is_element() && n.tag_name().name() == "res") {
            if !audio_protocol(res.attribute("protocolInfo").unwrap_or("")) { continue; }
            let Some(text) = res.text().map(str::trim).filter(|s| !s.is_empty()) else { continue };
            let Ok(url) = server.base.join(text) else { continue };
            if validate_url(&url, server.address).is_err() { continue; }
            let duration = res.attribute("duration").and_then(duration_string);
            let artist = value(node, "artist");
            audio.push(Audio {
                id: id.into(), title, artist: if artist.is_empty() { value(node, "creator") } else { artist },
                album: value(node, "album"), duration, url,
            });
            break;
        }
    }
    Ok((folders, audio))
}

fn duration_string(s: &str) -> Option<String> {
    let mut parts = s.split(':');
    let h = parts.next()?.parse::<u64>().ok()?;
    let m = parts.next()?.parse::<u64>().ok()?;
    let sec = parts.next()?.split('.').next()?.parse::<u64>().ok()?;
    if parts.next().is_some() || m >= 60 || sec >= 60 || h > 999 { return None; }
    Some(if h > 0 { format!("{h}:{m:02}:{sec:02}") } else { format!("{m}:{sec:02}") })
}

impl MediaServer {
    pub fn description_url(&self) -> &str { self.description.as_str() }

    async fn request(&self, id: &str, flag: &str, start: u32, count: u32) -> Result<String> {
        ensure!(!id.is_empty() && id.len() <= MAX_ID, "invalid ContentDirectory object ID");
        soap(&self.content, "Browse", &[
            ("ObjectID", id), ("BrowseFlag", flag), ("Filter", "*"),
            ("StartingIndex", &start.to_string()), ("RequestedCount", &count.to_string()),
            ("SortCriteria", ""),
        ]).await
    }

    pub async fn browse(&self, id: &str, start: u32) -> Result<Page> {
        let xml = self.request(id, "BrowseDirectChildren", start, PAGE_SIZE).await?;
        let returned: u32 = response_field(&xml, "NumberReturned")?.parse()?;
        let total: u32 = response_field(&xml, "TotalMatches")?.parse()?;
        ensure!(returned <= PAGE_SIZE, "MediaServer exceeded requested page size");
        let next = start.checked_add(returned).filter(|next| returned > 0 && *next < total);
        let (folders, audio) = parse_entries(&response_field(&xml, "Result")?, self)?;
        ensure!(folders.len() + audio.len() <= returned as usize, "MediaServer returned inconsistent page");
        Ok(Page { folders, audio, next })
    }

    /// Re-resolve saved queue items by server object ID; do not retain expiring resource URLs.
    pub async fn audio(&self, id: &str) -> Result<Audio> {
        let xml = self.request(id, "BrowseMetadata", 0, 1).await?;
        let (_, tracks) = parse_entries(&response_field(&xml, "Result")?, self)?;
        tracks.into_iter().find(|t| t.id == id).context("MediaServer did not return this audio item")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn server() -> MediaServer {
        let xml = r#"<root><device><deviceType>urn:schemas-upnp-org:device:MediaServer:1</deviceType><friendlyName>FRITZ!Box Media Server</friendlyName><UDN>uuid:example</UDN><serviceList><service><serviceType>urn:schemas-upnp-org:service:ContentDirectory:1</serviceType><controlURL>/ContentDirectory/control</controlURL></service></serviceList></device></root>"#;
        let url = Url::parse("http://192.168.178.1:49000/MediaServerDevDesc.xml").unwrap();
        parse_server(xml, &url, Ipv4Addr::new(192,168,178,1)).unwrap()
    }
    #[test]
    fn fritz_description_and_read_only_browse() {
        let s = server();
        assert_eq!(s.name, "FRITZ!Box Media Server");
        assert_eq!(s.content.control.as_str(), "http://192.168.178.1:49000/ContentDirectory/control");
        let xml = r#"<DIDL-Lite xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/"><container id="music"><dc:title>Music &amp; Audio</dc:title></container><item id="song"><dc:title>Song</dc:title><upnp:class>object.item.audioItem.musicTrack</upnp:class><upnp:artist>Artist</upnp:artist><upnp:album>Album</upnp:album><res protocolInfo="http-get:*:audio/mpeg:*" duration="0:03:21.000">http://192.168.178.1:49200/song.mp3?a=1&amp;b=2</res></item><item id="unsafe"><dc:title>Unsafe</dc:title><upnp:class>object.item.audioItem.musicTrack</upnp:class><res protocolInfo="http-get:*:audio/mpeg:*">http://192.168.178.2/private</res></item><item id="playlist"><dc:title>Playlist</dc:title><upnp:class>object.item.audioItem</upnp:class><res protocolInfo="http-get:*:audio/x-mpegurl:*">/list.m3u</res></item></DIDL-Lite>"#;
        let (folders, audio) = parse_entries(xml, &s).unwrap();
        assert_eq!(folders[0].title, "Music & Audio");
        assert_eq!(audio.len(), 1);
        assert_eq!(audio[0].duration.as_deref(), Some("3:21"));
        assert_eq!(audio[0].url().as_str(), "http://192.168.178.1:49200/song.mp3?a=1&b=2");
    }
    #[test]
    fn relative_urls_use_the_same_address_url_base_and_soap_result_is_decoded() {
        let xml = r#"<root xmlns="urn:schemas-upnp-org:device-1-0"><URLBase>http://192.168.178.1:49200/base/</URLBase><device><deviceType>urn:schemas-upnp-org:device:MediaServer:1</deviceType><friendlyName>FRITZ!Box</friendlyName><UDN>uuid:example</UDN><serviceList><service><serviceType>urn:schemas-upnp-org:service:ContentDirectory:1</serviceType><controlURL>control</controlURL></service></serviceList></device></root>"#;
        let s = parse_server(xml, &Url::parse("http://192.168.178.1:49000/MediaServerDevDesc.xml").unwrap(), Ipv4Addr::new(192,168,178,1)).unwrap();
        assert_eq!(s.content.control.as_str(), "http://192.168.178.1:49200/base/control");
        let didl = r#"<DIDL-Lite><item id="a:b"><title>One &amp; Two</title><class>object.item.audioItem.musicTrack</class><res protocolInfo="http-get:*:audio/flac:*">file.flac</res></item></DIDL-Lite>"#;
        let soap = format!("<Envelope><Body><BrowseResponse><Result>{}</Result><NumberReturned>1</NumberReturned><TotalMatches>1</TotalMatches></BrowseResponse></Body></Envelope>", escape(didl));
        let (_, tracks) = parse_entries(&response_field(&soap, "Result").unwrap(), &s).unwrap();
        assert_eq!(tracks[0].title, "One & Two");
        assert_eq!(tracks[0].url().as_str(), "http://192.168.178.1:49200/base/file.flac");
        assert_eq!(response_field(&soap, "NumberReturned").unwrap(), "1");
    }

    #[test]
    fn rejects_foreign_services_and_renderers() {
        let s = server();
        for path in ["http://8.8.8.8:80/control", "http://192.168.178.2/control", "http://user@192.168.178.1/control"] {
            let xml = format!(r#"<root><device><deviceType>urn:schemas-upnp-org:device:MediaServer:1</deviceType><friendlyName>Server</friendlyName><UDN>uuid:test</UDN><serviceList><service><serviceType>urn:schemas-upnp-org:service:ContentDirectory:1</serviceType><controlURL>{path}</controlURL></service></serviceList></device></root>"#);
            assert!(parse_server(&xml, &s.description, s.address).is_err());
        }
    }
}
