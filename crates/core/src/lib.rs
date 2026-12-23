//! Susurro core: one Mumble session behind a small JSON-friendly interface.
//!
//! The desktop app (Tauri IPC) and the web gateway (WebSocket) only pass [`Command`]s in and
//! [`Update`]s out, so both front ends share the same logic.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mumble_client_protocol::pki_types::pem::PemObject;
use mumble_client_protocol::pki_types::{CertificateDer, PrivateKeyDer};
use mumble_client_protocol::{
    ClientIdentity, CommandError, ConnectConfig, Event, Handle, ServerState, TextTarget, VoiceEvent, VoiceTransport,
    connect as mumble_connect, proto,
};
pub use mumble_client_protocol::{OutgoingAudio, VoicePacket};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

#[cfg(feature = "audio")]
pub mod audio;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// A speaker counts as silent after this long without a packet (lost terminator).
const TALK_TIMEOUT: Duration = Duration::from_millis(300);
/// Voice target id for whispering to one person; 0 is the own channel.
const WHISPER_TARGET: u8 = 1;

/// What the user types in the connect form.
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub username: String,
    #[serde(default)]
    pub password: Option<String>,
    /// SHA-256 fingerprint accepted earlier for this server (trust on first use).
    #[serde(default)]
    pub pinned_cert: Option<String>,
    /// Client certificate from an earlier connection. Without one, `connect` makes a new one and
    /// sends it in [`Update::Identity`] so the front end can keep it.
    #[serde(default)]
    pub identity: Option<IdentityPem>,
}

/// Client certificate and private key, PEM. Debug output hides it: it is a secret.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct IdentityPem(pub String);

impl std::fmt::Debug for IdentityPem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IdentityPem(..)")
    }
}

impl IdentityPem {
    /// A new self-signed certificate, like the one the official client makes on first start.
    fn generate() -> Result<Self, Error> {
        // The name in the certificate does not matter to Mumble; the server keys on its hash.
        let key = rcgen::generate_simple_self_signed(vec!["susurro".to_owned()])?;
        Ok(Self(key.cert.pem() + &key.signing_key.serialize_pem()))
    }

    fn parse(&self) -> Result<ClientIdentity, Error> {
        let bytes = self.0.as_bytes();
        let chain = CertificateDer::pem_slice_iter(bytes).collect::<Result<Vec<_>, _>>()?;
        if chain.is_empty() {
            return Err("identity holds no certificate".into());
        }
        Ok(ClientIdentity { chain, key: PrivateKeyDer::from_pem_slice(bytes)? })
    }
}

fn default_port() -> u16 {
    64738
}

/// Sent by the front end.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    Join { channel: u32 },
    /// Registers the own name with the client certificate, so nobody else can use it.
    Register,
    /// Moves another person; the server checks the move permission.
    Move { session: u32, channel: u32 },
    Chat { channel: u32, text: String },
    /// Private text message to one person.
    Message { session: u32, text: String },
    /// Sends the own voice to one person only (`Some`), or back to the own channel (`None`).
    Whisper { session: Option<u32> },
    Mute { on: bool },
    Deafen { on: bool },
    Disconnect,
}

