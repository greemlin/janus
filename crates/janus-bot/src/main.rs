//! Telegram relay for Janus: two people open the same `t.me/<bot>?start=<room>`
//! link, press Start, and from then on each receives what the other sends.
//!
//! Environment: `TELEGRAM_BOT_TOKEN` (required), `JANUS_BOT_STATE` (rooms file),
//! `TELEGRAM_API` (another API server, for tests). Message contents are never stored.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Default, Serialize, Deserialize)]
struct State {
    /// Next update to ask Telegram for.
    offset: i64,
    /// Room key -> the (at most two) chats in it.
    rooms: HashMap<String, Vec<i64>>,
    /// Chat -> its current room.
    current: HashMap<i64, String>,
}

/// What to do in response to one message.
#[derive(Debug, PartialEq)]
enum Out {
    Say(i64, String),
    Relay { to: i64, from: i64, message: i64 },
}

const WAITING: &str = "You are in. Waiting for the other person to open the same link.";
const JOINED: &str = "You are connected. Whatever you write here, the other person receives. Send /leave to end the chat.";

fn valid_room(s: &str) -> bool {
    (16..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl State {
    fn partner(&self, chat: i64) -> Option<i64> {
        self.rooms.get(self.current.get(&chat)?)?.iter().copied().find(|c| *c != chat)
    }

    fn leave(&mut self, chat: i64) -> Option<i64> {
        let other = self.partner(chat);
        if let Some(room) = self.current.remove(&chat) {
            if let Some(m) = self.rooms.get_mut(&room) {
                m.retain(|c| *c != chat);
                if m.is_empty() { self.rooms.remove(&room); }
            }
        }
        other
    }

    fn join(&mut self, chat: i64, room: &str, name: &str) -> Vec<Out> {
        if self.current.get(&chat).map(String::as_str) == Some(room) {
            return vec![Out::Say(chat, if self.partner(chat).is_some() { JOINED } else { WAITING }.into())];
        }
        if self.rooms.get(room).is_some_and(|m| m.len() >= 2) {
            return vec![Out::Say(chat, "This chat already has two people. Ask for a new link.".into())];
        }
        let mut out = vec![];
        if let Some(old) = self.leave(chat) { out.push(Out::Say(old, format!("{name} left the chat."))); }
        self.rooms.entry(room.into()).or_default().push(chat);
        self.current.insert(chat, room.into());
        match self.partner(chat) {
            Some(p) => {
                out.push(Out::Say(chat, JOINED.into()));
                out.push(Out::Say(p, format!("{name} joined. {JOINED}")));
            }
            None => out.push(Out::Say(chat, WAITING.into())),
        }
        out
    }

    fn handle(&mut self, msg: &Value, bot: &str) -> Vec<Out> {
        let (Some(chat), Some(id)) = (msg["chat"]["id"].as_i64(), msg["message_id"].as_i64()) else { return vec![] };
        if msg["chat"]["type"] != "private" { return vec![]; }
        let name = msg["from"]["first_name"].as_str().unwrap_or("The other person");
        let text = msg["text"].as_str().unwrap_or("");
        let mut words = text.split_whitespace();
        match (words.next(), words.next()) {
            (Some("/start"), Some(room)) if valid_room(room) => self.join(chat, room, name),
            (Some("/start"), Some(_)) => vec![Out::Say(chat, "This link is not valid. Ask for a new one.".into())],
            (Some("/start"), None) => {
                let room: String = rand::random::<[u8; 16]>().iter().map(|b| format!("{b:02x}")).collect();
                let mut out = self.join(chat, &room, name);
                out.push(Out::Say(chat, format!("Send this link to the other person:\nhttps://t.me/{bot}?start={room}")));
                out
            }
            (Some("/leave"), _) => {
                let mut out: Vec<_> = self.leave(chat).map(|p| Out::Say(p, format!("{name} left the chat."))).into_iter().collect();
                out.push(Out::Say(chat, "You left the chat. Open a link to start another.".into()));
                out
            }
            _ => match self.partner(chat) {
                Some(to) => vec![Out::Relay { to, from: chat, message: id }],
                None if self.current.contains_key(&chat) => vec![Out::Say(chat, format!("Not delivered. {WAITING}"))],
                None => vec![Out::Say(chat, "You are not in a chat. Open a chat link from Janus, or send /start to create one.".into())],
            },
        }
    }
}

struct Api {
    base: String,
    agent: ureq::Agent,
}

impl Api {
    /// Call a method. Errors never contain the token, which is part of the URL.
    fn call(&self, method: &str, body: Value) -> anyhow::Result<Value> {
        for _ in 0..5 {
            let r = match self.agent.post(&format!("{}/{method}", self.base)).send_json(&body) {
                Ok(r) | Err(ureq::Error::Status(_, r)) => r,
                Err(ureq::Error::Transport(t)) => anyhow::bail!("{method}: network problem ({})", t.kind()),
            };
            let v: Value = r.into_json().map_err(|_| anyhow::anyhow!("{method}: unreadable answer"))?;
            if v["ok"] == true { return Ok(v["result"].clone()); }
            match v["parameters"]["retry_after"].as_u64() {
                Some(s) => std::thread::sleep(Duration::from_secs(s.min(60))),
                None => anyhow::bail!("{method}: {}", v["description"].as_str().unwrap_or("unknown error")),
            }
        }
        anyhow::bail!("{method}: rate limited")
    }

    fn run(&self, o: &Out) {
        let r = match o {
            Out::Say(to, text) => self.call("sendMessage", json!({ "chat_id": to, "text": text, "link_preview_options": { "is_disabled": true } })),
            Out::Relay { to, from, message } => self.call("copyMessage", json!({ "chat_id": to, "from_chat_id": from, "message_id": message })),
        };
        if let Err(e) = r {
            eprintln!("{e}");
            if let Out::Relay { from, .. } = o {
                let _ = self.call("sendMessage", json!({ "chat_id": from, "text": "That message could not be delivered." }));
            }
        }
    }
}

fn save(path: &PathBuf, s: &State) -> anyhow::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(s)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let token = std::env::var("TELEGRAM_BOT_TOKEN").map_err(|_| anyhow::anyhow!("TELEGRAM_BOT_TOKEN is not set"))?;
    let server = std::env::var("TELEGRAM_API").unwrap_or_else(|_| "https://api.telegram.org".into());
    let path = PathBuf::from(std::env::var("JANUS_BOT_STATE").unwrap_or_else(|_| "janus-bot.json".into()));
    let api = Api { base: format!("{server}/bot{}", token.trim()), agent: ureq::AgentBuilder::new().timeout(Duration::from_secs(70)).build() };
    let mut state: State = match std::fs::read(&path) {
        Ok(d) => serde_json::from_slice(&d)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
        Err(e) => return Err(e.into()),
    };
    let bot = api.call("getMe", json!({}))?["username"].as_str().unwrap_or_default().to_string();
    println!("Janus chat relay running as @{bot}");
    loop {
        let updates = match api.call("getUpdates", json!({ "offset": state.offset, "timeout": 50, "allowed_updates": ["message"] })) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{e}");
                std::thread::sleep(Duration::from_secs(5));
                continue;
            }
        };
        for u in updates.as_array().into_iter().flatten() {
            state.offset = u["update_id"].as_i64().unwrap_or(state.offset) + 1;
            let out = state.handle(&u["message"], &bot);
            save(&path, &state)?;
            out.iter().for_each(|o| api.run(o));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: &str = "0123456789abcdef0123456789abcdef";

    fn msg(s: &mut State, chat: i64, text: &str) -> Vec<Out> {
        s.handle(&json!({ "message_id": 7, "chat": { "id": chat, "type": "private" }, "from": { "first_name": format!("P{chat}") }, "text": text }), "b")
    }

    #[test]
    fn one_link_connects_exactly_two_people() {
        let mut s = State::default();
        let start = format!("/start {ROOM}");
        assert_eq!(msg(&mut s, 1, &start), [Out::Say(1, WAITING.into())]);
        assert!(matches!(&msg(&mut s, 1, "hi")[..], [Out::Say(1, t)] if t.starts_with("Not delivered")));
        assert_eq!(msg(&mut s, 2, &start).len(), 2);
        assert_eq!(msg(&mut s, 1, "hi"), [Out::Relay { to: 2, from: 1, message: 7 }]);
        assert_eq!(msg(&mut s, 2, "hello"), [Out::Relay { to: 1, from: 2, message: 7 }]);
        assert!(matches!(&msg(&mut s, 3, &start)[..], [Out::Say(3, t)] if t.contains("already has two")));
        assert_eq!(msg(&mut s, 1, &start), [Out::Say(1, JOINED.into())]);
    }

    #[test]
    fn leaving_and_bad_links() {
        let mut s = State::default();
        let start = format!("/start {ROOM}");
        msg(&mut s, 1, &start);
        msg(&mut s, 2, &start);
        assert_eq!(msg(&mut s, 1, "/leave").len(), 2);
        assert!(matches!(&msg(&mut s, 1, "hi")[..], [Out::Say(1, _)]));
        msg(&mut s, 2, "/leave");
        assert!(s.rooms.is_empty() && s.current.is_empty());
        assert!(matches!(&msg(&mut s, 1, "/start x")[..], [Out::Say(1, t)] if t.contains("not valid")));
        assert!(matches!(&msg(&mut s, 1, "/start")[..], [_, Out::Say(1, t)] if t.contains("https://t.me/b?start=")));
    }
}
