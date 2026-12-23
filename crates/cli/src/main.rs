//! Terminal client to check the core against a real server.
//!
//! ```text
//! susurro <host> [port] [username] [pinned-sha256]
//! ```
//! Type a line to chat in the current channel. Commands: /list, /join <name>, /talk (toggles the
//! microphone), /msg <user> <text>, /whisper [user], /mute, /unmute, /deaf, /undeaf, /quit.

use susurro_core::audio::{Audio, AudioSettings};
use susurro_core::{Command, Config, Snapshot, Update, connect};
use tokio::io::{AsyncBufReadExt, BufReader};

#[tokio::main]
async fn main() -> Result<(), susurro_core::Error> {
    let mut args = std::env::args().skip(1);
    let host = args.next().ok_or("usage: susurro <host> [port] [username] [pinned-sha256]")?;
    let port = args.next().map(|p| p.parse()).transpose()?.unwrap_or(64738);
    let username = args.next().unwrap_or_else(|| "susurro".to_owned());
    let pinned_cert = args.next();

    let connected = connect(Config { host, port, username, password: None, pinned_cert, identity: None }).await?;
    let (session, mut updates) = (connected.session, connected.updates);
    let audio = Audio::start(session.clone(), connected.voice, &AudioSettings::default())?;
    let mut state = session.snapshot();
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();

    loop {
        tokio::select! {
            update = updates.recv() => match update {
                Some(Update::Connected { cert_sha256 }) => {
                    println!("connected; certificate sha256: {}", cert_sha256.as_deref().unwrap_or("?"));
                }
                Some(Update::State(s)) => state = s,
                Some(Update::Chat(c)) => {
                    let tag = if c.private { " (private)" } else { "" };
                    println!("<{}>{tag} {}", c.from.as_deref().unwrap_or("server"), c.text);
                }
                Some(Update::Talking { session, on, whisper }) => {
                    let name = state.users.iter().find(|u| u.session == session).map_or("?", |u| u.name.as_str());
                    let how = if whisper { " (whisper)" } else { "" };
                    println!("{name} {}{how}", if on { "talks" } else { "stops" });
                }
                Some(Update::Denied { reason }) => println!("denied: {reason}"),
                // shortcut: the terminal client uses a new certificate each time, so it cannot register.
                Some(Update::Identity { .. }) => {}
                Some(Update::Disconnected { reason }) => {
                    println!("disconnected: {reason}");
                    return Ok(());
                }
                None => return Ok(()),
            },
            line = stdin.next_line() => {
                let Some(line) = line? else {
                    session.apply(Command::Disconnect)?;
                    continue;
                };
                let line = line.trim();
                let command = match line.split_once(' ').unwrap_or((line, "")) {
                    ("/list", _) => { print_tree(&state, None, 0); continue; }
                    ("/join", name) => match state.channels.iter().find(|c| c.name == name.trim()) {
                        Some(c) => Command::Join { channel: c.id },
                        None => { println!("no channel named {name:?}"); continue; }
                    },
                    ("/talk", _) => {
                        audio.set_talking(!audio.is_talking());
                        println!("microphone {}", if audio.is_talking() { "on" } else { "off" });
                        continue;
                    }
                    ("/msg", rest) => {
                        let (name, text) = rest.split_once(' ').unwrap_or((rest, ""));
                        match user_session(&state, name) {
                            Some(session) => Command::Message { session, text: text.to_owned() },
                            None => { println!("no user named {name:?}"); continue; }
                        }
                    }
                    // `/whisper <name>` sends the voice to that person only; `/whisper` alone ends it.
                    ("/whisper", "") => Command::Whisper { session: None },
                    ("/whisper", name) => match user_session(&state, name.trim()) {
                        Some(session) => Command::Whisper { session: Some(session) },
                        None => { println!("no user named {name:?}"); continue; }
                    },
                    ("/mute", _) => Command::Mute { on: true },
                    ("/unmute", _) => Command::Mute { on: false },
                    ("/deaf", _) => Command::Deafen { on: true },
                    ("/undeaf", _) => Command::Deafen { on: false },
                    ("/quit", _) => Command::Disconnect,
                    ("", _) => continue,
                    _ => match own_channel(&state) {
                        Some(channel) => Command::Chat { channel, text: line.to_owned() },
                        None => continue,
                    },
                };
                if let Err(err) = session.apply(command) {
                    println!("error: {err}");
                }
            }
        }
    }
}

fn user_session(state: &Snapshot, name: &str) -> Option<u32> {
    state.users.iter().find(|u| u.name == name).map(|u| u.session)
}

fn own_channel(state: &Snapshot) -> Option<u32> {
    let me = state.me?;
    state.users.iter().find(|u| u.session == me).map(|u| u.channel)
}

fn print_tree(state: &Snapshot, parent: Option<u32>, depth: usize) {
    let mut children: Vec<_> = state.channels.iter().filter(|c| c.parent == parent).collect();
    children.sort_by(|a, b| a.position.cmp(&b.position).then_with(|| a.name.cmp(&b.name)));
    for channel in children {
        println!("{}# {}", "  ".repeat(depth), channel.name);
        for user in state.users.iter().filter(|u| u.channel == channel.id) {
            let me = if Some(user.session) == state.me { " (you)" } else { "" };
            let flags = match (user.muted, user.deafened) {
                (_, true) => " [deaf]",
                (true, _) => " [mute]",
                _ => "",
            };
            println!("{}  - {}{me}{flags}", "  ".repeat(depth), user.name);
        }
        print_tree(state, Some(channel.id), depth + 1);
    }
}
