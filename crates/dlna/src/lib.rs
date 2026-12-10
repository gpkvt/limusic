//! IPv4 LAN DLNA renderer discovery, AVTransport control and a single-track MP3 relay.
//! The renderer's advertised name/UDN are authoritative: native groups need no vendor logic.
//! No Spotify protocol, external server, or arbitrary HTTP proxy.

use anyhow::{anyhow, bail, ensure, Context, Result};
use reqwest::{Client, Url};
use roxmltree::{Document, Node};
use serde::Serialize;
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::{BTreeMap, HashSet},
    net::{Ipv4Addr, SocketAddrV4},
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    time::{timeout_at, Instant},
};

mod relay;
pub use relay::Mp3Relay;
pub mod media_server;

const SSDP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);
const TARGET: &str = "urn:schemas-upnp-org:device:MediaRenderer:1";
const MAX_XML: usize = 256 * 1024;
const MAX_LOCATIONS: usize = 64;

#[derive(Clone, Debug, Serialize)]
pub struct Renderer {
    pub udn: String,
    pub name: String,
    pub manufacturer: String,
    pub model: String,
    pub address: Ipv4Addr,
    #[serde(skip)]
    description: Url,
    #[serde(skip)]
    transport: Service,
    #[serde(skip)]
    rendering: Option<Service>,
}

#[derive(Clone, Debug)]
struct Service {
    kind: String,
    control: Url,
}

fn client() -> Result<Client> {
    // LAN control must not use the application's Internet proxy or follow a redirect.
    Ok(Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(12))
        .build()?)
}

fn lan_address(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local()
}

fn validate_url(url: &Url, source: Ipv4Addr) -> Result<()> {
    ensure!(
        lan_address(source)
            && url.scheme() == "http"
            && url.host_str().and_then(|host| host.parse::<Ipv4Addr>().ok()) == Some(source)
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "unsafe or unsupported renderer URL"
    );
    Ok(())
}

fn location(packet: &[u8]) -> Option<Url> {
    let mut lines = std::str::from_utf8(packet).ok()?.lines();
    let mut status = lines.next()?.split_whitespace();
    if !status.next()?.starts_with("HTTP/") || status.next()? != "200" {
        return None;
    }
    lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("location"))
        .and_then(|(_, value)| Url::parse(value.trim()).ok())
}

fn child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|n| n.is_element() && n.tag_name().name() == name)
}

fn value(node: Node<'_, '_>, name: &str) -> String {
    child(node, name).and_then(|n| n.text()).unwrap_or_default().trim().to_owned()
}

fn versioned_type(value: &str, category: &str, kind: &str) -> bool {
    let prefix = format!("urn:schemas-upnp-org:{category}:{kind}:");
    value.strip_prefix(&prefix).and_then(|v| v.parse::<u32>().ok()).is_some_and(|v| v >= 1)
}

fn service(device: Node<'_, '_>, base: &Url, source: Ipv4Addr, kind: &str) -> Option<Service> {
    let list = child(device, "serviceList")?;
    for node in list.children().filter(|n| n.is_element() && n.tag_name().name() == "service") {
        let ty = value(node, "serviceType");
        if !versioned_type(&ty, "service", kind) {
            continue;
        }
        let path = value(node, "controlURL");
        if path.is_empty() {
            continue;
        }
        if let Ok(url) = base.join(&path) {
            if validate_url(&url, source).is_ok() {
                return Some(Service { kind: ty, control: url });
            }
        }
    }
    None
}

fn parse_description(xml: &str, url: &Url, source: Ipv4Addr) -> Result<Renderer> {
    validate_url(url, source)?;
    let doc = Document::parse(xml).context("invalid UPnP description")?;
    let base_text = value(doc.root_element(), "URLBase");
    let base = if base_text.is_empty() { url.clone() } else { url.join(&base_text)? };
    validate_url(&base, source)?;
    for device in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "device") {
        if !versioned_type(&value(device, "deviceType"), "device", "MediaRenderer") {
            continue;
        }
        let name = value(device, "friendlyName");
        let udn = value(device, "UDN");
        if name.is_empty() || udn.is_empty() {
            continue;
        }
        let Some(transport) = service(device, &base, source, "AVTransport") else {
            continue;
        };
        return Ok(Renderer {
            name,
            udn,
            address: source,
            manufacturer: value(device, "manufacturer"),
            model: value(device, "modelDescription"),
            description: url.clone(),
            transport,
            rendering: service(device, &base, source, "RenderingControl"),
        });
    }
    bail!("no usable MediaRenderer in description")
}

