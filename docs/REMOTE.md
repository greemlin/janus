# How two computers find each other and sync

## Same network
A hosting computer announces itself with mDNS (Bonjour) as `_janus._udp.local.`,
with its name, device id and UDP port (9777 by default). Janus listens for these
announcements and lists the computers under **Remote**. Guest Wi-Fi and some office
networks block mDNS; connect by address there.

## Over the internet
There is no central server, so the connecting computer must be able to reach the
host's address:

| Method | On the host | Address to enter |
|---|---|---|
| VPN (Tailscale, WireGuard) | nothing | the host's VPN address |
| Port forwarding | forward UDP 9777 on the router | public IP, `203.0.113.5:9777` |

Allow Janus through the host's firewall when asked. Janus does not do NAT
traversal and has no relay. Addresses must be IPv4 or a name that has one.

## Pairing
1. The host shows an 8-digit code, valid for 2 minutes and one use.
2. Both sides run SPAKE2 with it. The code is never transmitted, and a wrong guess
   reveals nothing. Five wrong attempts cancel the code and lock pairing for a minute.
3. The host stores the client's id in `trusted_devices.json`; the client stores
   the host's id in `known_hosts.json`.

Later connections need no code. **Revoke** takes effect on the next request, even
on an open connection.

## Transfer
- Each computer scans and hashes its own disk; only listings and differing files travel.
- Up to 128 small files (4 of 16 MB or more) move at once over one QUIC connection.
- A dropped connection is retried up to 5 times and must reach the same computer.
- Partial files are kept as `.janus-*.janus-partial`, tied to one exact version of
  the file. The next run continues from there and verifies the whole file with BLAKE3.