/// Sent to the front end.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Update {
    /// First update. Store `cert_sha256` and pass it as `pinned_cert` next time.
    Connected { cert_sha256: Option<String> },
    /// New client certificate: keep it and pass it as `identity` next time, or a registered
    /// name is lost.
    Identity { pem: IdentityPem },
    State(Snapshot),
    Chat(ChatLine),
    /// Another user starts or stops talking. `whisper`: only we hear it.
    Talking { session: u32, on: bool, whisper: bool },
    /// The server refused an action (for example a move). `reason` is untrusted text.
    Denied { reason: String },
    Disconnected { reason: String },
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Snapshot {
    pub me: Option<u32>,
    pub channels: Vec<ChannelView>,
    pub users: Vec<UserView>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ChannelView {
    pub id: u32,
    pub parent: Option<u32>,
    pub name: String,
    pub position: i32,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct UserView {
    pub session: u32,
    pub name: String,
    pub channel: u32,
    pub muted: bool,
    pub deafened: bool,
    /// The name is registered on the server: only its certificate can use it.
    pub registered: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatLine {
    /// `None` for messages from the server itself.
    pub from: Option<String>,
    /// Sender session, to answer a private message.
    pub session: Option<u32>,
    pub private: bool,
    /// Target channel of a channel message; `None` for private and server messages.
    pub channel: Option<u32>,
    /// Plain text: the server HTML is reduced to text here, so no front end renders it.
    pub text: String,
    /// Inline images of the message, as `data:image/...;base64,` URLs only (no remote fetch).
    pub images: Vec<String>,
}

/// A live connection. Dropping it does not disconnect; send [`Command::Disconnect`].
#[derive(Clone)]
pub struct Session {
    handle: Handle,
    voice: Arc<VoiceTransport>,
    /// Voice target of outgoing audio: 0 = own channel, [`WHISPER_TARGET`] = one person.
    target: Arc<AtomicU8>,
}

pub struct Connected {
    pub session: Session,
    pub updates: mpsc::UnboundedReceiver<Update>,
    /// Received Opus packets. Drop the receiver if this front end plays no audio.
    pub voice: mpsc::UnboundedReceiver<VoicePacket>,
}

/// Connects and starts the tasks that turn protocol events into [`Update`]s.
pub async fn connect(config: Config) -> Result<Connected, Error> {
    let host = config.host.clone();
    let port = config.port;
    let pinned = config.pinned_cert.clone();
    let seen = Arc::new(Mutex::new(None::<String>));
    let seen_in_verifier = Arc::clone(&seen);
    let (identity, new_identity) = match config.identity {
        Some(pem) => (pem.parse()?, None),
        None => {
            let pem = IdentityPem::generate()?;
            (pem.parse()?, Some(pem))
        }
    };
    let connection = mumble_connect(ConnectConfig {
        host: config.host,
        port: config.port,
        username: config.username,
        password: config.password,
        tokens: Vec::new(),
        identity: Some(identity),
        // Mumble servers use self-signed certificates: trust on first use, then pin.
        verify_cert: Arc::new(move |cert| {
            *seen_in_verifier.lock().unwrap_or_else(|p| p.into_inner()) = Some(cert.sha256_hex.clone());
            pinned.as_deref().is_none_or(|p| p.eq_ignore_ascii_case(&cert.sha256_hex))
        }),
        login_timeout: Duration::from_secs(10),
    })
    .await?;

    let (tx, rx) = mpsc::unbounded_channel();
    let cert_sha256 = connection
        .server_cert
        .as_ref()
        .map(|c| c.sha256_hex.clone())
        .or_else(|| seen.lock().unwrap_or_else(|p| p.into_inner()).clone());
    let _ = tx.send(Update::Connected { cert_sha256 });
    if let Some(pem) = new_identity {
        let _ = tx.send(Update::Identity { pem });
    }
    let handle = connection.handle;
    let _ = tx.send(Update::State(handle.with_state(snapshot)));

    let server = tokio::net::lookup_host((host.as_str(), port))
        .await?
        .next()
        .ok_or("server address does not resolve")?;
    let (voice, voice_events) = VoiceTransport::start(handle.clone(), server).await?;
    let voice = Arc::new(voice);
    let (packets_tx, packets) = mpsc::unbounded_channel();
    tokio::spawn(pump(handle.clone(), Arc::clone(&voice), connection.events, tx.clone()));
    tokio::spawn(voice_pump(voice_events, tx, packets_tx));
    let session = Session { handle, voice, target: Arc::new(AtomicU8::new(0)) };
    Ok(Connected { session, updates: rx, voice: packets })
}

impl Session {
    pub fn apply(&self, command: Command) -> Result<(), CommandError> {
        match command {
            Command::Join { channel } => self.handle.join_channel(channel),
            Command::Register => self.handle.register_self(),
            Command::Move { session, channel } => self.handle.move_user(session, channel),
            Command::Chat { channel, text } => {
                self.handle.send_text(&TextTarget::channel(channel), &escape_html(&text))
            }
            Command::Message { session, text } => {
                self.handle.send_text(&TextTarget::user(session), &escape_html(&text))
            }
            Command::Whisper { session } => {
                if let Some(session) = session {
                    self.handle.send_voice_target(&proto::VoiceTarget {
                        id: Some(u32::from(WHISPER_TARGET)),
                        targets: vec![proto::voice_target::Target { session: vec![session], ..Default::default() }],
                    })?;
                }
                self.target.store(if session.is_some() { WHISPER_TARGET } else { 0 }, Ordering::Relaxed);
                Ok(())
            }
            Command::Mute { on } => self.handle.set_self_mute(on),
            Command::Deafen { on } => self.handle.set_self_deaf(on),
            Command::Disconnect => {
                self.handle.disconnect();
                Ok(())
            }
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.handle.with_state(snapshot)
    }

    /// Queues one encoded Opus packet for the current target (own channel or whisper).
    pub fn send_voice(&self, audio: OutgoingAudio) {
        self.voice.send_audio(audio.to_target(self.target.load(Ordering::Relaxed)));
    }
}

async fn pump(
    handle: Handle,
    voice: Arc<VoiceTransport>,
    mut events: mpsc::UnboundedReceiver<Event>,
    tx: mpsc::UnboundedSender<Update>,
) {
    while let Some(event) = events.recv().await {
        let update = match event {
            // The protocol crate has one event stream; voice parts go to the transport.
            Event::CryptSetup(setup) => {
                voice.on_crypt_setup(setup);
                continue;
            }
            Event::UdpTunnel(packet) => {
                voice.on_tunnel(packet);
                continue;
            }
            Event::ChannelUpdated(_)
            | Event::ChannelRemoved(_)
            | Event::UserUpdated(_)
            | Event::UserRemoved { .. } => Update::State(handle.with_state(snapshot)),
            Event::TextMessage(m) => Update::Chat(ChatLine {
                from: m.sender.map(|u| u.name),
                session: m.actor,
                private: !m.target.sessions.is_empty(),
                channel: m.target.channels.first().or(m.target.trees.first()).copied(),
                text: html_to_text(&m.message),
                images: html_images(&m.message),
            }),
            Event::Disconnected(reason) => {
                let _ = tx.send(Update::Disconnected { reason: format!("{reason:?}") });
                break;
            }
            Event::PermissionDenied(d) => Update::Denied { reason: d.reason.unwrap_or_else(|| format!("{:?}", d.kind)) },
            _ => continue,
        };
        if tx.send(update).is_err() {
            break; // The front end is gone.
        }
    }
}

/// Forwards received audio and turns it into talking on/off updates.
async fn voice_pump(
    mut events: mpsc::UnboundedReceiver<VoiceEvent>,
    tx: mpsc::UnboundedSender<Update>,
    packets: mpsc::UnboundedSender<VoicePacket>,
) {
    let mut last_heard: HashMap<u32, Instant> = HashMap::new();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(VoiceEvent::Packet(p)) => {
                    let session = p.session;
                    let changed = if p.is_last {
                        last_heard.remove(&session).is_some()
                    } else {
                        last_heard.insert(session, Instant::now()).is_none()
                    };
                    if changed {
                        let whisper = p.whisper.is_some();
                        let _ = tx.send(Update::Talking { session, on: !p.is_last, whisper });
                    }
                    let _ = packets.send(p);
                }
                Some(VoiceEvent::TransportChanged(_)) => {}
                None => break,
            },
            _ = tick.tick() => last_heard.retain(|&session, at| {
                let alive = at.elapsed() < TALK_TIMEOUT;
                if !alive {
                    let _ = tx.send(Update::Talking { session, on: false, whisper: false });
                }
                alive
            }),
        }
    }
}

fn snapshot(state: &ServerState) -> Snapshot {
    Snapshot {
        me: state.session,
        channels: state
            .channels
            .values()
            .map(|c| ChannelView { id: c.id, parent: c.parent, name: c.name.clone(), position: c.position })
            .collect(),
        users: state
            .users
            .values()
            .map(|u| UserView {
                session: u.session,
                name: u.name.clone(),
                channel: u.channel_id,
                muted: u.self_mute || u.mute || u.suppress,
                deafened: u.self_deaf || u.deaf,
                registered: u.user_id.is_some(),
            })
            .collect(),
    }
}

/// Mumble chat is HTML; outgoing text must not be read as markup.
fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('\n', "<br>")
}