async fn limited_text(mut response: reqwest::Response) -> Result<String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(bytes.len() + chunk.len() <= MAX_XML, "oversized UPnP response");
        bytes.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8(bytes)?)
}

/// Load a renderer from a known description URL, without SSDP. Only private IPv4 HTTP
/// endpoints are accepted, with the same restrictions as discovered renderers.
pub async fn renderer_at(url: &str) -> Result<Renderer> {
    let url = Url::parse(url)?;
    let ip: Ipv4Addr = url.host_str().context("missing renderer host")?.parse()?;
    fetch_renderer(&client()?, url, ip).await
}

async fn fetch_renderer(client: &Client, url: Url, ip: Ipv4Addr) -> Result<Renderer> {
    validate_url(&url, ip)?;
    let response = client
        .get(url.clone())
        .send()
        .await
        .map_err(|error| anyhow!("description request to {ip} failed: {}", error.without_url()))?
        .error_for_status()
        .map_err(|error| anyhow!("description request to {ip} failed: {}", error.without_url()))?;
    parse_description(&limited_text(response).await?, &url, ip)
}

/// Fresh SSDP scan, replacing the previous snapshot. IPv4 LAN only.
pub async fn discover(interface: Option<Ipv4Addr>) -> Result<Vec<Renderer>> {
    discover_with_options(interface, 0, false).await
}

/// Linux: enumerate active physical LAN interfaces, avoiding point-to-point VPNs and
/// virtual container adapters. Explicit interface overrides remain available for bridges.
#[cfg(target_os = "linux")]
fn lan_interfaces() -> Result<Vec<Ipv4Addr>> {
    let mut list = std::ptr::null_mut();
    // getifaddrs owns a linked list until freeifaddrs; copy only IPv4 addresses out.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    struct Interfaces(*mut libc::ifaddrs);
    impl Drop for Interfaces {
        fn drop(&mut self) {
            unsafe { libc::freeifaddrs(self.0) };
        }
    }
    let _guard = Interfaces(list);
    let mut ips = Vec::new();
    let mut entry = list;
    while !entry.is_null() {
        let iface = unsafe { &*entry };
        entry = iface.ifa_next;
        let required =
            (libc::IFF_UP | libc::IFF_RUNNING | libc::IFF_MULTICAST | libc::IFF_BROADCAST) as u32;
        let excluded = (libc::IFF_LOOPBACK | libc::IFF_POINTOPOINT) as u32;
        if iface.ifa_flags & required != required
            || iface.ifa_flags & excluded != 0
            || iface.ifa_addr.is_null()
            || iface.ifa_name.is_null()
        {
            continue;
        }
        if unsafe { (*iface.ifa_addr).sa_family } as i32 != libc::AF_INET {
            continue;
        }
        let name = unsafe { std::ffi::CStr::from_ptr(iface.ifa_name) }.to_string_lossy();
        let sysfs = std::path::Path::new("/sys/class/net").join(name.as_ref());
        if !sysfs.join("device").exists() && !sysfs.join("bridge").exists() {
            continue;
        }
        if name == "docker0" || name.starts_with("br-") {
            continue;
        }
        let addr = unsafe { &*iface.ifa_addr.cast::<libc::sockaddr_in>() };
        let ip = Ipv4Addr::from(addr.sin_addr.s_addr.to_ne_bytes());
        if lan_address(ip) {
            ips.push(ip);
        }
    }
    ips.sort_unstable();
    ips.dedup();
    ips.truncate(8);
    Ok(ips)
}

#[cfg(not(target_os = "linux"))]
fn lan_interfaces() -> Result<Vec<Ipv4Addr>> {
    Ok(Vec::new())
}

