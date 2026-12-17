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

mod embedded_artwork;
pub mod libratone_volume;
mod native_playlist;
mod relay;
pub use native_playlist::NativePlaylist;
pub use relay::Mp3Relay;

const SSDP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);
const TARGET: &str = "urn:schemas-upnp-org:device:MediaRenderer:1";
const MEDIA_SERVER: &str = "urn:schemas-upnp-org:device:MediaServer:1";
const MAX_XML: usize = 256 * 1024;
const MAX_LOCATIONS: usize = 64;
const DESCRIPTION_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Serialize)]
pub struct Renderer {
    pub udn: String,
    pub name: String,
    pub manufacturer: String,
    pub model: String,
    pub address: Ipv4Addr,
    pub qplay_supported: bool,
    pub firmware_version: Option<String>,
    #[serde(skip)]
    qplay: Option<Service>,
    #[serde(skip)]
    description: Url,
    #[serde(skip)]
    transport: Service,
    #[serde(skip)]
    rendering: Option<Service>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MediaServer {
    pub udn: String,
    pub name: String,
    pub address: Ipv4Addr,
    #[serde(skip)]
    directory: Service,
    #[serde(skip)]
    recovered: std::sync::Arc<
        tokio::sync::Mutex<
            Option<(Instant, BTreeMap<String, Vec<MediaEntry>>, BTreeMap<String, bool>)>,
        >,
    >,
}

#[derive(Debug, Serialize)]
pub struct MediaPage {
    pub entries: Vec<MediaEntry>,
    pub next_offset: Option<u32>,
    #[serde(skip)]
    complete: bool,
    total: u32,
    returned: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct MediaEntry {
    pub id: String,
    pub title: String,
    pub folder: bool,
    pub class: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration: Option<String>,
    #[serde(skip)]
    pub artwork: Option<String>,
    #[serde(skip)]
    audio: Option<DirectAudio>,
}

#[derive(Clone, Debug)]
struct DirectAudio {
    uri: Url,
    protocol: String,
    duration: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Discovery {
    pub renderers: Vec<Renderer>,
    pub servers: Vec<MediaServer>,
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
        .pool_max_idle_per_host(0)
        .build()?)
}

// Reuse the client configuration, not its TCP connections. Older renderer
// HTTP implementations can misbehave with persistent control connections.
async fn soap_client() -> Result<&'static Client> {
    static CLIENT: tokio::sync::OnceCell<Client> = tokio::sync::OnceCell::const_new();
    CLIENT.get_or_try_init(|| async { client() }).await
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
        let matches = if kind == "QPlay" {
            ty == "urn:schemas-tencent-com:service:QPlay:1"
        } else {
            versioned_type(&ty, "service", kind)
        };
        if !matches {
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
    parse_devices(xml, url, source)?
        .renderers
        .into_iter()
        .next()
        .context("no usable MediaRenderer in description")
}

fn parse_devices(xml: &str, url: &Url, source: Ipv4Addr) -> Result<Discovery> {
    validate_url(url, source)?;
    let doc = Document::parse(xml).context("invalid UPnP description")?;
    let base_text = value(doc.root_element(), "URLBase");
    let base = if base_text.is_empty() { url.clone() } else { url.join(&base_text)? };
    validate_url(&base, source)?;
    let mut found = Discovery::default();
    for device in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "device") {
        let kind = value(device, "deviceType");
        let name = value(device, "friendlyName");
        let udn = value(device, "UDN");
        if name.is_empty() || udn.is_empty() {
            continue;
        }
        if versioned_type(&kind, "device", "MediaServer") {
            if let Some(directory) = service(device, &base, source, "ContentDirectory") {
                found.servers.push(MediaServer {
                    udn,
                    name,
                    address: source,
                    directory,
                    recovered: Default::default(),
                });
            }
        } else if versioned_type(&kind, "device", "MediaRenderer") {
            let Some(transport) = service(device, &base, source, "AVTransport") else {
                continue;
            };
            let qplay = service(device, &base, source, "QPlay");
            found.renderers.push(Renderer {
                qplay_supported: qplay.is_some(),
                firmware_version: None,
                qplay,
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
    }
    Ok(found)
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
    parse_description(&fetch_description(client, &url, ip).await?, &url, ip)
}

async fn fetch_description(client: &Client, url: &Url, ip: Ipv4Addr) -> Result<String> {
    validate_url(url, ip)?;
    let response = client
        .get(url.clone())
        .header(reqwest::header::CONNECTION, "close")
        .timeout(DESCRIPTION_TIMEOUT)
        .send()
        .await
        .map_err(|error| anyhow!("description request to {ip} failed: {}", error.without_url()))?
        .error_for_status()
        .map_err(|error| anyhow!("description request to {ip} failed: {}", error.without_url()))?;
    limited_text(response)
        .await
        .with_context(|| format!("description response body from {ip}"))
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
    Ok(discover_devices(interface, reply_port, verbose).await?.renderers)
}

pub async fn discover_devices(
    interface: Option<Ipv4Addr>,
    reply_port: u16,
    verbose: bool,
) -> Result<Discovery> {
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
    let mut servers = BTreeMap::new();
    let mut successful = false;
    let mut errors = Vec::new();
    while let Some(scan) = scans.join_next().await {
        match scan {
            Ok((_, Ok(found))) => {
                successful = true;
                for device in found.renderers {
                    devices.insert(device.udn.clone(), device);
                }
                for server in found.servers {
                    servers.insert(server.udn.clone(), server);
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
    Ok(Discovery {
        renderers: devices.into_values().collect(),
        servers: servers.into_values().collect(),
    })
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

// The value is display-only, not an update flag or a comparable version number.
fn announced_firmware(packet: &[u8]) -> Option<String> {
    packet.split(|byte| *byte == b'\n').find_map(|line| {
        let (key, value) = std::str::from_utf8(line).ok()?.split_once(':')?;
        if !key.trim().eq_ignore_ascii_case("FWVersion") {
            return None;
        }
        let value = value.trim_matches(|c: char| c.is_whitespace() || c == '\0');
        (!value.is_empty()
            && value.len() <= 64
            && value.bytes().any(|b| b.is_ascii_digit())
            && value.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+_".contains(&b)))
        .then(|| value.to_owned())
    })
}

// Native Zipp announcements are independent of SSDP and may have no ZoneID
// when the speaker is not grouped. They are hints, not playable renderer identities.
#[cfg(target_os = "linux")]
fn libratone_announcement(packet: &[u8], peer: Ipv4Addr) -> Option<Ipv4Addr> {
    if !lan_address(peer) {
        return None;
    }
    let mut lines = packet.split(|byte| *byte == b'\n');
    if std::str::from_utf8(lines.next()?).ok()?.trim() != "NOTIFY * HTTP/1.1" {
        return None;
    }
    let mut address = None;
    let mut alive = false;
    let mut port = false;
    let mut device = false;
    for line in lines {
        let Ok(line) = std::str::from_utf8(line) else { continue };
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim_matches(|c: char| c.is_whitespace() || c == '\0');
        match key.trim().to_ascii_lowercase().as_str() {
            "ipaddr" => address = value.parse::<Ipv4Addr>().ok(),
            "nts" => alive = value.eq_ignore_ascii_case("ssdp-alive"),
            "port" => port = value == "7777",
            "deviceid" => device = !value.is_empty() && value.len() <= 128,
            _ => {}
        }
    }
    (alive && port && device && address == Some(peer)).then_some(peer)
}

#[cfg(target_os = "linux")]
fn libratone_lan_route(ip: Ipv4Addr, local: Ipv4Addr) -> bool {
    if ip == local || !lan_address(ip) {
        return false;
    }
    let Ok(route) = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else {
        return false;
    };
    route.connect((ip, 1900)).is_ok()
        && route.local_addr().ok().map(|addr| addr.ip()) == Some(std::net::IpAddr::V4(local))
}

#[cfg(target_os = "linux")]
async fn libratone_announced(
    local: Ipv4Addr,
    verbose: bool,
) -> Result<(Vec<Renderer>, BTreeMap<Ipv4Addr, String>)> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 1800).into())?;
    socket.join_multicast_v4(&Ipv4Addr::new(239, 255, 255, 250), &local)?;
    socket.set_nonblocking(true)?;
    let socket = UdpSocket::from_std(socket.into())?;
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .local_address(std::net::IpAddr::V4(local))
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .build()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buffer = [0; 4096];
    let mut firmware = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut tasks = tokio::task::JoinSet::new();
    while let Ok(result) = timeout_at(deadline, socket.recv_from(&mut buffer)).await {
        let (size, peer) = result?;
        let std::net::IpAddr::V4(ip) = peer.ip() else { continue };
        if libratone_announcement(&buffer[..size], ip).is_none()
            || !libratone_lan_route(ip, local)
            || (seen.len() >= 16 && !seen.contains(&ip))
        {
            continue;
        }
        if let Some(version) = announced_firmware(&buffer[..size]) {
            firmware.insert(ip, version);
        }
        if !seen.insert(ip) {
            continue;
        }
        let url = Url::parse(&format!("http://{ip}:49152/description.xml"))?;
        let client = client.clone();
        tasks.spawn(async move { (ip, fetch_renderer(&client, url, ip).await) });
    }
    let mut devices = Vec::new();
    while let Some(result) = tasks.join_next().await {
        match result {
            Ok((_, Ok(device)))
                if device.manufacturer.to_ascii_lowercase().contains("libratone") =>
            {
                if verbose {
                    eprintln!("DLNA announced Libratone: {} ({})", device.name, device.address);
                }
                devices.push(device);
            }
            Ok((ip, Err(error))) if verbose => {
                eprintln!("Libratone announcement from {ip}: no usable renderer: {error:#}");
            }
            _ => {}
        }
    }
    Ok((devices, firmware))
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
        if !libratone_lan_route(ip, local) {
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
) -> Result<Discovery> {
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
    // Search targeted types twice for lossy WLANs. Broad queries are a
    // compatibility fallback, not another six-response burst per device.
    for targets in [
        &[TARGET, MEDIA_SERVER, "urn:schemas-upnp-org:service:AVTransport:1",
            "urn:schemas-upnp-org:service:ContentDirectory:1"][..],
        &[TARGET, MEDIA_SERVER, "upnp:rootdevice", "ssdp:all"][..],
    ] {
        for target in targets {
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
    #[cfg(target_os = "linux")]
    let announced = interface.map(|ip| tokio::spawn(libratone_announced(ip, verbose)));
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
            let result = fetch_description(&client, &url, ip)
                .await
                .and_then(|xml| parse_devices(&xml, &url, ip));
            (ip, result)
        });
    }
    let mut devices = BTreeMap::new();
    let mut servers = BTreeMap::new();
    while let Some(result) = tasks.join_next().await {
        match result {
            Ok((_, Ok(found))) => {
                for device in found.renderers {
                    devices.insert(device.udn.clone(), device);
                }
                for server in found.servers {
                    servers.insert(server.udn.clone(), server);
                }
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
        "DLNA SSDP {local}: {packets} packets, {} unique descriptions, {} renderers, {} media servers",
        seen.len(),
        devices.len(),
        servers.len()
    );
    #[cfg(target_os = "linux")]
    if let Some(neighbors) = neighbors {
        if let Ok(found) = neighbors.await {
            for device in found {
                devices.entry(device.udn.clone()).or_insert(device);
            }
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(announced) = announced {
        match announced.await {
            Ok(Ok((found, firmware))) => {
                for device in found {
                    devices.entry(device.udn.clone()).or_insert(device);
                }
                for device in devices.values_mut() {
                    if device.manufacturer.to_ascii_lowercase().contains("libratone") {
                        device.firmware_version = firmware.get(&device.address).cloned();
                    }
                }
            }
            Ok(Err(error)) if verbose => eprintln!("Libratone announcement discovery: {error:#}"),
            Err(error) if verbose => eprintln!("Libratone announcement task: {error}"),
            _ => {}
        }
    }
    Ok(Discovery {
        renderers: devices.into_values().collect(),
        servers: servers.into_values().collect(),
    })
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
    let encoding = if service.kind == "urn:schemas-tencent-com:service:QPlay:1" {
        r#" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/""#
    } else {
        ""
    };
    let body = format!(
        r#"<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"{encoding}><s:Body><u:{action} xmlns:u="{}">{fields}</u:{action}></s:Body></s:Envelope>"#,
        service.kind
    );
    let client = soap_client().await?;
    let response = client
        .post(service.control.clone())
        .header(reqwest::header::CONNECTION, "close")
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
    let xml = limited_text(response)
        .await
        .with_context(|| format!("{action}: SOAP response body"))?;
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
    document_field(&doc, field).ok_or_else(|| anyhow!("missing {field}"))
}

fn document_field(doc: &Document<'_>, field: &str) -> Option<String> {
    Some(
        doc.descendants()
            .find(|n| n.is_element() && n.tag_name().name() == field)?
            .text()
            .unwrap_or_default()
            .to_owned(),
    )
}

impl MediaServer {
    pub async fn browse(&self, folder: &str, offset: u32) -> Result<MediaPage> {
        self.browse_library(folder, offset, 32).await
    }

    /// Read-only library browsing can ask for larger pages or for all remaining
    /// entries (RequestedCount=0). Keep the same bounded SOAP response parser.
    /// Native playlist resolution still uses browse() with its strict checks.
    pub async fn browse_library(&self, folder: &str, offset: u32, count: u32) -> Result<MediaPage> {
        ensure!(count <= 100, "invalid Browse request count");
        if folder == RECOVERED_ROOT || folder.starts_with(RECOVERED_PREFIX) {
            return self.browse_recovered(folder, offset, count, true).await;
        }
        ensure!(!folder.is_empty() && folder.len() <= 4096, "invalid folder ID");
        let xml = soap(
            &self.directory,
            "Browse",
            &[
                ("ObjectID", folder),
                ("BrowseFlag", "BrowseDirectChildren"),
                ("Filter", "*"),
                ("StartingIndex", &offset.to_string()),
                ("RequestedCount", &count.to_string()),
                ("SortCriteria", ""),
            ],
        )
        .await?;
        parse_media_page_at(&xml, self.address, offset, Some(&self.directory.control))
    }

    /// Optional ContentDirectory Search: use fixed criteria, not user-supplied
    /// expressions. A generic container search is restricted to direct children
    /// so nested album/artist folders cannot be mistaken for playlists.
    pub async fn search_playlists(
        &self,
        folder: &str,
        offset: u32,
        generic: bool,
    ) -> Result<MediaPage> {
        if folder == RECOVERED_ROOT {
            return self.browse_recovered(folder, offset, 25, true).await;
        }
        ensure!(!folder.is_empty() && folder.len() <= 4096, "invalid folder ID");
        let criteria = if generic {
            r#"upnp:class derivedfrom "object.container""#
        } else {
            r#"upnp:class derivedfrom "object.container.playlistContainer""#
        };
        let xml = soap(
            &self.directory,
            "Search",
            &[
                ("ContainerID", folder),
                ("SearchCriteria", criteria),
                ("Filter", "*"),
                ("StartingIndex", &offset.to_string()),
                ("RequestedCount", "25"),
                ("SortCriteria", ""),
            ],
        )
        .await?;
        parse_playlist_search(&xml, self.address, offset, &self.directory.control, folder, generic)
    }

    /// Index independently advertised cover images. Bounded and optional: servers
    /// without Search keep the existing metadata/embedded artwork fallback.
    pub async fn indexed_artwork(&self) -> Result<ArtworkIndex> {
        let mut index = ArtworkIndex::default();
        let mut offset = 0u32;
        for _ in 0..64 {
            let xml = soap(
                &self.directory,
                "Search",
                &[
                    ("ContainerID", "0"),
                    ("SearchCriteria", r#"upnp:class derivedfrom "object.item.imageItem""#),
                    ("Filter", "*"),
                    ("StartingIndex", &offset.to_string()),
                    ("RequestedCount", "32"),
                    ("SortCriteria", ""),
                ],
            )
            .await?;
            let (returned, total) = index.add_page(&xml, self.address)?;
            let next = offset.checked_add(returned).context("invalid image count")?;
            if next >= total {
                return Ok(index);
            }
            ensure!(next > offset, "Image search did not advance");
            offset = next;
        }
        Ok(index)
    }

    /// Prefer the container's own image, then artwork on a track from its first page.
    /// Also return a few validated track entries for a bounded embedded-art fallback.
    pub async fn folder_artwork(&self, folder: &str) -> Result<(Vec<String>, Vec<MediaEntry>)> {
        ensure!(!folder.is_empty() && folder.len() <= 4096, "invalid folder ID");
        let mut candidates = Vec::new();
        if !folder.starts_with(RECOVERED_PREFIX) {
            if let Ok(Ok(xml)) = tokio::time::timeout(
                Duration::from_secs(3),
                soap(
                    &self.directory,
                    "Browse",
                    &[
                        ("ObjectID", folder),
                        ("BrowseFlag", "BrowseMetadata"),
                        ("Filter", "*"),
                        ("StartingIndex", "0"),
                        ("RequestedCount", "0"),
                        ("SortCriteria", ""),
                    ],
                ),
            )
            .await
            {
                if let Ok(page) =
                    parse_media_page_at(&xml, self.address, 0, Some(&self.directory.control))
                {
                    if let Some(art) = page
                        .entries
                        .into_iter()
                        .find(|e| e.folder && e.id == folder)
                        .and_then(|e| e.artwork)
                    {
                        candidates.push(art);
                    }
                }
            }
        }
        // Some servers do not implement BrowseMetadata. Child artwork is still useful.
        let mut samples = Vec::new();
        let browse_samples = async {
            if folder.starts_with(RECOVERED_PREFIX) {
                self.browse_recovered(folder, 0, 32, false).await
            } else {
                self.browse(folder, 0).await
            }
        };
        if let Ok(Ok(page)) = tokio::time::timeout(Duration::from_secs(3), browse_samples).await {
            for entry in page.entries.into_iter().filter(|e| !e.folder) {
                if let Some(art) = &entry.artwork {
                    if candidates.len() < 4 && !candidates.contains(art) {
                        candidates.push(art.clone());
                    }
                }
                if samples.len() < 3
                    && entry.audio.as_ref().is_some_and(|a| {
                        matches!(
                            a.protocol.split(':').nth(2),
                            Some("audio/mpeg" | "audio/flac" | "audio/x-flac")
                        )
                    })
                {
                    samples.push(entry);
                }
            }
        }
        Ok((candidates, samples))
    }

    /// Read at most 1 MiB from a validated track, never a complete large song.
    /// Use a Range request and stop reading at the limit even if the server ignores Range.
    pub async fn embedded_artwork(
        &self,
        entry: &MediaEntry,
    ) -> Result<Option<(Vec<u8>, &'static str)>> {
        const LIMIT: usize = 1024 * 1024;
        let audio = entry.audio.as_ref().context("missing audio resource")?;
        validate_url(&audio.uri, self.address)?;
        let mut response = client()?
            .get(audio.uri.clone())
            .header(reqwest::header::RANGE, "bytes=0-1048575")
            .timeout(Duration::from_secs(3))
            .send()
            .await?;
        ensure!(matches!(response.status().as_u16(), 200 | 206), "Audio prefix request failed");
        if response.status().as_u16() == 206 {
            ensure!(
                response
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.starts_with("bytes 0-")),
                "Unexpected audio byte range"
            );
        }
        let mut bytes = Vec::new();
        while bytes.len() < LIMIT {
            let Some(chunk) = response.chunk().await? else { break };
            let remaining = LIMIT - bytes.len();
            bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            if bytes.len() >= 4 && !bytes.starts_with(b"ID3") && !bytes.starts_with(b"fLaC") {
                return Ok(None);
            }
            if let Some(image) = embedded_artwork::extract(&bytes) {
                return Ok(Some(image));
            }
        }
        Ok(embedded_artwork::extract(&bytes))
    }

    /// Fetch only a same-server image, without redirects or proxying; reject huge/non-image data.
    pub async fn download_artwork(&self, address: &str) -> Result<(Vec<u8>, &'static str)> {
        const MAX_ARTWORK: usize = 2 * 1024 * 1024;
        let url = Url::parse(address)?;
        validate_url(&url, self.address)?;
        let mut response = client()?.get(url).timeout(Duration::from_secs(3)).send().await?;
        ensure!(response.status().is_success(), "Artwork request failed");
        ensure!(
            response.content_length().is_none_or(|n| n <= MAX_ARTWORK as u64),
            "Artwork too large"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(chunk.len() <= MAX_ARTWORK - bytes.len(), "Artwork too large");
            bytes.extend_from_slice(&chunk);
        }
        let ext = artwork_extension(&bytes).context("Unsupported artwork format")?;
        Ok((bytes, ext))
    }
}

/// A directory-keyed index of server-advertised raster resources. Match complete
/// path components, not titles or basenames; never manufacture HTTP URLs.
#[derive(Default)]
pub struct ArtworkIndex {
    covers: BTreeMap<Vec<String>, (u8, String)>,
}

fn decode_path_component(value: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let mut input = value.as_bytes().iter().copied();
    while let Some(b) = input.next() {
        if b == b'%' {
            let hi = (input.next()? as char).to_digit(16)?;
            let lo = (input.next()? as char).to_digit(16)?;
            bytes.push((hi * 16 + lo) as u8);
        } else {
            bytes.push(b);
        }
    }
    let decoded = String::from_utf8(bytes).ok()?;
    if decoded.contains('/') || decoded.contains('\\') || decoded == "." || decoded == ".." {
        return None;
    }
    Some(decoded)
}

fn media_path(url: &Url, image: bool) -> Option<Vec<String>> {
    let mut parts = url.path_segments()?;
    let kind = parts.next()?;
    // The FRITZ media HTTP service wraps the original storage path in a
    // media-kind/profile prefix. For other servers use their literal path.
    if (image && kind == "IMAGE") || (!image && kind == "AUDIO") {
        let profile = parts.next()?;
        if profile.starts_with("DLNA-") {
            return parts.map(decode_path_component).collect();
        }
    }
    url.path_segments()?.map(decode_path_component).collect()
}

impl ArtworkIndex {
    fn add_page(&mut self, xml: &str, source: Ipv4Addr) -> Result<(u32, u32)> {
        let doc = Document::parse(xml)?;
        let returned =
            document_field(&doc, "NumberReturned").context("missing image count")?.parse()?;
        let total = document_field(&doc, "TotalMatches").context("missing image total")?.parse()?;
        let result = document_field(&doc, "Result").context("missing image result")?;
        if result.is_empty() {
            return Ok((returned, total));
        }
        let didl = Document::parse(&result)?;
        for node in didl.root_element().children().filter(|n| n.is_element()) {
            if !value(node, "class").starts_with("object.item.imageItem") {
                continue;
            }
            for res in node.children().filter(|n| n.is_element() && n.tag_name().name() == "res") {
                if !res.attribute("protocolInfo").is_some_and(|p| {
                    p.starts_with("http-get:")
                        && matches!(
                            p.split(':').nth(2),
                            Some("image/jpeg" | "image/png" | "image/webp")
                        )
                }) {
                    continue;
                }
                let Some(url) = res.text().and_then(|v| Url::parse(v.trim()).ok()) else {
                    continue;
                };
                if validate_url(&url, source).is_err() {
                    continue;
                }
                let Some(mut path) = media_path(&url, true) else {
                    continue;
                };
                let Some(name) = path.pop() else {
                    continue;
                };
                let rank = match name.to_ascii_lowercase().as_str() {
                    "cover.jpg" | "cover.jpeg" | "cover.png" | "cover.webp" => 0,
                    "folder.jpg" | "folder.jpeg" | "folder.png" | "folder.webp" => 1,
                    _ => continue,
                };
                if path.is_empty() || url.path().starts_with("/SCALEIMAGE/") {
                    continue;
                }
                if self.covers.get(&path).is_none_or(|(old, _)| rank < *old) {
                    self.covers.insert(path, (rank, url.to_string()));
                }
            }
        }
        Ok((returned, total))
    }

    pub fn cover(&self, entry: &MediaEntry) -> Option<String> {
        let mut path = media_path(&entry.audio.as_ref()?.uri, false)?;
        path.pop()?;
        self.covers.get(&path).map(|(_, url)| url.clone())
    }
}

const RECOVERED_ROOT: &str = "limusic-recovered-root";
const RECOVERED_PREFIX: &str = "limusic-recovered:";

fn recovered_key(entry: &MediaEntry) -> Option<String> {
    let mut path = media_path(&entry.audio.as_ref()?.uri, false)?;
    path.pop()?;
    if path.len() < 2 {
        return None;
    }
    Some(format!("{RECOVERED_PREFIX}{}", serde_json::to_string(&path).ok()?))
}

fn recovered_page(entries: Vec<MediaEntry>, offset: u32, count: u32) -> MediaPage {
    let total = entries.len() as u32;
    let limit = if count == 0 { total } else { count };
    let entries: Vec<_> = entries.into_iter().skip(offset as usize).take(limit as usize).collect();
    let returned = entries.len() as u32;
    MediaPage {
        entries,
        next_offset: (offset.saturating_add(returned) < total && returned > 0)
            .then_some(offset.saturating_add(returned)),
        complete: offset <= total,
        total,
        returned,
    }
}

impl MediaServer {
    /// Keep a live recovery index across rediscovery of the same endpoint.
    pub fn reuse_recovery_index(&mut self, previous: &Self) {
        if self.udn == previous.udn
            && self.address == previous.address
            && self.directory.control == previous.directory.control
        {
            self.recovered = previous.recovered.clone();
        }
    }

    pub async fn recovered_original_available(&self, folder: &str) -> Option<bool> {
        self.recovered.lock().await.as_ref()?.2.get(folder).copied()
    }

    async fn browse_recovered(
        &self,
        folder: &str,
        offset: u32,
        count: u32,
        resolve_original: bool,
    ) -> Result<MediaPage> {
        let mut cache = self.recovered.lock().await;
        if cache.as_ref().is_none_or(|(time, _, _)| time.elapsed() >= Duration::from_secs(1800)) {
            let mut groups: BTreeMap<String, Vec<MediaEntry>> = BTreeMap::new();
            let mut seen = HashSet::new();
            let mut cursor = 0u32;
            let mut expected = None;
            let mut finished = false;
            for _ in 0..512 {
                let xml = soap(
                    &self.directory,
                    "Search",
                    &[
                        ("ContainerID", "0"),
                        ("SearchCriteria", r#"upnp:class derivedfrom "object.item.audioItem""#),
                        ("Filter", "*"),
                        ("StartingIndex", &cursor.to_string()),
                        ("RequestedCount", "100"),
                        ("SortCriteria", ""),
                    ],
                )
                .await?;
                let page =
                    parse_media_page_at(&xml, self.address, cursor, Some(&self.directory.control))?;
                ensure!(
                    expected.is_none() || expected == Some(page.total),
                    "Audio index changed during scan; retry"
                );
                expected = Some(page.total);
                ensure!(page.total <= 51200, "Audio index exceeds recovery limit");
                for entry in page.entries {
                    let Some(audio) = &entry.audio else {
                        continue;
                    };
                    let Some(key) = recovered_key(&entry) else {
                        continue;
                    };
                    // Duplicate UPnP references to the same physical resource are not extra tracks.
                    let Some(path) = media_path(&audio.uri, false) else {
                        continue;
                    };
                    if seen.insert(path) {
                        groups.entry(key).or_default().push(entry);
                    }
                }
                let next = cursor.checked_add(page.returned).context("Invalid audio page count")?;
                if next >= page.total {
                    finished = true;
                    break;
                }
                ensure!(next > cursor, "Audio search did not advance");
                cursor = next;
            }
            ensure!(finished, "Audio recovery scan incomplete");
            for tracks in groups.values_mut() {
                tracks.sort_by(|a, b| {
                    let path = |e: &MediaEntry| {
                        e.audio.as_ref().and_then(|v| media_path(&v.uri, false)).unwrap_or_default()
                    };
                    path(a).cmp(&path(b))
                });
            }
            *cache = Some((Instant::now(), groups, BTreeMap::new()));
        }
        let (_, groups, resolved) = cache.as_mut().context("Missing recovery index")?;
        let entries = if folder == RECOVERED_ROOT {
            groups
                .keys()
                .filter_map(|id| {
                    let path: Vec<String> =
                        serde_json::from_str(id.strip_prefix(RECOVERED_PREFIX)?).ok()?;
                    let title = path.get(1..)?.join(" / ");
                    Some(MediaEntry {
                        id: id.clone(),
                        title,
                        folder: true,
                        class: "object.container.playlistContainer".into(),
                        artist: String::new(),
                        album: None,
                        duration: None,
                        artwork: None,
                        audio: None,
                    })
                })
                .collect()
        } else {
            if resolve_original && !resolved.contains_key(folder) {
                let tracks =
                    groups.get(folder).context("Recovered directory is no longer available")?;
                let original = self.original_m3u(tracks).await?;
                let found = original.is_some();
                if let Some(original) = original {
                    groups.insert(folder.to_owned(), original);
                }
                resolved.insert(folder.to_owned(), found);
            }
            groups.get(folder).context("Recovered directory is no longer available")?.clone()
        };
        Ok(recovered_page(entries, offset, count))
    }
}

fn fritz_audio_url(template: &Url, profile: &str, path: &[String]) -> Option<Url> {
    let mut parts = template.path_segments()?;
    if parts.next()? != "AUDIO" || !parts.next()?.starts_with("DLNA-") {
        return None;
    }
    let mut url = template.clone();
    url.set_query(None);
    url.path_segments_mut().ok()?.clear().extend(["AUDIO", profile]).extend(path);
    Some(url)
}

// Only relative filenames within the discovered directory are accepted. Never
// turn arbitrary URLs, absolute paths or parent traversal into HTTP requests.
fn m3u_filenames(text: &str) -> Result<Vec<(String, Option<String>)>> {
    let mut entries = Vec::new();
    let mut title = None;
    for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if line.is_empty() {
            continue;
        }
        if let Some(info) = line.strip_prefix("#EXTINF:") {
            title = info.split_once(',').map(|(_, title)| title.trim().to_owned());
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let name = line.strip_prefix("./").unwrap_or(line);
        ensure!(
            !name.is_empty()
                && !name.contains(['/', '\\', ':', '\0'])
                && name != "."
                && name != "..",
            "Unsupported non-local M3U entry"
        );
        ensure!(entries.len() < 10000, "M3U exceeds track limit");
        entries.push((name.to_owned(), title.take()));
    }
    ensure!(!entries.is_empty(), "Empty M3U");
    Ok(entries)
}

impl MediaServer {
    async fn recovery_get(&self, url: &Url, audio: bool) -> Result<Option<Vec<u8>>> {
        validate_url(url, self.address)?;
        let client = client()?;
        for attempt in 0..3 {
            let mut request = client.get(url.clone());
            if audio {
                request = request.header(reqwest::header::RANGE, "bytes=0-4095");
            }
            let response = match request.send().await {
                Ok(response) => response,
                Err(error) if attempt == 2 => return Err(error.into()),
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    continue;
                }
            };
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            ensure!(response.status().is_success(), "Media HTTP status {}", response.status());
            let mime = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            if audio {
                ensure!(
                    mime.starts_with("audio/") && !mime.contains("mpegurl"),
                    "Not an audio resource"
                );
            } else {
                ensure!(
                    mime.contains("mpegurl") || mime == "application/octet-stream",
                    "Not an M3U resource"
                );
            }
            let limit = if audio { 4096 } else { 4 * 1024 * 1024 };
            let mut response = response;
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                if audio {
                    bytes.extend_from_slice(&chunk[..chunk.len().min(limit - bytes.len())]);
                    if bytes.len() == limit {
                        break;
                    }
                } else {
                    ensure!(chunk.len() <= limit - bytes.len(), "M3U exceeds size limit");
                    bytes.extend_from_slice(&chunk);
                }
            }
            ensure!(!bytes.is_empty(), "Empty media resource");
            return Ok(Some(bytes));
        }
        unreachable!()
    }

    async fn original_m3u(&self, tracks: &[MediaEntry]) -> Result<Option<Vec<MediaEntry>>> {
        let Some(template) = tracks.first().and_then(|e| e.audio.as_ref()).map(|a| &a.uri) else {
            return Ok(None);
        };
        let Some(mut directory) = media_path(template, false) else {
            return Ok(None);
        };
        directory.pop();
        let Some(name) = directory.last().cloned() else {
            return Ok(None);
        };
        let mut original = None;
        for extension in ["m3u", "m3u8"] {
            let mut path = directory.clone();
            path.push(format!("{name}.{extension}"));
            let Some(url) = fritz_audio_url(template, "DLNA-1-0", &path) else {
                return Ok(None);
            };
            if let Some(bytes) = self.recovery_get(&url, false).await? {
                original = Some(bytes);
                break;
            }
        }
        let Some(bytes) = original else {
            return Ok(None);
        };
        let entries = m3u_filenames(std::str::from_utf8(&bytes).context("M3U is not UTF-8")?)?;
        let mut by_name: BTreeMap<String, MediaEntry> = tracks
            .iter()
            .filter_map(|entry| {
                let name = media_path(&entry.audio.as_ref()?.uri, false)?.pop()?;
                Some((name, entry.clone()))
            })
            .collect();
        let mut recovered = Vec::with_capacity(entries.len());
        for (name, title) in entries {
            if let Some(entry) = by_name.get(&name) {
                recovered.push(entry.clone());
                continue;
            }
            // Only the MP3 and M4A profiles observed on this server family
            // are synthesized. Validate the resource before exposing it.
            let (profile, mime) = if name.to_ascii_lowercase().ends_with(".mp3") {
                ("DLNA-1-0", "audio/mpeg")
            } else if name.to_ascii_lowercase().ends_with(".m4a") {
                ("DLNA-3-0", "audio/mp4")
            } else {
                anyhow::bail!("Unsupported unindexed M3U track: {name}");
            };
            let mut path = directory.clone();
            path.push(name.clone());
            let url = fritz_audio_url(template, profile, &path).context("Invalid audio path")?;
            ensure!(self.recovery_get(&url, true).await?.is_some(), "Missing M3U track: {name}");
            let entry = MediaEntry {
                id: url.to_string(),
                title: title.filter(|v| !v.is_empty()).unwrap_or_else(|| name.clone()),
                folder: false,
                class: "object.item.audioItem.musicTrack".into(),
                artist: String::new(),
                album: None,
                duration: None,
                artwork: None,
                audio: Some(DirectAudio {
                    uri: url,
                    protocol: format!("http-get:*:{mime}:*"),
                    duration: None,
                }),
            };
            by_name.insert(name, entry.clone());
            recovered.push(entry);
        }
        Ok(Some(recovered))
    }
}

fn playlist_title(title: String, class: &str) -> String {
    if !class.to_ascii_lowercase().starts_with("object.container.playlistcontainer") {
        return title;
    }
    let lower = title.to_ascii_lowercase();
    for ext in [".m3u8", ".m3u", ".pls"] {
        if lower.ends_with(ext) {
            return title[..title.len() - ext.len()].to_owned();
        }
        if let Some(pos) = lower.rfind(&format!("{ext} (")) {
            if pos > 0 {
                return title[..pos].to_owned();
            }
        }
    }
    title
}

fn artwork_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\xff\xd8\xff") {
        Some("jpg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("webp")
    } else {
        None
    }
}

fn artwork_url(raw: &str, source: Ipv4Addr, base: Option<&Url>) -> Option<String> {
    if raw.is_empty() || raw.len() > 4096 {
        return None;
    }
    let url = Url::parse(raw).ok().or_else(|| base.and_then(|base| base.join(raw).ok()))?;
    validate_url(&url, source).ok()?;
    Some(url.to_string())
}

#[cfg(test)]
fn parse_media_page(xml: &str, source: Ipv4Addr, offset: u32) -> Result<MediaPage> {
    parse_media_page_at(xml, source, offset, None)
}

fn parse_media_page_at(
    xml: &str,
    source: Ipv4Addr,
    offset: u32,
    base: Option<&Url>,
) -> Result<MediaPage> {
    let response = Document::parse(xml)?;
    let returned: u32 = document_field(&response, "NumberReturned")
        .context("missing Browse result count")?
        .parse()?;
    let total: u32 =
        document_field(&response, "TotalMatches").context("missing Browse total")?.parse()?;
    let next = offset.checked_add(returned).context("invalid Browse result count")?;
    let result = document_field(&response, "Result").context("missing Browse result")?;
    let mut entries = Vec::new();
    if !result.is_empty() {
        let didl = Document::parse(&result)?;
        for node in didl.root_element().children().filter(|node| node.is_element()) {
            let Some(id) = node.attribute("id").filter(|id| !id.is_empty() && id.len() <= 4096)
            else {
                continue;
            };
            let title = value(node, "title");
            if title.is_empty() {
                continue;
            }
            let folder = node.tag_name().name() == "container";
            let audio = if node.tag_name().name() == "item"
                && value(node, "class").starts_with("object.item.audioItem")
            {
                node.children()
                    .filter(|child| child.is_element() && child.tag_name().name() == "res")
                    .filter_map(|resource| {
                        let protocol = resource.attribute("protocolInfo")?;
                        let mut parts = protocol.splitn(4, ':');
                        if parts.next()? != "http-get" {
                            return None;
                        }
                        parts.next()?;
                        let mime = parts.next()?.to_ascii_lowercase();
                        if !mime.starts_with("audio/")
                            || mime.contains("mpegurl")
                            || mime.contains("scpls")
                        {
                            return None;
                        }
                        let uri = Url::parse(resource.text()?.trim()).ok()?;
                        validate_url(&uri, source).ok()?;
                        Some((
                            mime != "audio/mpeg",
                            DirectAudio {
                                uri,
                                protocol: protocol.to_owned(),
                                duration: resource.attribute("duration").map(str::to_owned),
                            },
                        ))
                    })
                    .min_by_key(|(other_format, _)| *other_format)
                    .map(|(_, audio)| audio)
            } else {
                None
            };
            if folder || audio.is_some() {
                let artist = value(node, "artist");
                let artist = if artist.is_empty() { value(node, "creator") } else { artist };
                let album = value(node, "album");
                let duration = audio.as_ref().and_then(|a| a.duration.clone());
                let artwork = node.children().filter(|n| n.is_element()).find_map(|n| {
                    let is_art = n.tag_name().name() == "albumArtURI"
                        || (n.tag_name().name() == "res"
                            && n.attribute("protocolInfo").is_some_and(|p| {
                                p.starts_with("http-get:")
                                    && p.split(':').nth(2).is_some_and(|m| m.starts_with("image/"))
                            }));
                    if !is_art {
                        return None;
                    }
                    artwork_url(n.text()?.trim(), source, base)
                });
                entries.push(MediaEntry {
                    id: id.to_owned(),
                    title: playlist_title(title, &value(node, "class")),
                    folder,
                    class: value(node, "class"),
                    artist,
                    album: (!album.is_empty()).then_some(album),
                    duration,
                    artwork,
                    audio,
                });
            }
        }
    }
    let complete =
        entries.len() == returned as usize && next <= total && (returned > 0 || offset == total);
    Ok(MediaPage {
        entries,
        next_offset: (returned > 0 && next < total).then_some(next),
        complete,
        total,
        returned,
    })
}

fn parse_playlist_search(
    xml: &str,
    source: Ipv4Addr,
    offset: u32,
    base: &Url,
    folder: &str,
    generic: bool,
) -> Result<MediaPage> {
    let mut page = parse_media_page_at(xml, source, offset, Some(base))?;
    let response = Document::parse(xml)?;
    let result = document_field(&response, "Result").context("missing Search result")?;
    let mut allowed = std::collections::HashSet::new();
    if !result.is_empty() {
        let didl = Document::parse(&result)?;
        for node in didl.root_element().children().filter(|n| n.is_element()) {
            if node.tag_name().name() != "container" {
                continue;
            }
            let class = value(node, "class").to_ascii_lowercase();
            let playlist = class == "object.container.playlistcontainer"
                || class.starts_with("object.container.playlistcontainer.");
            if (!generic && playlist) || (generic && node.attribute("parentID") == Some(folder)) {
                if let Some(id) = node.attribute("id") {
                    if id != folder {
                        allowed.insert(id.to_owned());
                    }
                }
            }
        }
    }
    page.entries.retain(|entry| allowed.contains(&entry.id));
    Ok(page)
}

impl MediaEntry {
    fn transport_resource(&self) -> Result<(&str, String)> {
        let audio = self.audio.as_ref().context("item has no direct audio resource")?;
        let uri = audio.uri.as_str();
        let metadata = format!(
            r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/"><item id="{}" parentID="0" restricted="1"><dc:title>{}</dc:title><upnp:class>object.item.audioItem.musicTrack</upnp:class><res protocolInfo="{}">{}</res></item></DIDL-Lite>"#,
            escape(&self.id),
            escape(&self.title),
            escape(&audio.protocol),
            escape(uri),
        );
        Ok((uri, metadata))
    }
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

    pub async fn load_server_track(&self, entry: &MediaEntry) -> Result<()> {
        let (uri, metadata) = entry.transport_resource()?;
        self.transport(
            "SetAVTransportURI",
            &[("CurrentURI", uri), ("CurrentURIMetaData", &metadata)],
        )
        .await?;
        Ok(())
    }

    pub async fn queue_server_track(&self, entry: &MediaEntry) -> Result<()> {
        let (uri, metadata) = entry.transport_resource()?;
        self.transport(
            "SetNextAVTransportURI",
            &[("NextURI", uri), ("NextURIMetaData", &metadata)],
        )
        .await?;
        Ok(())
    }

    pub async fn owns_server_track(&self, entry: &MediaEntry) -> Result<bool> {
        let audio = entry.audio.as_ref().context("item has no direct audio resource")?;
        Ok(self.current_uri().await? == audio.uri.as_str())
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

    /// Relative position and track duration from the same renderer response.
    pub async fn position_and_duration(&self) -> Result<(Option<String>, Option<String>)> {
        let xml = self.transport("GetPositionInfo", &[]).await?;
        let doc = Document::parse(&xml)?;
        Ok((document_field(&doc, "RelTime"), document_field(&doc, "TrackDuration")))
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
    pub async fn mute(&self) -> Result<bool> {
        let service =
            self.rendering.as_ref().context("renderer has no RenderingControl service")?;
        let xml = soap(service, "GetMute", &[("InstanceID", "0"), ("Channel", "Master")]).await?;
        match response_field(&xml, "CurrentMute")?.as_str() {
            "1" | "true" => Ok(true),
            "0" | "false" => Ok(false),
            _ => bail!("invalid renderer mute state"),
        }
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
    #[tokio::test]
    async fn soap_requests_close_each_control_connection() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                // Consume the headers and SOAP body before replying.
                loop {
                    let mut buf = [0; 1024];
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&buf[..n]);
                    assert!(request.len() < 8192);
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                        assert!(headers.lines().any(|line| line == "connection: close"));
                        let length: usize = headers
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .unwrap()
                            .trim()
                            .parse()
                            .unwrap();
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                let xml = "<Envelope><Body><GetTransportInfoResponse/></Body></Envelope>";
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{xml}",
                            xml.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                // A renderer may leave the socket open; the client must close it.
                let mut buf = [0; 1];
                assert_eq!(stream.read(&mut buf).await.unwrap(), 0);
            }
        });
        let service = super::Service {
            kind: "urn:schemas-upnp-org:service:AVTransport:1".into(),
            control: Url::parse(&format!("http://{address}/control")).unwrap(),
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            for _ in 0..2 {
                super::soap(&service, "GetTransportInfo", &[("InstanceID", "0")])
                    .await
                    .unwrap();
            }
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[test]
    fn original_m3u_preserves_order_duplicates_and_rejects_external_paths() {
        let parsed =
            m3u_filenames("\u{feff}#EXTM3U\n#EXTINF:12,Song B\n./B.mp3\nA.mp3\nB.mp3\n").unwrap();
        assert_eq!(
            parsed.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
            vec!["B.mp3", "A.mp3", "B.mp3"]
        );
        assert_eq!(parsed[0].1.as_deref(), Some("Song B"));
        for bad in ["../other.mp3", "https://example.com/song.mp3", "/etc/passwd", "a\\b.mp3"] {
            assert!(m3u_filenames(bad).is_err());
        }
        let template =
            Url::parse("http://192.168.42.1:49200/AUDIO/DLNA-1-0/USB/Band/a.mp3").unwrap();
        let url = fritz_audio_url(
            &template,
            "DLNA-1-0",
            &["USB".into(), "HÖMMA!".into(), "a #?.mp3".into()],
        )
        .unwrap();
        assert_eq!(media_path(&url, false).unwrap(), vec!["USB", "HÖMMA!", "a #?.mp3"]);
    }

    #[test]
    fn recovered_folder_keys_separate_directories_and_page_results() {
        let ip = Ipv4Addr::new(192, 168, 42, 1);
        let make = |path: &str| {
            let didl = format!(
                r#"<DIDL-Lite><item id="a"><title>Same title</title><class>object.item.audioItem.musicTrack</class><res protocolInfo="http-get:*:audio/mpeg:*">http://192.168.42.1:49200/AUDIO/DLNA-1-0/{path}</res></item></DIDL-Lite>"#
            );
            let xml = format!("<BrowseResponse><Result>{}</Result><NumberReturned>1</NumberReturned><TotalMatches>1</TotalMatches></BrowseResponse>", escape(&didl));
            parse_media_page(&xml, ip, 0).unwrap().entries.remove(0)
        };
        let a = make("USB/Band/Album/a.mp3");
        let b = make("USB/Band/Album/b.mp3");
        let c = make("USB/Mix/a.mp3");
        assert_eq!(recovered_key(&a), recovered_key(&b));
        assert_ne!(recovered_key(&a), recovered_key(&c));
        let page = recovered_page(vec![a, b, c], 1, 1);
        assert_eq!(page.total, 3);
        assert_eq!(page.returned, 1);
        assert_eq!(page.next_offset, Some(2));
        assert!(page.complete);
    }

    #[test]
    fn indexed_artwork_matches_decoded_directory_not_track_title() {
        let ip = Ipv4Addr::new(192, 168, 42, 1);
        let didl = r#"<DIDL-Lite>
          <item id="image"><class>object.item.imageItem.photo</class><res protocolInfo="http-get:*:image/jpeg:*">http://192.168.42.1:49200/IMAGE/DLNA-16-0/USB/Band/H%c3%96MMA!/cover.jpg</res></item>
          <item id="foreign"><class>object.item.imageItem.photo</class><res protocolInfo="http-get:*:image/jpeg:*">http://192.168.42.2/IMAGE/DLNA-16-0/USB/Other/cover.jpg</res></item>
        </DIDL-Lite>"#;
        let xml = format!("<SearchResponse><Result>{}</Result><NumberReturned>2</NumberReturned><TotalMatches>2</TotalMatches></SearchResponse>", escape(didl));
        let mut index = ArtworkIndex::default();
        assert_eq!(index.add_page(&xml, ip).unwrap(), (2, 2));
        let track = |path: &str| {
            let didl = format!(
                r#"<DIDL-Lite><item id="a"><title>Same title</title><class>object.item.audioItem.musicTrack</class><res protocolInfo="http-get:*:audio/mpeg:*">http://192.168.42.1:49200/AUDIO/DLNA-1-0/{path}/song.mp3</res></item></DIDL-Lite>"#
            );
            let xml = format!("<BrowseResponse><Result>{}</Result><NumberReturned>1</NumberReturned><TotalMatches>1</TotalMatches></BrowseResponse>", escape(&didl));
            parse_media_page(&xml, ip, 0).unwrap().entries.remove(0)
        };
        assert!(index.cover(&track("USB/Band/H%C3%96MMA!")).is_some());
        assert!(index.cover(&track("USB/Other")).is_none());
        assert!(index.cover(&track("USB/Band/Other")).is_none());
    }

    #[test]
    fn playlist_title_keeps_album_parentheses_and_ignores_non_playlists() {
        let class = "object.container.playlistContainer";
        assert_eq!(
            playlist_title(
                "Lungs (International Version).m3u (Lungs (International Version))".into(),
                class
            ),
            "Lungs (International Version)"
        );
        assert_eq!(playlist_title("Mix.m3u (Truncated folder".into(), class), "Mix");
        assert_eq!(playlist_title("Mix.m3u".into(), "object.container.storageFolder"), "Mix.m3u");
    }
    #[test]
    fn search_filters_to_playlists_or_direct_children_without_changing_server_counts() {
        let didl = r#"<DIDL-Lite>
            <container id="p" parentID="nested"><title>Playlist</title><class>object.container.playlistContainer</class></container>
            <container id="generic" parentID="root"><title>Generic folder</title><class>object.container</class></container>
            <container id="album" parentID="nested"><title>Album</title><class>object.container.album.musicAlbum</class></container>
        </DIDL-Lite>"#;
        let xml = format!("<SearchResponse><Result>{}</Result><NumberReturned>3</NumberReturned><TotalMatches>3</TotalMatches></SearchResponse>", escape(didl));
        let ip = Ipv4Addr::new(192, 168, 1, 1);
        let base = Url::parse("http://192.168.1.1/control").unwrap();
        let p = parse_playlist_search(&xml, ip, 0, &base, "root", false).unwrap();
        assert_eq!(p.returned, 3);
        assert_eq!(p.total, 3);
        assert_eq!(p.entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), vec!["p"]);
        let p = parse_playlist_search(&xml, ip, 0, &base, "root", true).unwrap();
        assert_eq!(p.entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), vec!["generic"]);
    }

    #[test]
    fn artwork_is_limited_to_the_media_server_and_raster_images() {
        let source = Ipv4Addr::new(192, 168, 42, 1);
        let base = Url::parse("http://192.168.42.1:49000/control").unwrap();
        assert_eq!(
            artwork_url("/cover.jpg", source, Some(&base)).as_deref(),
            Some("http://192.168.42.1:49000/cover.jpg")
        );
        for url in [
            "http://192.168.42.2/cover.jpg",
            "https://example.com/cover.jpg",
            "file:///etc/passwd",
            "http://name@192.168.42.1/cover.jpg",
            "",
        ] {
            assert!(artwork_url(url, source, Some(&base)).is_none());
        }
        assert_eq!(artwork_extension(b"\xff\xd8\xff"), Some("jpg"));
        assert_eq!(artwork_extension(b"\x89PNG\r\n\x1a\n"), Some("png"));
        assert_eq!(artwork_extension(b"RIFFxxxxWEBP"), Some("webp"));
        assert_eq!(artwork_extension(b"<svg></svg>"), None);
        let didl = r#"<DIDL-Lite><container id="p"><title>Playlist</title>
            <albumArtURI>http://192.168.42.2/foreign.jpg</albumArtURI>
            <albumArtURI>/local.jpg</albumArtURI></container></DIDL-Lite>"#;
        let xml = format!("<BrowseResponse><Result>{}</Result><NumberReturned>1</NumberReturned><TotalMatches>1</TotalMatches></BrowseResponse>", escape(didl));
        let page = parse_media_page_at(&xml, source, 0, Some(&base)).unwrap();
        assert_eq!(page.entries[0].artwork.as_deref(), Some("http://192.168.42.1:49000/local.jpg"));
    }

    #[test]
    fn browse_keeps_folders_and_same_host_audio_and_pages_by_returned_count() {
        let didl = r#"<DIDL-Lite>
            <container id="music"><title>Music</title></container>
            <item id="track"><title>Rock &amp; Roll</title><class>object.item.audioItem.musicTrack</class>
                <res protocolInfo="http-get:*:audio/mpeg:*">http://192.168.42.2/foreign.mp3</res>
                <res protocolInfo="http-get:*:audio/mpeg:*">http://192.168.42.1:49200/track.mp3?a=1&amp;b=2</res>
            </item>
            <item id="video"><title>Video</title><class>object.item.videoItem</class>
                <res protocolInfo="http-get:*:video/mp4:*">http://192.168.42.1/video.mp4</res>
            </item>
        </DIDL-Lite>"#;
        let soap = format!(
            "<BrowseResponse><Result>{}</Result><NumberReturned>3</NumberReturned><TotalMatches>10</TotalMatches></BrowseResponse>",
            escape(didl)
        );
        let page = parse_media_page(&soap, Ipv4Addr::new(192, 168, 42, 1), 4).unwrap();
        assert_eq!(page.next_offset, Some(7));
        assert_eq!(page.returned, 3);
        assert_eq!(page.total, 10);
        assert_eq!(page.entries.len(), 2);
        assert!(!page.complete);
        assert!(page.entries[0].folder);
        let (uri, metadata) = page.entries[1].transport_resource().unwrap();
        assert_eq!(uri, "http://192.168.42.1:49200/track.mp3?a=1&b=2");
        let metadata = Document::parse(&metadata).unwrap();
        assert_eq!(document_field(&metadata, "res").as_deref(), Some(uri));
        assert_eq!(document_field(&metadata, "title").as_deref(), Some("Rock & Roll"));
    }

    #[test]
    fn media_server_is_discovered_without_becoming_a_renderer() {
        let url = Url::parse("http://192.168.42.1:49000/MediaServerDevDesc.xml").unwrap();
        let ip = url.host_str().unwrap().parse().unwrap();
        let xml = r#"<root><device>
            <deviceType>urn:schemas-upnp-org:device:MediaServer:1</deviceType>
            <friendlyName>AVM FRITZ!Mediaserver</friendlyName><UDN>uuid:server</UDN>
            <serviceList><service>
                <serviceType>urn:schemas-upnp-org:service:ContentDirectory:1</serviceType>
                <controlURL>/upnp/control/content_directory</controlURL>
            </service></serviceList>
        </device></root>"#;
        let found = parse_devices(xml, &url, ip).unwrap();
        assert!(found.renderers.is_empty());
        assert_eq!(found.servers.len(), 1);
        assert_eq!(found.servers[0].name, "AVM FRITZ!Mediaserver");
        let foreign = xml.replace("/upnp/control/content_directory", "http://192.168.42.2/control");
        assert!(parse_devices(&foreign, &url, ip).unwrap().servers.is_empty());
    }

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
    #[cfg(target_os = "linux")]
    #[test]
    fn libratone_announcements_do_not_require_a_group() {
        let standalone = "NOTIFY * HTTP/1.1\r\nNTS: ssdp-alive\r\nDeviceName: Links\r\nDeviceID: c467b53903ac\r\nPORT: 7777\r\nIPAddr: 192.168.42.131\r\n";
        assert_eq!(libratone_announcement(standalone.as_bytes(), addr()), Some(addr()));
        let group = format!("{standalone}ZoneID: LINK Links_1234\r\n");
        assert_eq!(libratone_announcement(group.as_bytes(), addr()), Some(addr()));
        let empty_zone = format!("{standalone}ZoneID: \r\n");
        assert_eq!(libratone_announcement(empty_zone.as_bytes(), addr()), Some(addr()));
        assert!(libratone_announcement(standalone.as_bytes(), Ipv4Addr::new(192, 168, 42, 132))
            .is_none());
        for packet in [
            standalone.replace("ssdp-alive", "ssdp-byebye"),
            standalone.replace("7777", "1900"),
            standalone.replace("DeviceID:", "Unknown:"),
        ] {
            assert!(libratone_announcement(packet.as_bytes(), addr()).is_none());
        }
    }
    #[test]
    fn firmware_announcement_is_optional_and_bounded() {
        assert_eq!(announced_firmware(b"FWVersion: 891\r\n").as_deref(), Some("891"));
        assert_eq!(announced_firmware(b"fwversion: V1.2.3\0\r\n").as_deref(), Some("V1.2.3"));
        assert_eq!(announced_firmware(b"DeviceName: 891\r\n"), None);
        assert_eq!(announced_firmware(b"FWVersion: unknown\r\n"), None);
        assert_eq!(announced_firmware(b"FWVersion: <891>\r\n"), None);
        assert_eq!(announced_firmware(format!("FWVersion: {}", "1".repeat(65)).as_bytes()), None);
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
