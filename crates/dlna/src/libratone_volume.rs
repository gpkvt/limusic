//! Explicit physical-speaker volume control for Libratone Zipp groups.
//! Protocol reference: https://github.com/Chouffy/python_libratone_zipp
//! Only name/serial/volume reads and volume writes are implemented.
use super::{announced_firmware, lan_address, renderer_at, Renderer};
use anyhow::{anyhow, ensure, Context, Result};
use serde::Serialize;
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::{timeout, timeout_at, Instant};

const CONTROL_PORT: u16 = 7777;
const ZONE_PORT: u16 = 1800;
const ZONE_MULTICAST: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const REPLY_PORT: u16 = 7778;
const NOTIFICATION_PORT: u16 = 3333;
const ACK_PORT: u16 = 3334;
const VOLUME: u16 = 64;
const NAME: u16 = 90;
const SERIAL: u16 = 769;
const LIMIT: usize = 8;
const WAIT: Duration = Duration::from_secs(2);

fn packet(command: u16, write: bool, value: &[u8], nonce: u16) -> Vec<u8> {
    let mut bytes = vec![0xaa, 0xaa, if write { 2 } else { 1 }];
    bytes.extend(command.to_be_bytes());
    bytes.push(0);
    bytes.extend(nonce.to_be_bytes());
    bytes.extend((value.len() as u16).to_be_bytes());
    bytes.extend(value);
    bytes
}

fn reply(data: &[u8], command: u16, nonce: u16) -> Option<&str> {
    // Zipp replies observed on hardware echo the request nonce and set byte 5 to 1.
    // Keep accepting legacy zero-status frames, but never accept unrelated responses.
    if !valid_frame(data)
        || u16::from_be_bytes([data[3], data[4]]) != command
        || !matches!(data[5], 0 | 1)
        || u16::from_be_bytes([data[6], data[7]]) != nonce
    {
        return None;
    }
    let size = u16::from_be_bytes([data[8], data[9]]) as usize;
    if size == 0 || size > 256 || data.len() != 10 + size {
        return None;
    }
    let value = std::str::from_utf8(&data[10..]).ok()?.trim();
    (!value.is_empty() && !value.chars().any(char::is_control)).then_some(value)
}

fn valid_frame(data: &[u8]) -> bool {
    data.len() >= 10
        && data[..2] == [0xaa, 0xaa]
        && data.len() == 10 + u16::from_be_bytes([data[8], data[9]]) as usize
}

fn command_name(command: u16) -> &'static str {
    match command {
        SERIAL => "serial number request",
        NAME => "device name request",
        VOLUME => "volume request",
        _ => "request",
    }
}

fn parse_volume(value: &str) -> Option<u8> {
    value.parse::<u8>().ok().filter(|v| *v <= 100)
}

// Libratone announces physical devices separately from DLNA, including their ZoneID.
// Reference: https://loxwiki.atlassian.net/wiki/spaces/LOX/pages/1579648173
#[derive(Clone, Debug, PartialEq, Eq)]
struct ZoneAnnouncement {
    zone: String,
    name: String,
    firmware_version: Option<String>,
}

fn zone_announcement(data: &[u8], peer: IpAddr) -> Option<(Ipv4Addr, ZoneAnnouncement)> {
    let IpAddr::V4(ip) = peer else { return None };
    if !lan_address(ip) {
        return None;
    }
    let mut lines = data.split(|byte| *byte == b'\n');
    if std::str::from_utf8(lines.next()?).ok()?.trim() != "NOTIFY * HTTP/1.1" {
        return None;
    }
    let mut advertised = None;
    let mut group = None;
    let mut name = None;
    let mut alive = false;
    let mut port = false;
    for line in lines {
        let Ok(line) = std::str::from_utf8(line) else { continue };
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim_matches(|c: char| c.is_whitespace() || c == '\0');
        match key.trim().to_ascii_lowercase().as_str() {
            "ipaddr" => advertised = value.parse::<Ipv4Addr>().ok(),
            "zoneid" => group = Some(value),
            "devicename" => name = Some(value),
            "nts" => alive = value.eq_ignore_ascii_case("ssdp-alive"),
            "port" => port = value == "7777",
            _ => {}
        }
    }
    let group = group.filter(|value| !value.is_empty() && value.len() <= 256)?;
    let name = name.filter(|value| !value.is_empty() && value.len() <= 256);
    (alive && port && advertised == Some(ip)).then(|| {
        (
            ip,
            ZoneAnnouncement {
                zone: group.to_owned(),
                name: name.unwrap_or("Libratone speaker").to_owned(),
                firmware_version: announced_firmware(data),
            },
        )
    })
}