/// Use a fixed reply port if a firewall requires an explicit inbound UDP rule.
/// Search multiple standard targets because not all renderers answer a device-type query.
pub async fn discover_with_options(
    interface: Option<Ipv4Addr>,
    reply_port: u16,
    verbose: bool,
) -> Result<Vec<Renderer>> {
    if let Some(ip) = interface {
        return discover_on(Some(ip), reply_port, verbose).await;
    }
    let ips = match lan_interfaces() {
        Ok(ips) => ips,
        Err(error) => {
            eprintln!("DLNA: cannot enumerate LAN interfaces: {error:#}; using default route");
            Vec::new()
        }
    };
    if ips.is_empty() {
        return discover_on(None, reply_port, verbose).await;
    }
    let mut scans = tokio::task::JoinSet::new();
    for ip in ips {
        scans.spawn(async move { (ip, discover_on(Some(ip), reply_port, verbose).await) });
    }
    let mut devices = BTreeMap::new();
    let mut successful = false;
    let mut errors = Vec::new();
    while let Some(scan) = scans.join_next().await {
        match scan {
            Ok((_, Ok(found))) => {
                successful = true;
                for device in found {
                    devices.insert(device.udn.clone(), device);
                }
            }
            Ok((ip, Err(error))) => errors.push(format!("{ip}: {error:#}")),
            Err(error) => errors.push(error.to_string()),
        }
    }
    for error in &errors {
        eprintln!("DLNA discovery: {error}");
    }
    ensure!(successful, "all LAN discovery scans failed: {}", errors.join("; "));
    Ok(devices.into_values().collect())
}

// Linux's existing ARP table provides a small list of already-contacted LAN peers.
// No subnet sweep, hostname lookup, or arbitrary port scan is needed.
#[cfg(target_os = "linux")]
fn neighbor_candidates(table: &str, local: Ipv4Addr) -> Vec<Ipv4Addr> {
    let mut peers = Vec::new();
    for line in table.lines().skip(1) {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() != 6 || fields[2] != "0x2" {
            continue;
        }
        let Ok(ip) = fields[0].parse::<Ipv4Addr>() else {
            continue;
        };
        if !lan_address(ip) || ip == local || peers.contains(&ip) {
            continue;
        }
        peers.push(ip);
    }
    peers
}

#[cfg(target_os = "linux")]
async fn libratone_neighbors(local: Ipv4Addr, verbose: bool) -> Vec<Renderer> {
    let Ok(table) = std::fs::read_to_string("/proc/net/arp") else {
        return Vec::new();
    };
    let Ok(client) = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .local_address(std::net::IpAddr::V4(local))
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .build()
    else {
        return Vec::new();
    };
    let mut tasks = tokio::task::JoinSet::new();
    for ip in neighbor_candidates(&table, local) {
        // Only peers reached from this LAN interface, never the default VPN route.
        let Ok(route) = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else {
            continue;
        };
        if route.connect((ip, 1900)).is_err()
            || route.local_addr().ok().map(|addr| addr.ip()) != Some(std::net::IpAddr::V4(local))
        {
            continue;
        }
        if tasks.len() >= 16 {
            break;
        }
        let url =
            Url::parse(&format!("http://{ip}:49152/description.xml")).expect("numeric LAN URL");
        let client = client.clone();
        tasks.spawn(async move { fetch_renderer(&client, url, ip).await });
    }
    let mut devices = Vec::new();
    while let Some(result) = tasks.join_next().await {
        if let Ok(Ok(device)) = result {
            // This fallback uses the Libratone description endpoint; never invent a group
            // or advertise a non-DLNA device based on its address alone.
            if device.manufacturer.to_ascii_lowercase().contains("libratone") {
                if verbose {
                    eprintln!(
                        "DLNA direct Libratone description: {} ({})",
                        device.name, device.address
                    );
                }
                devices.push(device);
            }
        }
    }
    devices
}

