//! Explicit physical-speaker volume control for Libratone Zipp groups.
//! Protocol reference: https://github.com/Chouffy/python_libratone_zipp
//! Only name/serial/volume reads and volume writes are implemented.
use super::{lan_address, renderer_at, Renderer};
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
fn zone_announcement(data: &[u8], peer: IpAddr) -> Option<(Ipv4Addr, String)> {
    let IpAddr::V4(ip) = peer else { return None };
    if !lan_address(ip) {
        return None;
    }
    let text = std::str::from_utf8(data).ok()?;
    let mut lines = text.lines();
    if lines.next()?.trim() != "NOTIFY * HTTP/1.1" {
        return None;
    }
    let mut advertised = None;
    let mut group = None;
    let mut alive = false;
    let mut port = false;
    for line in lines {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "ipaddr" => advertised = value.parse::<Ipv4Addr>().ok(),
            "zoneid" => group = Some(value),
            "nts" => alive = value.eq_ignore_ascii_case("ssdp-alive"),
            "port" => port = value == "7777",
            _ => {}
        }
    }
    let group = group.filter(|value| !value.is_empty() && value.len() <= 256)?;
    (alive && port && advertised == Some(ip)).then(|| (ip, group.to_owned()))
}

fn zone_members(
    announcements: &std::collections::BTreeMap<Ipv4Addr, String>,
    leader: Ipv4Addr,
) -> Vec<Ipv4Addr> {
    let Some(zone) = announcements.get(&leader) else { return Vec::new() };
    std::iter::once(leader)
        .chain(
            announcements
                .iter()
                .filter(|(ip, group)| **ip != leader && *group == zone)
                .map(|(ip, _)| *ip),
        )
        .take(LIMIT)
        .collect()
}

async fn discover_zone(local: Ipv4Addr, leader: Ipv4Addr) -> Result<Vec<Ipv4Addr>> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.bind(&std::net::SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, ZONE_PORT).into())?;
    socket.join_multicast_v4(&ZONE_MULTICAST, &local)?;
    socket.set_nonblocking(true)?;
    let socket = UdpSocket::from_std(socket.into())?;
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut announcements = std::collections::BTreeMap::new();
    let mut buf = [0; 4096];
    while let Ok(result) = timeout_at(deadline, socket.recv_from(&mut buf)).await {
        let (len, peer) = result?;
        if let Some((ip, zone)) = zone_announcement(&buf[..len], peer.ip()) {
            if ip != local
                && local_for(ip).ok() == Some(local)
                && (announcements.len() < 128 || announcements.contains_key(&ip) || ip == leader)
            {
                announcements.insert(ip, zone);
            }
        }
    }
    Ok(zone_members(&announcements, leader))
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
                    "Libratone {} did not answer {} ({} packets from speaker; check LAN UDP 7778/3333)",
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

    async fn identify(&self) -> Result<(String, String)> {
        let serial = self.get(SERIAL).await?;
        let name = self.get(NAME).await?;
        Ok((serial, name))
    }
}

#[derive(Clone, Serialize)]
pub struct MemberVolume {
    pub id: String,
    pub name: String,
    pub address: Ipv4Addr,
    pub volume: Option<u8>,
}

struct Member {
    row: MemberVolume,
    serial: String,
    automatic: bool,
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

    pub async fn add(&mut self, ip: Ipv4Addr) -> Result<()> {
        if self.members.iter().any(|m| m.row.address == ip) {
            return Ok(());
        }
        ensure!(self.members.len() < LIMIT, "Maximum eight physical speakers");
        let client = Client::open(ip, self.local).await?;
        let (serial, name) = client.identify().await?;
        ensure!(
            !self.members.iter().any(|m| m.serial == serial),
            "This speaker is already in the mixer"
        );
        let volume = client.volume().await?;
        self.members.push(Member {
            row: MemberVolume { id: ip.to_string(), name, address: ip, volume: Some(volume) },
            serial,
            automatic: false,
        });
        Ok(())
    }

    pub async fn refresh(&mut self) -> Result<Vec<MemberVolume>> {
        if !self.members.iter().any(|m| m.row.address == self.leader) {
            self.add(self.leader).await?;
        }
        // Listen only while the mixer is being refreshed; never scan arbitrary LAN hosts.
        // Match the leader's full advertised ZoneID and verify each physical speaker over UDP.
        if let Ok(addresses) = discover_zone(self.local, self.leader).await {
            if addresses.contains(&self.leader) {
                // A fresh leader announcement confirms that this discovery window is useful.
                // Keep manual entries; automatically discovered members must announce this zone.
                self.members.retain(|m| !m.automatic || addresses.contains(&m.row.address));
            }
            for address in addresses {
                if self.members.iter().any(|m| m.row.address == address) {
                    continue;
                }
                if self.add(address).await.is_ok() {
                    if let Some(member) = self.members.last_mut() {
                        member.automatic = true;
                    }
                }
            }
        }
        for member in &mut self.members {
            let result = async {
                let client = Client::open(member.row.address, self.local).await?;
                ensure!(client.get(SERIAL).await? == member.serial, "Speaker identity changed");
                client.volume().await
            }
            .await;
            member.row.volume = result.ok();
        }
        Ok(self.members.iter().map(|m| m.row.clone()).collect())
    }

    pub async fn set(&mut self, id: &str, volume: u8) -> Result<u8> {
        ensure!(volume <= 100, "Volume must be between 0 and 100");
        let member = self.members.iter_mut().find(|m| m.row.id == id).context("Unknown speaker")?;
        let client = Client::open(member.row.address, self.local).await?;
        ensure!(client.get(SERIAL).await? == member.serial, "Speaker identity changed");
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
            "NOTIFY * HTTP/1.1\r\nNTS: ssdp-alive\r\nPORT: 7777\r\nZoneID: {zone}\r\nIPAddr: {member}\r\n"
        );
        let mut announcements = std::collections::BTreeMap::new();
        let (ip, group) = zone_announcement(frame.as_bytes(), member.into()).unwrap();
        announcements.insert(ip, group);
        assert!(zone_members(&announcements, leader).is_empty());
        announcements.insert(other, "LINK Room_other".to_owned());
        announcements.insert(leader, zone.to_owned());
        assert_eq!(zone_members(&announcements, leader), vec![leader, member]);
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