fn zone_members(
    announcements: &std::collections::BTreeMap<Ipv4Addr, ZoneAnnouncement>,
    leader: Ipv4Addr,
) -> Vec<(Ipv4Addr, String, Option<String>)> {
    let Some(first) = announcements.get(&leader) else { return Vec::new() };
    let row = |ip, announcement: &ZoneAnnouncement| {
        (ip, announcement.name.clone(), announcement.firmware_version.clone())
    };
    std::iter::once(row(leader, first))
        .chain(
            announcements
                .iter()
                .filter(|(ip, announcement)| **ip != leader && announcement.zone == first.zone)
                .map(|(ip, announcement)| row(*ip, announcement)),
        )
        .take(LIMIT)
        .collect()
}

async fn discover_zone(
    local: Ipv4Addr,
    leader: Ipv4Addr,
) -> Result<Vec<(Ipv4Addr, String, Option<String>)>> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket
        .bind(&std::net::SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, ZONE_PORT).into())
        .context("Cannot listen on Libratone UDP port 1800")?;
    // Broadcast works even when joining multicast fails on a VPN-routed host.
    let multicast = socket.join_multicast_v4(&ZONE_MULTICAST, &local);
    socket.set_nonblocking(true)?;
    let socket = UdpSocket::from_std(socket.into())?;
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut announcements = std::collections::BTreeMap::new();
    let mut buf = [0; 4096];
    let mut received = 0usize;
    while let Ok(result) = timeout_at(deadline, socket.recv_from(&mut buf)).await {
        let (len, peer) = result?;
        received += 1;
        if let Some((ip, announcement)) = zone_announcement(&buf[..len], peer.ip()) {
            if ip != local
                && local_for(ip).ok() == Some(local)
                && (announcements.len() < 128 || announcements.contains_key(&ip) || ip == leader)
            {
                announcements.insert(ip, announcement);
            }
        }
    }
    let members = zone_members(&announcements, leader);
    ensure!(
        !members.is_empty(),
        "No leader announcement on UDP 1800 ({received} datagrams, {} accepted devices; multicast: {}); check incoming LAN firewall rules for UDP 1800",
        announcements.len(),
        if multicast.is_ok() { "joined" } else { "join failed" }
    );
    Ok(members)
}

fn local_for(ip: Ipv4Addr) -> Result<Ipv4Addr> {
    ensure!(lan_address(ip), "Expected a private/link-local speaker IPv4 address");
    let route = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    route.connect((ip, CONTROL_PORT))?;
    let IpAddr::V4(local) = route.local_addr()?.ip() else {
        return Err(anyhow!("No LAN route to speaker"));
    };
    ensure!(lan_address(local) && local != ip, "Expected a physical LAN speaker");
    Ok(local)
}

struct Client {
    ip: Ipv4Addr,
    sender: UdpSocket,
    replies: UdpSocket,
    notifications: UdpSocket,
}

impl Client {
    async fn open(ip: Ipv4Addr, local: Ipv4Addr) -> Result<Self> {
        ensure!(local_for(ip)? == local, "Speaker uses a different network interface");
        // Match the reference controller's separate sender and fixed listeners.
        let sender = UdpSocket::bind((local, 0)).await?;
        let replies = UdpSocket::bind((local, REPLY_PORT))
            .await
            .context("Cannot bind Libratone reply port 7778; close other speaker controllers")?;
        let notifications = UdpSocket::bind((local, NOTIFICATION_PORT)).await.context(
            "Cannot bind Libratone notification port 3333; close other speaker controllers",
        )?;
        Ok(Self { ip, sender, replies, notifications })
    }

    async fn send(&self, command: u16, write: bool, value: &[u8]) -> Result<u16> {
        let nonce = rand::random::<u16>().max(1);
        let bytes = packet(command, write, value, nonce);
        self.sender.send_to(&bytes, (self.ip, CONTROL_PORT)).await?;
        Ok(nonce)
    }

    async fn get(&self, command: u16) -> Result<String> {
        let nonce = self.send(command, false, &[]).await?;
        let end = Instant::now() + WAIT;
        let mut result = [0; 1024];
        let mut notification = [0; 1024];
        let mut direct = [0; 1024];
        let mut received = 0usize;
        loop {
            let (len, peer, source) = timeout_at(end, async {
                tokio::select! {
                    r = self.replies.recv_from(&mut result) => r.map(|(n, p)| (n, p, 0)),
                    r = self.notifications.recv_from(&mut notification) => r.map(|(n, p)| (n, p, 1)),
                    r = self.sender.recv_from(&mut direct) => r.map(|(n, p)| (n, p, 2)),
                }
            })
            .await
            .with_context(|| {
                format!(
                    "Libratone {} did not answer {} ({} packets from speaker; allow incoming LAN UDP 7778/3333)",
                    self.ip, command_name(command), received
                )
            })??;
            if peer.ip() != IpAddr::V4(self.ip) {
                continue;
            }
            received += 1;
            let data = match source {
                0 => &result[..len],
                1 => &notification[..len],
                _ => &direct[..len],
            };
            if source == 1 && valid_frame(data) {
                let ack = packet(0, true, &[], rand::random::<u16>().max(1));
                self.sender.send_to(&ack, (self.ip, ACK_PORT)).await?;
            }
            if let Some(value) = reply(data, command, nonce) {
                return Ok(value.to_string());
            }
        }
    }

