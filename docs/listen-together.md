# Listen Together

Synced listening with friends. Everyone streams their own audio from YouTube;
the room only relays play/pause, seeks, track changes and the queue. Rooms have
join codes and the host approves every join and every track suggestion.

Rooms run on the project's server by default. To host your own relay:

```bash
cargo run -p sync-server        # plain WebSocket on 0.0.0.0:8080
```

Front it with something that terminates TLS (Tailscale Funnel, Cloudflare
Tunnel), then paste the `wss://` URL into the Listen Together panel in the app.

[Documentation index](README.md) · [Project README](../README.md)
