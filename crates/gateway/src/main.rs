//! Web gateway: serves the Susurro UI and bridges each browser WebSocket to one Mumble session.
//!
//! Environment:
//! - `SUSURRO_SERVER`: the only Mumble server it connects to, `host:port` (default `localhost:64738`).
//! - `SUSURRO_LISTEN`: HTTP address (default `0.0.0.0:8080`). Put HTTPS in front: browsers give the
//!   microphone only to secure pages.
//! - `SUSURRO_UI`: folder with the built UI (default `ui-dist`).
//! - `SUSURRO_PASSWORD`: access password of the Mumble server, if it has one. Users never see it;
//!   when it is set, a password sent by the browser is ignored.
//!
//! WebSocket protocol: the first text message is `{"username", "password"?, "pinned_cert"?}`; then
//! text messages are core `Command`s / `Update`s (plus `{"type":"error"}` if the login fails).
//! Binary messages carry 20 ms Opus frames: browser to gateway `[flags][opus]`, gateway to browser
//! `[session u32 LE][flags][opus]`; flag bit 0 = last packet of a transmission.

use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use axum::routing::get;
use serde::Deserialize;
use susurro_core::{Command, Config, Connected, IdentityPem, OutgoingAudio, Update};
use tower_http::services::ServeDir;

/// Browser encoders are set to 20 ms frames; Mumble counts 10 ms frames.
const FRAMES_PER_PACKET: u8 = 2;

#[derive(Clone)]
struct Target {
    host: String,
    port: u16,
    password: Option<String>,
}

#[derive(Deserialize)]
struct Hello {
    username: String,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    pinned_cert: Option<String>,
    #[serde(default)]
    identity: Option<IdentityPem>,
}

#[tokio::main]
async fn main() -> Result<(), susurro_core::Error> {
    let server = env("SUSURRO_SERVER", "localhost:64738");
    let (host, port) = server.rsplit_once(':').ok_or("SUSURRO_SERVER must be host:port")?;
    let password = std::env::var("SUSURRO_PASSWORD").ok().filter(|p| !p.is_empty());
    let target = Target { host: host.to_owned(), port: port.parse()?, password };
    let listen = env("SUSURRO_LISTEN", "0.0.0.0:8080");

    let app = Router::new()
        .route("/ws", get(upgrade))
        .fallback_service(ServeDir::new(env("SUSURRO_UI", "ui-dist")))
        .with_state(target);
    let listener = tokio::net::TcpListener::bind(&listen).await?;
    println!("susurro gateway on http://{listen} -> mumble {server}");
    axum::serve(listener, app).await?;
    Ok(())
}

fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

async fn upgrade(State(target): State<Target>, ws: WebSocketUpgrade) -> Response {
    // Commands and 20 ms Opus frames are small; this bounds what one browser can push.
    ws.max_message_size(64 * 1024).on_upgrade(move |socket| bridge(socket, target))
}

async fn bridge(mut socket: WebSocket, target: Target) {
    let Some(Ok(Message::Text(text))) = socket.recv().await else { return };
    let Ok(hello) = serde_json::from_str::<Hello>(&text) else { return };
    let config = Config {
        host: target.host,
        port: target.port,
        username: hello.username,
        password: target.password.or(hello.password),
        pinned_cert: hello.pinned_cert,
        identity: hello.identity,
    };
    let Connected { session, mut updates, mut voice } = match susurro_core::connect(config).await {
        Ok(connected) => connected,
        Err(err) => {
            let error = serde_json::json!({ "type": "error", "message": err.to_string() });
            let _ = socket.send(Message::Text(error.to_string().into())).await;
            return;
        }
    };

    loop {
        tokio::select! {
            update = updates.recv() => {
                let Some(update) = update else { break };
                let done = matches!(update, Update::Disconnected { .. });
                let Ok(json) = serde_json::to_string(&update) else { continue };
                if socket.send(Message::Text(json.into())).await.is_err() || done {
                    break;
                }
            }
            packet = voice.recv() => {
                let Some(p) = packet else { break };
                let mut frame = Vec::with_capacity(5 + p.payload.len());
                frame.extend_from_slice(&p.session.to_le_bytes());
                frame.push(u8::from(p.is_last));
                frame.extend_from_slice(&p.payload);
                if socket.send(Message::Binary(frame.into())).await.is_err() {
                    break;
                }
            }
            message = socket.recv() => match message {
                Some(Ok(Message::Text(text))) => {
                    // Untrusted input: anything that is not a valid command is ignored.
                    if let Ok(command) = serde_json::from_str::<Command>(&text) {
                        let _ = session.apply(command);
                    }
                }
                Some(Ok(Message::Binary(data))) => {
                    if let Some((&flags, opus)) = data.split_first() {
                        let last = flags & 1 == 1;
                        session.send_voice(OutgoingAudio::new(opus.to_vec().into(), FRAMES_PER_PACKET, last));
                    }
                }
                Some(Ok(_)) => {}
                // The browser left: end the Mumble session too.
                _ => break,
            },
        }
    }
    let _ = session.apply(Command::Disconnect);
}