    async fn volume(&self) -> Result<u8> {
        parse_volume(&self.get(VOLUME).await?).context("Invalid speaker volume")
    }
}

#[derive(Clone, Serialize)]
pub struct MemberVolume {
    pub id: String,
    pub name: String,
    pub address: Ipv4Addr,
    pub volume: Option<u8>,
    pub firmware_version: Option<String>,
    pub error: Option<String>,
}

struct Member {
    row: MemberVolume,
    serial: Option<String>,
}

pub struct Mixer {
    udn: String,
    name: String,
    leader: Ipv4Addr,
    local: Ipv4Addr,
    members: Vec<Member>,
}

fn is_group(renderer: &Renderer) -> bool {
    renderer.manufacturer.to_ascii_lowercase().contains("libratone")
        && renderer.name.to_ascii_uppercase().starts_with("LINK ")
}

impl Mixer {
    pub fn new(renderer: &Renderer) -> Result<Self> {
        ensure!(is_group(renderer), "Select a Libratone LINK group");
        Ok(Self {
            udn: renderer.udn.clone(),
            name: renderer.name.clone(),
            leader: renderer.address,
            local: local_for(renderer.address)?,
            members: Vec::new(),
        })
    }

    pub fn matches(&self, renderer: &Renderer) -> bool {
        is_group(renderer)
            && self.udn == renderer.udn
            && self.name == renderer.name
            && self.leader == renderer.address
    }

    pub async fn validate_group(&self, renderer: &Renderer) -> Result<()> {
        ensure!(self.matches(renderer), "Group changed; reopen the mixer");
        let fresh = timeout(Duration::from_secs(3), renderer_at(renderer.description_url()))
            .await
            .context("Group description timed out")??;
        ensure!(self.matches(&fresh), "Group changed; refresh the device picker");
        ensure!(local_for(self.leader)? == self.local, "LAN interface changed; reopen the mixer");
        Ok(())
    }

    pub async fn refresh(&mut self) -> Result<Vec<MemberVolume>> {
        let (addresses, discovery_error) = match discover_zone(self.local, self.leader).await {
            Ok(addresses) => {
                let warning = (addresses.len() == 1).then(|| {
                    "Only the leader announced this zone; check incoming LAN UDP 1800 and refresh".to_owned()
                });
                (addresses, warning)
            }
            Err(error) => (vec![(self.leader, self.name.clone(), None)], Some(error.to_string())),
        };
        // Keep every advertised member visible, even if its control protocol is unavailable.
        // Rebuild the list from fresh announcements, not stale or manually entered addresses.
        self.members.clear();
        for (ip, advertised_name, firmware_version) in addresses {
            let mut member = Member {
                row: MemberVolume {
                    id: ip.to_string(),
                    name: advertised_name,
                    address: ip,
                    volume: None,
                    firmware_version,
                    error: None,
                },
                serial: None,
            };
            let result = async {
                let client = Client::open(ip, self.local).await?;
                let serial = client.get(SERIAL).await?;
                ensure!(
                    !self.members.iter().any(|m| m.serial.as_deref() == Some(serial.as_str())),
                    "Duplicate speaker identity"
                );
                member.serial = Some(serial);
                if let Ok(name) = client.get(NAME).await {
                    member.row.name = name;
                }
                member.row.volume = Some(client.volume().await?);
                Ok::<(), anyhow::Error>(())
            }
            .await;
            if let Err(error) = result {
                member.row.error = Some(error.to_string());
            }
            if ip == self.leader {
                if let Some(warning) = &discovery_error {
                    member.row.error = Some(match member.row.error.take() {
                        Some(error) => format!("{warning}; {error}"),
                        None => warning.clone(),
                    });
                }
            }
            self.members.push(member);
        }
        Ok(self.members.iter().map(|m| m.row.clone()).collect())
    }

