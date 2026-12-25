# Susurro

A modern Mumble client in Rust: a desktop app (Tauri + Svelte) and a web version that use the same interface.
It works with standard Mumble servers (1.3 to 1.6). You do not need to install anything on the server.

<p align="center">
  <img src="docs/screenshots/chat-dark.png" alt="Channel chat in the dark theme, with a mention, a link and an unread private message" width="760">
</p>
<p align="center">
  <img src="docs/screenshots/private-light.png" alt="Private conversation in the light theme, with the volume of the person, whisper and the microphone settings" width="560">
  <img src="docs/screenshots/phone-drawer.png" alt="Phone layout with the channel drawer open" width="190">
</p>

## Structure

| Folder | Role |
|---|---|
| `crates/core` | Mumble session (with [`mumble-client-protocol`](https://crates.io/crates/mumble-client-protocol)), `Command`/`Update` as JSON, desktop audio (feature `audio`: cpal + Opus) |
| `crates/desktop` | Tauri app: commands (`connect`, `send`, `set_audio`, `test_mic`…) and the `update` event |
| `crates/gateway` | Web server: serves the UI and connects each browser WebSocket to one Mumble session |
| `crates/cli` | Terminal client to test the core |
| `ui/` | Shared Svelte 5 interface; it selects Tauri IPC or WebSocket by itself |

## Development

```sh
pnpm install
pnpm tauri dev                                    # desktop app
pnpm build && cargo run -p susurro-gateway        # web version on http://localhost:8080
cargo run -p susurro-cli -- <host> [port] [name]  # terminal client
```

Test server:

```sh
docker run -d --rm --name susurro-test -p 64738:64738/tcp -p 64738:64738/udp mumblevoip/mumble-server:v1.6.1001-0
```

## Web version

The gateway reads its settings from environment variables only (no config file, no command-line options):

- `SUSURRO_SERVER`: the only Mumble server that users can connect to, `host:port` (default `localhost:64738`).
- `SUSURRO_LISTEN`: HTTP address (default `0.0.0.0:8080`).
- `SUSURRO_UI`: folder of the built UI (default `ui-dist`; `/ui-dist` in the Docker image).
- `SUSURRO_PASSWORD`: access password of the Mumble server, if it has one (default: none). Users never see it.

Each user picks only a name. Everything else (audio devices, volumes, history, client certificate) stays in the
browser's local storage. The desktop app uses no environment variables: the server is typed in the app, or picked
from the servers that announce themselves on the local network (mDNS `_mumble._tcp`, as the official client does).
Its login screen also has a field for the server password; the app keeps it in its local storage.

Browsers allow the microphone only over HTTPS (or on `localhost`). Put a TLS reverse proxy in front of the gateway,
with WebSocket support on `/ws`.

### Docker

```sh
docker run -d --name susurro -p 8080:8080 -e SUSURRO_SERVER=mumble.example.org:64738 ghcr.io/sebaplaza/susurro:latest
```

The image (about 12 MB) holds only the static gateway and the UI. Build it yourself with `docker build -t susurro .`.

### Deployment without Docker (Alpine LXC)

1. Take `susurro-gateway-<version>-linux-x86_64.tar.gz` from the [releases](https://github.com/sebaplaza/susurro/releases),
   or build the static binary: `docker run --rm -v $PWD:/src -w /src -e CARGO_TARGET_DIR=/src/target/alpine rust:1-alpine sh -c "apk add musl-dev gcc g++ make cmake perl && cargo build --release -p susurro-gateway"`.
2. Copy the binary and `ui-dist/` to `/opt/susurro`. Copy `deploy/alpine/susurro.initd` and `susurro.confd`
   to `/etc/init.d/susurro` and `/etc/conf.d/susurro`.
3. Create the user `susurro`, then run `rc-update add susurro default` and `rc-service susurro start`.
4. TLS reverse proxy: see `deploy/Caddyfile.example`.

The binary is static, so the same steps work on any Linux host: use a systemd unit in place of the OpenRC files.

## Certificates

Mumble servers use self-signed certificates. Susurro accepts the certificate on the first connection
and keeps its SHA-256 fingerprint for each server. If the fingerprint changes, the UI asks for a confirmation.

Susurro also makes a client certificate on the first connection, one for each server and name, and keeps it
(localStorage). "Reservar mi nombre" registers the name on the server: after that, only this browser or app
can use the name. Clearing the site data loses the certificate, and then the name, until a server admin
removes the registration.

To use a registered name on another device: click "Exportar identidad" (it copies the certificate and
downloads `susurro-<name>.pem`), then on the other device open "Importa tu identidad" on the login screen.
The file holds the private key: keep it like a password.

## Audio

- Noise suppression: RNNoise (`nnnoiseless` on desktop, `@jitsi/rnnoise-wasm` on web). You can turn it off in the microphone panel.
- Voice activation is always on (no push-to-talk). RNNoise gives the speech probability;
  sending stays open 300 ms after the last speech. The microphone button stops sending.
- Voice sensitivity: a slider in the microphone panel.
- Microphone test: you hear yourself 1 s later, and nothing goes to the server.
- Whisper: in a private conversation, the "Susurrar" button sends your voice to that person only.
- Volume for each person: a slider in the private conversation, kept by name and by server.
- Alert sounds (join, leave, message) and a browser notification when the tab is hidden.
  You can turn the sounds off in the output panel.

## Chat

- One history for each channel. `http(s)` links open in a new tab; common smileys become emoji.
- `@name` mentions: the line is highlighted and a different sound plays. `Tab` completes the name.
- Images in messages: only inline `data:` images show (no remote URLs). The history does not keep them.
- Drag a person onto a channel to move them, if the server gives the "Move" permission.

## Languages

The interface is in Spanish, French and English. It follows the system language (English when the system uses
another one); the picker on the login screen and at the bottom of the sidebar changes it, and the choice is kept.
All texts are in `ui/src/i18n.svelte.js`: to add a language, copy the `en` block and translate it.

The color theme (system, light or dark) has a picker next to the language one. Both choices are kept in local
storage: in the browser for the web version, in the app data folder for the desktop app.

## Known limits

- Jitter buffer of 60 ms, fixed: it does not adapt to the network.
- Desktop audio: a device that does not run at 48 kHz (often 44.1 kHz on Windows) is converted with linear
  interpolation, which is enough for speech.
- No positional audio.

## Releases

Desktop installers (Linux AppImage/deb/rpm, Windows, macOS) and the gateway archive are on the
[releases page](https://github.com/sebaplaza/susurro/releases). The desktop builds are not signed: Windows
and macOS show a warning on the first start.

To make a release: set the same version in `Cargo.toml` and `crates/desktop/tauri.conf.json`, commit, then push a
tag `v<version>`. The `release` workflow makes a draft release and the Docker image; publish the draft by hand.

## License

MIT, see [LICENSE](LICENSE).
