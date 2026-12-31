//! The addresses to give to the other computer, and the Telegram chat link.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::time::Duration;

/// Public file that names the chat bot, so it can change without a new build.
const BOT_FILE: &str = "https://raw.githubusercontent.com/greemlin/janus/main/telegram-bot.txt";

/// This computer's IPv4 addresses, the one used for normal traffic first.
/// The flag marks VPN addresses (100.64.0.0/10, used by Tailscale).
pub fn local_ips() -> Vec<(Ipv4Addr, bool)> {
    // Connecting a UDP socket sends nothing; it only asks which address is used.
    let main = UdpSocket::bind("0.0.0.0:0").and_then(|s| { s.connect("192.0.2.1:9")?; s.local_addr() }).ok().map(|a| a.ip());
    let mut v: Vec<Ipv4Addr> = if_addrs::get_if_addrs().unwrap_or_default().into_iter()
        .filter(|i| !["docker", "br-", "veth", "virbr"].iter().any(|p| i.name.starts_with(p)))
        .filter_map(|i| match i.ip() { IpAddr::V4(a) if !a.is_loopback() && !a.is_link_local() => Some(a), _ => None })
        .collect();
    v.sort_by_key(|a| Some(IpAddr::V4(*a)) != main);
    v.dedup();
    v.into_iter().map(|a| (a, a.octets()[0] == 100 && a.octets()[1] & 0xC0 == 64)).collect()
}

fn get(url: &str) -> Option<String> {
    ureq::AgentBuilder::new().timeout(Duration::from_secs(8)).build().get(url).call().ok()?.into_string().ok().map(|s| s.trim().to_string())
}

/// The address the internet sees. Asks a public "what is my IP" service.
pub fn public_ip() -> Option<Ipv4Addr> {
    if let Ok(v) = std::env::var("JANUS_PUBLIC_IP") { return v.parse().ok(); } // tests, screenshots
    ["https://api.ipify.org", "https://checkip.amazonaws.com"].iter().find_map(|u| get(u)?.parse().ok())
}

pub fn chat_bot() -> Option<String> {
    if let Ok(v) = std::env::var("JANUS_CHAT_BOT") { return valid_bot(&v); } // tests, private bots
    get(BOT_FILE).and_then(|s| valid_bot(&s))
}

fn valid_bot(s: &str) -> Option<String> {
    let s = s.trim().trim_start_matches('@');
    ((5..=32).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then(|| s.to_string())
}

/// A new private room. The random part is the only key to it.
pub fn chat_link(bot: &str) -> String {
    let room: String = rand::random::<[u8; 16]>().iter().map(|b| format!("{b:02x}")).collect();
    format!("https://t.me/{bot}?start={room}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_links_are_valid_and_unique() {
        let (a, b) = (chat_link("some_bot"), chat_link("some_bot"));
        assert_ne!(a, b);
        assert_eq!(a.len(), "https://t.me/some_bot?start=".len() + 32);
        assert_eq!(valid_bot("@some_bot\n").as_deref(), Some("some_bot"));
        assert_eq!(valid_bot("404: Not Found"), None);
    }
}