    pub async fn set(&mut self, id: &str, volume: u8) -> Result<u8> {
        ensure!(volume <= 100, "Volume must be between 0 and 100");
        let member = self.members.iter_mut().find(|m| m.row.id == id).context("Unknown speaker")?;
        let client = Client::open(member.row.address, self.local).await?;
        let serial =
            member.serial.as_deref().context("Speaker identity unavailable; refresh first")?;
        ensure!(client.get(SERIAL).await? == serial, "Speaker identity changed");
        // No transport commands: only a physical-device volume write.
        client.send(VOLUME, true, volume.to_string().as_bytes()).await?;
        // Drop the reply socket so an immediate write acknowledgment cannot masquerade
        // as the subsequent read. Some firmware needs a short time to apply a volume.
        drop(client);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let client = Client::open(member.row.address, self.local).await?;
        let actual = client.volume().await?;
        member.row.volume = Some(actual);
        Ok(actual)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_announcements_match_full_leader_id_in_any_order() {
        let leader = Ipv4Addr::new(192, 168, 1, 42);
        let member = Ipv4Addr::new(192, 168, 1, 43);
        let other = Ipv4Addr::new(192, 168, 1, 44);
        let zone = "LINK Room_0000-X0000000-00-00000-2002_1234567890";
        let frame = format!(
            "NOTIFY * HTTP/1.1\r\nNTS: ssdp-alive\r\nPORT: 7777\r\nZoneID: {zone}\r\nIPAddr: {member}\r\nFWVersion: 891\r\n"
        );
        let mut announcements = std::collections::BTreeMap::new();
        let (ip, announcement) = zone_announcement(frame.as_bytes(), member.into()).unwrap();
        let name = announcement.name.clone();
        assert_eq!(announcement.firmware_version.as_deref(), Some("891"));
        announcements.insert(ip, announcement);
        assert!(zone_members(&announcements, leader).is_empty());
        announcements.insert(
            other,
            ZoneAnnouncement {
                zone: "LINK Room_other".to_owned(),
                name: "Other".to_owned(),
                firmware_version: Some("1570".to_owned()),
            },
        );
        announcements.insert(
            leader,
            ZoneAnnouncement {
                zone: zone.to_owned(),
                name: "Leader".to_owned(),
                firmware_version: None,
            },
        );
        assert_eq!(
            zone_members(&announcements, leader),
            vec![(leader, "Leader".to_owned(), None), (member, name, Some("891".to_owned()))]
        );
        assert_eq!(zone_announcement(frame.as_bytes(), other.into()), None);
        assert_eq!(zone_announcement(b"garbage", leader.into()), None);
    }

    #[test]
    fn wire_format_is_bounded_and_big_endian() {
        assert_eq!(packet(VOLUME, false, &[], 0x1234), [0xaa, 0xaa, 1, 0, 64, 0, 0x12, 0x34, 0, 0]);
        assert_eq!(
            packet(VOLUME, true, b"25", 0x1234),
            [0xaa, 0xaa, 2, 0, 64, 0, 0x12, 0x34, 0, 2, b'2', b'5']
        );
    }

    #[test]
    fn notification_ack_requires_a_complete_frame() {
        let data = packet(VOLUME, true, b"42", 1);
        assert!(valid_frame(&data));
        assert!(!valid_frame(&data[..9]));
        assert!(!valid_frame(&data[..11]));
        assert_eq!(command_name(SERIAL), "serial number request");
        assert_eq!(command_name(VOLUME), "volume request");
    }

    #[test]
    fn captured_zipp_serial_reply_is_accepted() {
        // Anonymized payload; header layout matches the captured hardware response.
        let mut data = packet(SERIAL, false, b"0000-X0000000-00-00000", 0x92a1);
        data[5] = 1;
        assert_eq!(reply(&data, SERIAL, 0x92a1), Some("0000-X0000000-00-00000"));
        assert_eq!(reply(&data, SERIAL, 0x60ce), None);
        assert_eq!(reply(&data, NAME, 0x92a1), None);
        data[0] = 0;
        assert_eq!(reply(&data, SERIAL, 0x92a1), None);
    }

    #[test]
    fn reject_unrelated_or_malformed_volume_replies() {
        let valid = packet(VOLUME, true, b"42", 1);
        assert_eq!(reply(&valid, VOLUME, 1).and_then(parse_volume), Some(42));
        assert_eq!(reply(&valid, SERIAL, 1), None);
        assert_eq!(reply(&valid[..11], VOLUME, 1), None);
        assert_eq!(reply(&packet(VOLUME, true, b"", 1), VOLUME, 1), None);
        assert_eq!(reply(&packet(VOLUME, true, b"101", 1), VOLUME, 1).and_then(parse_volume), None);
        assert_eq!(parse_volume("-1"), None);
        assert_eq!(parse_volume("100"), Some(100));
        assert_eq!(parse_volume("0"), Some(0));
        let mut failed = valid;
        failed[5] = 2;
        assert_eq!(reply(&failed, VOLUME, 1), None);
    }
}
