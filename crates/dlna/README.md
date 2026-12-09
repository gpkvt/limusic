# Limusic DLNA — initial Rust backend

Target: SimoHypers/limusic, master, workspace version 1.6.0-rc.2 as inspected in the GitHub repository. This is a source-only first milestone; it does not modify the existing Tauri or Svelte player. No fork was writable and Rust/Cargo is unavailable in the preparation environment. The code has not been compiled or hardware-tested yet.

## Build

From the Limusic workspace root, run `cargo test -p limusic-dlna`. The patch script adds the crate to the workspace. Cargo may update the lockfile.

## Hardware smoke test

With the SoundSpace group active:

```sh
cargo run -p limusic-dlna --example dlna -- discover --interface 192.168.42.127
```

Expected: one renderer, friendly name `LINK Bad`, leader IP `192.168.42.131`. Run discovery again after ungrouping to check both individual devices appear. Discovery uses a fresh active SSDP scan, not guessed names or IP ranges; actual SSDP advertisement behavior still needs this test. Only private/link-local IPv4 endpoints are supported in this initial implementation. Specify the WLAN interface address when a VPN is active.

Stop any previous Python HTTP server using port 8765. The previously created temporary UFW rule for the leader and port 8765 must still be present, or add it temporarily if needed. Do not disable UFW or the VPN globally.

```sh
cargo run -p limusic-dlna --example dlna -- play /tmp/dlna-test/test.mp3 --interface 192.168.42.127 --port 8765
```

If more than one renderer is discovered, append `--device 'uuid:...'` with the exact UDN from the discovery output. The CLI intentionally refuses ambiguous device selection. Ctrl+C attempts to stop only the session's own resource and closes the relay. The process must remain running during playback. Remove the temporary firewall rule after the tests if it was added for them.

If a fresh compatible MP3 is needed (the source is not modified):

```sh
mkdir -p /tmp/dlna-test
ffmpeg -hide_banner -y -i "$HOME/Music/zuhause/Barcelona.webm" \
  -map 0:a:0 -vn -sn -dn -map_metadata -1 -c:a libmp3lame \
  -b:a 192k -ar 44100 -ac 2 -id3v2_version 0 -write_xing 0 /tmp/dlna-test/test.mp3
```

## Included

- Fresh IPv4 SSDP MediaRenderer discovery and UPnP description parsing, UDN deduplication, advertised friendly names including existing groups.
- Standard AVTransport SetAVTransportURI, Play, Stop and state/position queries; SOAP faults preserve the UPnP error code, and Play only follows a successful load.
- Single-file, in-process HTTP/1.1 relay, GET/HEAD, single byte ranges, 200/206/416 responses, DLNA MP3 headers. The relay uses a random path and only accepts the selected renderer's IP. It binds the route-selected LAN address and stops when dropped. Track size is capped at 128 MiB, held in memory for this prototype. It never opens an arbitrary path supplied in an HTTP request or exposes the existing authenticated loopback proxy.
- Pause, Seek, SetVolume and SetMute methods (standard protocol, not hardware-verified).
- Unit tests for SSDP parsing, group renaming with stable UDN, endpoint restrictions, XML escaping and range calculations.

## Not yet integrated / deferred

- Existing `DevicePicker.svelte`, playback routing and queue are not changed. The actual Limusic integration needs an explicit output target, remote state polling, generation/cancellation guards, queue progression and accurate event emission instead of using mpv as a silent playback clock. Existing `src-tauri/src/audioproxy.rs` must stay loopback-only; a separate per-session LAN relay avoids leaking credentials or access to other media.
- Limusic's existing stream resolver should feed a compatible media preparation path; MP3 transcoding inside the app is not implemented here. The CLI accepts a prepared MP3 only.
- No direct YouTube URLs, autonomous playlists, or playback after notebook shutdown. External HTTP radio via a numeric IPv4 address did work on the user's hardware; hostname/DNS or endpoint differences remain unisolated.
- No passive SSDP NOTIFY listener, IPv6 or interface enumeration yet. Fresh scans must replace their prior snapshot. Real group membership is inferred from renderer exposure, not from arbitrary friendly-name prefixes. A live group change during playback requires further integration work.
- No CI or full app build has been run; report compiler errors and hardware behavior before merging. Do not treat the CLI as a finished Limusic integration.

## Discovery diagnostics and manual fallback

Use `cargo test -p limusic-dlna --lib` if rustdoc has a local shared library issue.

```sh
cargo run -p limusic-dlna --example dlna -- discover --interface 192.168.42.127 --ssdp-port 1901 --verbose
cargo run -p limusic-dlna --example dlna -- discover --location http://192.168.42.131:49152/
cargo run -p limusic-dlna --example dlna -- play /tmp/dlna-test/test.mp3 --location http://192.168.42.131:49152/ --port 8765
```

The optional fixed port is the notebook's unicast SSDP reply port, not the multicast destination port (1900). Use it to narrowly allow incoming replies if packet capture shows that the local firewall drops them. Manual location skips SSDP, not XML validation or UDN parsing.
