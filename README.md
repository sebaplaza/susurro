# Susurro

A modern Mumble client in Rust. It comes as a desktop app (Tauri + Svelte) and as a web version with the same
interface. It works with standard Mumble servers (1.3 to 1.6). The server needs no change.

<p align="center">
  <img src="docs/screenshots/chat-dark.png" alt="Channel chat in the dark theme, with a mention, a link and an unread private message" width="760">
</p>
<p align="center">
  <img src="docs/screenshots/private-light.png" alt="Private conversation in the light theme, with the volume of the person, whisper and the microphone settings" width="560">
  <img src="docs/screenshots/phone-drawer.png" alt="Phone layout with the channel drawer open" width="190">
</p>

## Install

Download the file for your system from the [latest release](https://github.com/sebaplaza/susurro/releases/latest).

| System | File | Install |
|---|---|---|
| Linux, any distribution | `Susurro_<version>_amd64.AppImage` | `chmod +x Susurro_*.AppImage`, then run the file |
| Debian, Ubuntu | `Susurro_<version>_amd64.deb` | `sudo apt install ./Susurro_*_amd64.deb` |
| Fedora, openSUSE | `Susurro-<version>-1.x86_64.rpm` | `sudo dnf install ./Susurro-*.x86_64.rpm` |
| Windows | `Susurro_<version>_x64-setup.exe` | Run the file |
| macOS, Apple silicon | `Susurro_<version>_aarch64.dmg` | Open the file, drag Susurro to Applications |
| macOS, Intel | `Susurro_<version>_x64.dmg` | Open the file, drag Susurro to Applications |

The builds are not signed, so the system warns on the first start:

- **Windows:** in the SmartScreen window, click "More info", then "Run anyway".
- **macOS:** start Susurro once and close the warning. Then open System Settings > Privacy & Security and click
  "Open Anyway". If macOS says the app is damaged, run `xattr -dr com.apple.quarantine /Applications/Susurro.app`.
- **AppImage:** it needs FUSE 2. If it does not start, install `libfuse2` (Ubuntu 24.04: `libfuse2t64`, Arch: `fuse2`).

## First connection

1. Start Susurro.
2. Type the server address and port, or click a server under "On your network".
3. If the server has an access password, type it.
4. Type your name, then click "Connect".

Susurro accepts the server certificate on the first connection. It keeps the SHA-256 fingerprint for each
server. If the fingerprint changes later, Susurro asks you before it connects.

## Features

### Voice

- Voice activation is always on. Speak, and Susurro sends your voice. There is no push-to-talk.
- The microphone button stops sending. The headphones button stops all sound.
- "Whisper" in a private conversation sends your voice to that person only.
- A slider in a private conversation sets the volume of that person. Susurro keeps it by name and by server.

### Microphone panel (arrow next to the microphone button)

- Noise suppression with RNNoise (keyboard, fan). You can turn it off.
- "Voice sensitivity": lower it if noise gets through, raise it if your words are cut.
- "Test the microphone": you hear yourself 1 s later. Nobody else hears it.

### Chat

- Each channel has its own history. Susurro keeps it on your device.
- `@name` highlights the line for that person and plays a different sound. `Tab` completes the name.
- Links open in a new tab. Common smileys (`:)`, `:D`, `<3`) become emoji.
- Images from other Mumble clients show in the chat. Susurro shows only images inside the message, never
  images from a remote address. The history does not keep them.
- Drag a person onto a channel to move them. The server must give you the "Move" permission.

### Alerts

- Short popups show who joins or leaves your channel, and who connects or disconnects.
- Tones play for joins, leaves, your own channel changes, messages and mentions. You can turn them off in
  the output panel (arrow next to the headphones button).
- When Susurro is not in front, messages also come as system notifications.
- The desktop app has a tray icon with "Show Susurro", "Mute / unmute the microphone" and "Quit". If you close
  the window after you connect, the voice keeps running in the tray.

### Your name

1. Click "Reserve my name" twice. The server registers your name with a certificate that Susurro made for you.
2. After that, only this browser or this app can use the name.
3. To use the name on another device, click "Export identity". Susurro copies the certificate and downloads
   `susurro-<name>.pem`.
4. On the other device, open "Is your name reserved on another device?" on the login screen and import the file.

The `.pem` file holds your private key. Keep it like a password. If you clear the data of the site or the app,
you lose the certificate and the name. Then a server admin must remove the registration.

### Language and theme

- The interface is in Spanish, French and English. It follows the system language, or English for other languages.
- The theme is light, dark or "Follow the system".
- The pickers are on the login screen and at the bottom of the sidebar. Susurro keeps your choice.
- To add a language, copy the `en` block in `ui/src/i18n.svelte.js` and translate it.

## Web version (for server admins)

The web version is a small gateway: it serves the interface and connects each browser to one Mumble server.
Users type only a name.

1. Start the gateway:

   ```sh
   docker run -d --name susurro -p 8080:8080 -e SUSURRO_SERVER=mumble.example.org:64738 ghcr.io/sebaplaza/susurro:latest
   ```

2. Put an HTTPS reverse proxy in front of it, with WebSocket support on `/ws`. Browsers give the microphone only
   to HTTPS pages (and `localhost`). See `deploy/Caddyfile.example` for Caddy.
3. Open the HTTPS address and connect.

The image is about 12 MB: the static gateway and the interface only. To build it yourself, run
`docker build -t susurro .`.

### Settings

The gateway reads environment variables only. It has no config file and no command-line options.

| Variable | Meaning | Default |
|---|---|---|
| `SUSURRO_SERVER` | The only Mumble server users connect to, `host:port` | `localhost:64738` |
| `SUSURRO_LISTEN` | HTTP address of the gateway | `0.0.0.0:8080` |
| `SUSURRO_PASSWORD` | Access password of the Mumble server, if it has one. Users never see it. | none |
| `SUSURRO_UI` | Folder of the built interface | `ui-dist` (`/ui-dist` in the image) |

The browser keeps the personal settings: audio devices, volumes, history, certificate, language and theme.

### Without Docker (Alpine LXC or any Linux host)

1. Download `susurro-gateway-<version>-linux-x86_64.tar.gz` from the releases. Extract it:
   `mkdir -p /opt/susurro && tar xzf susurro-gateway-*.tar.gz --strip-components=1 -C /opt/susurro`.
2. Copy `deploy/alpine/susurro.initd` to `/etc/init.d/susurro`.
3. Copy `deploy/alpine/susurro.confd` to `/etc/conf.d/susurro` and set `SUSURRO_SERVER`.
4. Create the user `susurro`, then run `rc-update add susurro default` and `rc-service susurro start`.
5. Put the HTTPS reverse proxy in front of it, as with Docker.

The binary is static. On a host with systemd, write a unit with the same variables in place of the OpenRC files.

## Known limits

- The jitter buffer is fixed at 60 ms. It does not adapt to the network.
- A desktop audio device that does not run at 48 kHz (often 44.1 kHz on Windows) goes through a linear
  resampler. It is enough for speech.
- No positional audio.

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

| Folder | Role |
|---|---|
| `crates/core` | Mumble session (with [`mumble-client-protocol`](https://crates.io/crates/mumble-client-protocol)), `Command`/`Update` as JSON, desktop audio (feature `audio`: cpal + Opus) |
| `crates/desktop` | Tauri app: commands (`connect`, `send`, `set_audio`, `test_mic`…), tray, LAN discovery |
| `crates/gateway` | Web server: serves the interface and connects each browser WebSocket to one Mumble session |
| `crates/cli` | Terminal client to test the core |
| `ui/` | Shared Svelte 5 interface. It selects Tauri IPC or WebSocket by itself. |

### Make a release

1. Set the same version in `Cargo.toml` and `crates/desktop/tauri.conf.json`.
2. Commit, then push a tag `v<version>`.
3. The `release` workflow builds the installers, the gateway archive and the Docker image, and makes a draft release.
4. Check the draft, then publish it.

## License

MIT, see [LICENSE](LICENSE).