async fn discover_on(
    interface: Option<Ipv4Addr>,
    reply_port: u16,
    verbose: bool,
) -> Result<Vec<Renderer>> {
    if let Some(ip) = interface {
        ensure!(lan_address(ip), "expected LAN IPv4 address");
    }
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket
        .bind(&SocketAddrV4::new(interface.unwrap_or(Ipv4Addr::UNSPECIFIED), reply_port).into())?;
    if let Some(ip) = interface {
        socket.set_multicast_if_v4(&ip)?;
    }
    socket.set_multicast_ttl_v4(2)?;
    socket.set_nonblocking(true)?;
    let socket = UdpSocket::from_std(socket.into())?;
    let local = socket.local_addr()?;
    eprintln!("DLNA SSDP socket: {local}");
    for _ in 0..2 {
        for target in
            [TARGET, "urn:schemas-upnp-org:service:AVTransport:1", "upnp:rootdevice", "ssdp:all"]
        {
            let message = format!("M-SEARCH * HTTP/1.1\r\nHOST: {SSDP}\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {target}\r\n\r\n");
            socket.send_to(message.as_bytes(), SSDP).await?;
            if verbose {
                eprintln!("Sent M-SEARCH: {target}");
            }
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let end = Instant::now() + Duration::from_secs(5);
    let mut buffer = [0u8; 8192];
    let mut seen = HashSet::new();
    let mut tasks = tokio::task::JoinSet::new();
    let client = client()?;
    #[cfg(target_os = "linux")]
    let neighbors = interface.map(|ip| tokio::spawn(libratone_neighbors(ip, verbose)));
    let mut packets = 0usize;
    while let Ok(result) = timeout_at(end, socket.recv_from(&mut buffer)).await {
        let (size, peer) = result?;
        packets += 1;
        let std::net::IpAddr::V4(ip) = peer.ip() else {
            continue;
        };
        let Some(url) = location(&buffer[..size]) else {
            if verbose {
                eprintln!("SSDP from {peer}: no usable LOCATION");
            }
            continue;
        };
        if let Err(error) = validate_url(&url, ip) {
            if verbose {
                eprintln!("SSDP from {peer}: rejected LOCATION: {error}");
            }
            continue;
        }
        if seen.len() >= MAX_LOCATIONS || !seen.insert(url.clone()) {
            continue;
        }
        if verbose {
            eprintln!("SSDP from {peer}: fetching {url}");
        }
        let client = client.clone();
        tasks.spawn(async move {
            let result = fetch_renderer(&client, url, ip).await;
            (ip, result)
        });
    }
    let mut devices = BTreeMap::new();
    while let Some(result) = tasks.join_next().await {
        match result {
            Ok((_, Ok(device))) => {
                devices.insert(device.udn.clone(), device);
            }
            Ok((ip, Err(error))) => {
                if verbose {
                    eprintln!("Description from {ip}: {error:#}");
                }
            }
            Err(error) => {
                if verbose {
                    eprintln!("Description task failed: {error}");
                }
            }
        }
    }
    eprintln!(
        "DLNA SSDP {local}: {packets} packets, {} unique descriptions, {} renderers",
        seen.len(),
        devices.len()
    );
    #[cfg(target_os = "linux")]
    if let Some(neighbors) = neighbors {
        if let Ok(found) = neighbors.await {
            for device in found {
                devices.entry(device.udn.clone()).or_insert(device);
            }
        }
    }
    Ok(devices.into_values().collect())
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn mp3_metadata(uri: &str) -> String {
    format!(
        r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/"><item id="0" parentID="-1" restricted="1"><dc:title>Limusic</dc:title><upnp:class>object.item.audioItem.musicTrack</upnp:class><res protocolInfo="http-get:*:audio/mpeg:DLNA.ORG_PN=MP3;DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000">{}</res></item></DIDL-Lite>"#,
        escape(uri)
    )
}

async fn soap(service: &Service, action: &str, arguments: &[(&str, &str)]) -> Result<String> {
    let mut fields = String::new();
    for (key, val) in arguments {
        fields.push_str(&format!("<{key}>{}</{key}>", escape(val)));
    }
    let body = format!(
        r#"<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><u:{action} xmlns:u="{}">{fields}</u:{action}></s:Body></s:Envelope>"#,
        service.kind
    );
    let response = client()?
        .post(service.control.clone())
        .header("Content-Type", "text/xml; charset=utf-8")
        .header("SOAPAction", format!("\"{}#{action}\"", service.kind))
        .body(body)
        .send()
        .await
        .map_err(|error| {
            anyhow!(
                "{action} to {}:{} failed: {}",
                service.control.host_str().unwrap_or("speaker"),
                service.control.port_or_known_default().unwrap_or(80),
                error.without_url()
            )
        })?;
    let status = response.status();
    let xml = limited_text(response).await?;
    let document = Document::parse(&xml).context("invalid SOAP response")?;
    if let Some(fault) =
        document.descendants().find(|n| n.is_element() && n.tag_name().name() == "Fault")
    {
        let error =
            fault.descendants().find(|n| n.is_element() && n.tag_name().name() == "UPnPError");
        let details = error
            .map(|n| format!("{} {}", value(n, "errorCode"), value(n, "errorDescription")))
            .unwrap_or_else(|| "SOAP fault".into());
        bail!("{action}: HTTP {status}, {details}");
    }
    ensure!(status.is_success(), "{action}: HTTP {status}");
    let expected = format!("{action}Response");
    ensure!(
        document.descendants().any(|n| n.is_element() && n.tag_name().name() == expected.as_str()),
        "missing {expected}"
    );
    Ok(xml)
}

fn response_field(xml: &str, field: &str) -> Result<String> {
    let doc = Document::parse(xml)?;
    Ok(doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == field)
        .ok_or_else(|| anyhow!("missing {field}"))?
        .text()
        .unwrap_or_default()
        .to_owned())
}

impl Renderer {
    /// Validated numeric LAN description URL for rechecking a previously discovered device.
    pub fn description_url(&self) -> &str {
        self.description.as_str()
    }

    async fn transport(&self, action: &str, args: &[(&str, &str)]) -> Result<String> {
        let mut fields = vec![("InstanceID", "0")];
        fields.extend_from_slice(args);
        soap(&self.transport, action, &fields).await
    }

    /// Verified sequence on Libratone: set the HTTP MP3 URI, then play only if accepted.
    pub async fn load(&self, uri: &str) -> Result<()> {
        self.transport("SetAVTransportURI", &[("CurrentURI", uri), ("CurrentURIMetaData", "")])
            .await?;
        Ok(())
    }
    /// Standard DIDL-Lite metadata for a finite MP3, for renderers requiring a resource descriptor.
    pub async fn load_mp3(&self, uri: &str) -> Result<()> {
        let metadata = mp3_metadata(uri);
        self.transport(
            "SetAVTransportURI",
            &[("CurrentURI", uri), ("CurrentURIMetaData", &metadata)],
        )
        .await?;
        Ok(())
    }
    pub async fn play(&self) -> Result<()> {
        self.transport("Play", &[("Speed", "1")]).await?;
        Ok(())
    }
    pub async fn pause(&self) -> Result<()> {
        self.transport("Pause", &[]).await?;
        Ok(())
    }
    pub async fn stop(&self) -> Result<()> {
        self.transport("Stop", &[]).await?;
        Ok(())
    }
    pub async fn state(&self) -> Result<String> {
        response_field(&self.transport("GetTransportInfo", &[]).await?, "CurrentTransportState")
    }
    pub async fn current_uri(&self) -> Result<String> {
        response_field(&self.transport("GetMediaInfo", &[]).await?, "CurrentURI")
    }
    pub async fn position(&self) -> Result<String> {
        response_field(&self.transport("GetPositionInfo", &[]).await?, "RelTime")
    }
    /// Standard UPnP commands below are implemented, but not yet tested on the user's hardware.
    pub async fn seek(&self, seconds: u64) -> Result<()> {
        let time = format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60);
        self.transport("Seek", &[("Unit", "REL_TIME"), ("Target", &time)]).await?;
        Ok(())
    }
    pub async fn volume(&self) -> Result<u8> {
        let service =
            self.rendering.as_ref().context("renderer has no RenderingControl service")?;
        let xml = soap(service, "GetVolume", &[("InstanceID", "0"), ("Channel", "Master")]).await?;
        let volume: u8 = response_field(&xml, "CurrentVolume")?.parse()?;
        ensure!(volume <= 100, "invalid renderer volume");
        Ok(volume)
    }
    pub async fn set_volume(&self, percent: u8) -> Result<()> {
        ensure!(percent <= 100, "volume must be between 0 and 100");
        let service =
            self.rendering.as_ref().context("renderer has no RenderingControl service")?;
        soap(
            service,
            "SetVolume",
            &[("InstanceID", "0"), ("Channel", "Master"), ("DesiredVolume", &percent.to_string())],
        )
        .await?;
        Ok(())
    }
    pub async fn set_mute(&self, muted: bool) -> Result<()> {
        let service =
            self.rendering.as_ref().context("renderer has no RenderingControl service")?;
        soap(
            service,
            "SetMute",
            &[
                ("InstanceID", "0"),
                ("Channel", "Master"),
                ("DesiredMute", if muted { "1" } else { "0" }),
            ],
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const XML: &str = r#"<root xmlns="urn:schemas-upnp-org:device-1-0"><device><deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType><friendlyName>LINK Bad &amp; Links</friendlyName><UDN>uuid:leader</UDN><manufacturer>Libratone</manufacturer><modelDescription>Libratone Zipp</modelDescription><serviceList><service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType><controlURL>/upnp/control/rendertransport1</controlURL></service></serviceList></device></root>"#;
    fn addr() -> Ipv4Addr {
        Ipv4Addr::new(192, 168, 42, 131)
    }
    #[test]
    fn name_and_udn_are_authoritative() {
        let url = Url::parse("http://192.168.42.131:49152/").unwrap();
        let group = parse_description(XML, &url, addr()).unwrap();
        let standalone =
            parse_description(&XML.replace("LINK Bad &amp; Links", "Links"), &url, addr()).unwrap();
        assert_eq!(group.name, "LINK Bad & Links");
        assert_eq!(group.udn, standalone.udn);
        assert_eq!(group.description_url(), url.as_str());
        assert_eq!(
            group.transport.control.as_str(),
            "http://192.168.42.131:49152/upnp/control/rendertransport1"
        );
    }
    #[test]
    fn reject_other_hosts_and_credentials() {
        for value in [
            "http://192.168.42.132/",
            "http://127.0.0.1/",
            "http://user:pass@192.168.42.131/",
            "https://192.168.42.131/",
            "http://example.com/",
        ] {
            assert!(validate_url(&Url::parse(value).unwrap(), addr()).is_err());
        }
        let url = Url::parse("http://192.168.42.131:49152/").unwrap();
        assert!(parse_description(
            &XML.replace("/upnp/control/rendertransport1", "http://192.168.42.132/control"),
            &url,
            addr()
        )
        .is_err());
    }
    #[test]
    fn ssdp_case_insensitive_location() {
        assert_eq!(
            location(b"HTTP/1.1 200 OK\r\nLoCaTiOn: http://192.168.42.131:49152/\r\n\r\n")
                .unwrap()
                .host_str(),
            Some("192.168.42.131")
        );
        assert!(location(b"NOTIFY * HTTP/1.1\r\nLOCATION: http://192.168.42.131/\r\n").is_none());
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn neighbor_candidates_ignore_incomplete_and_duplicate_entries() {
        let table = "IP address HW type Flags HW address Mask Device\n192.168.42.131 0x1 0x2 aa:bb:cc:dd:ee:ff * wlan0\n192.168.42.132 0x1 0x0 00:00:00:00:00:00 * wlan0\n192.168.42.131 0x1 0x2 aa:bb:cc:dd:ee:ff * wlan0\n192.168.42.127 0x1 0x2 aa:bb:cc:dd:ee:ff * wlan0\n8.8.8.8 0x1 0x2 aa:bb:cc:dd:ee:ff * wlan0";
        assert_eq!(neighbor_candidates(table, Ipv4Addr::new(192, 168, 42, 127)), vec![addr()]);
    }
    #[test]
    fn mp3_metadata_is_valid_and_preserves_resource_uri() {
        let uri = "http://192.168.42.127:8765/test.mp3?a=1&b=2";
        let metadata = mp3_metadata(uri);
        let doc = Document::parse(&metadata).unwrap();
        let res = doc.descendants().find(|n| n.has_tag_name("res")).unwrap();
        assert_eq!(res.text(), Some(uri));
        assert!(res.attribute("protocolInfo").unwrap().contains("audio/mpeg:DLNA.ORG_PN=MP3"));
    }
    #[test]
    fn escape_uri() {
        assert_eq!(escape("http://a/b?x=1&y=<2>"), "http://a/b?x=1&amp;y=&lt;2&gt;");
    }
}