/// Inline images of untrusted server HTML. Only base64 `data:` images of common types are kept:
/// a remote `src` would let the sender track who reads the message.
fn html_images(html: &str) -> Vec<String> {
    const TYPES: [&str; 4] = ["data:image/png;base64,", "data:image/jpeg;base64,", "data:image/gif;base64,", "data:image/webp;base64,"];
    let mut images = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        let Some(end) = rest[start..].find('>') else { break };
        let tag = &rest[start + 1..start + end];
        rest = &rest[start + end + 1..];
        if !tag.get(..3).is_some_and(|t| t.eq_ignore_ascii_case("img")) {
            continue;
        }
        let Some(at) = tag.find("src=") else { continue };
        let value = tag[at + 4..].trim_start_matches(['"', '\'']);
        let value = &value[..value.find(['"', '\'', ' ']).unwrap_or(value.len())];
        let base64 = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b));
        if TYPES.iter().any(|t| value.starts_with(t) && base64(&value[t.len()..])) {
            images.push(value.to_owned());
        }
    }
    images
}

/// Reduces untrusted server HTML to plain text: line breaks kept, tags dropped, basic entities decoded.
fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('>') else {
            rest = "";
            break; // Unclosed tag: drop the tail.
        };
        let tag = rest[start + 1..start + end].trim().to_ascii_lowercase();
        if tag.starts_with("br") || tag == "/p" || tag == "/div" {
            out.push('\n');
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    // shortcut: named entities beyond these five stay as-is; add a decoder if users see them.
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_round_trip() {
        assert_eq!(html_to_text(&escape_html("a <b> & c\nd")), "a <b> & c\nd");
        assert_eq!(html_to_text("<p>hola <b>Seba</b></p><img src=x onerror=y>"), "hola Seba");
        assert_eq!(html_to_text("x <unclosed"), "x");
    }

    #[test]
    fn identity_round_trip() {
        let pem = IdentityPem::generate().unwrap();
        let id = pem.parse().unwrap();
        assert_eq!(id.chain.len(), 1);
        assert_eq!(format!("{pem:?}"), "IdentityPem(..)", "the key never shows in logs");
        assert!(IdentityPem("garbage".into()).parse().is_err());
    }

    #[test]
    fn only_inline_images() {
        let html = r#"<p>mira</p><IMG src="data:image/png;base64,iVBO+w=="><img src="https://x/t.png">
            <img src='data:image/svg+xml;base64,PHN2Zz4='><img src="data:image/png;base64,a&quot;onerror">"#;
        assert_eq!(html_images(html), ["data:image/png;base64,iVBO+w=="]);
    }

    #[test]
    fn command_json() {
        let c: Command = serde_json::from_str(r#"{"type":"chat","channel":3,"text":"hi"}"#).unwrap();
        assert!(matches!(c, Command::Chat { channel: 3, .. }));
        let c: Command = serde_json::from_str(r#"{"type":"move","session":4,"channel":2}"#).unwrap();
        assert!(matches!(c, Command::Move { session: 4, channel: 2 }));
        let c: Command = serde_json::from_str(r#"{"type":"mute","on":true}"#).unwrap();
        assert!(matches!(c, Command::Mute { on: true }));
        let c: Command = serde_json::from_str(r#"{"type":"message","session":7,"text":"hi"}"#).unwrap();
        assert!(matches!(c, Command::Message { session: 7, .. }));
        let c: Command = serde_json::from_str(r#"{"type":"whisper","session":null}"#).unwrap();
        assert!(matches!(c, Command::Whisper { session: None }));
    }
}
