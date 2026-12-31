//! Host- and client-side session logic that runs over any framed async stream.
//!
//! The same code path is exercised in tests over an in-process duplex and over
//! real QUIC loopback, so "the actual network protocol" is what the tests
//! run. Security properties enforced here:
//! * Mutual authentication: both peers sign the other's nonce, their ids
//!   and the TLS channel binding.
//! * Untrusted peers can do nothing except attempt pairing (rate-limited).
//! * Every file/scan/delete request is permission- and path-checked on the host.

use crate::identity::{DeviceId, Identity};
use crate::pairing::{PairingManager, TrustStore, TrustedDevice};
use crate::permissions::Shares;
use crate::protocol::*;
use ed25519_dalek::Signature;
use parking_lot::Mutex;
use rand::RngCore;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use std::sync::Arc;
use std::collections::HashMap;
use crate::limit::{Bucket, Limits};
use tokio::io::{AsyncRead, AsyncWrite};
use janus_core::model::{FileEntry, TreeSnapshot};

/// Shared host context used while serving connections.
pub struct HostContext {
    pub identity: Identity,
    pub name: String,
    pub shares: Mutex<Shares>,
    pub trust: Mutex<TrustStore>,
    pub pairing: Arc<PairingManager>,
    /// Optional path to persist the trust store after a successful pairing.
    pub trust_path: Option<PathBuf>,
    /// This computer's bandwidth limits.
    pub limits: Arc<Limits>,
    /// Download limits announced by connected computers.
    peer_down: Mutex<HashMap<DeviceId, Arc<Bucket>>>,
}

impl HostContext {
    pub fn new(identity: Identity, name: String) -> Self {
        Self {
            identity,
            name,
            shares: Mutex::new(Shares::new()),
            trust: Mutex::new(TrustStore::default()),
            pairing: Arc::new(PairingManager::new(Default::default())),
            trust_path: None,
            limits: Default::default(),
            peer_down: Default::default(),
        }
    }
}

fn random_nonce() -> [u8; 32] {
    let mut n = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut n);
    n
}

fn sig_to_vec(s: &Signature) -> Vec<u8> {
    s.to_bytes().to_vec()
}

fn vec_to_sig(v: &[u8]) -> Option<Signature> {
    let arr: [u8; 64] = v.try_into().ok()?;
    Some(Signature::from_bytes(&arr))
}


/// What each side signs. The role stops a signature being reflected back.
fn transcript(role: &str, nonce: &[u8; 32], signer: &DeviceId, peer: &DeviceId, binding: &[u8; 32]) -> Vec<u8> {
    let mut v = format!("janus-auth-v2:{role}:").into_bytes();
    v.extend_from_slice(nonce);
    v.extend_from_slice(&signer.0);
    v.extend_from_slice(&peer.0);
    v.extend_from_slice(binding);
    v
}

/// Partial files are tied to one exact version of a file, so a resumed transfer
/// can never continue from an older version or a different file.
fn partial_path(dest: &Path, rel: &str, size: u64, mtime: (i64, u32)) -> PathBuf {
    let h = blake3::hash(format!("{rel}\0{size}\0{}\0{}", mtime.0, mtime.1).as_bytes()).to_hex();
    dest.with_file_name(format!(".janus-{}.janus-partial", &h[..20]))
}

fn mtime_of(m: &std::fs::Metadata) -> (i64, u32) {
    match m.modified().map(|t| t.duration_since(std::time::UNIX_EPOCH)) {
        Ok(Ok(d)) => (d.as_secs() as i64, d.subsec_nanos()),
        Ok(Err(e)) => (-(e.duration().as_secs() as i64), 0),
        Err(_) => (0, 0),
    }
}

/// Hash the first `len` bytes already on disk, leaving the file positioned there.
async fn hash_prefix(f: &mut tokio::fs::File, len: u64) -> anyhow::Result<blake3::Hasher> {
    let mut h = blake3::Hasher::new();
    let mut left = len;
    f.rewind().await?;
    if len == 0 { return Ok(h); }
    let mut buf = vec![0u8; CHUNK_SIZE];
    while left > 0 {
        let want = (buf.len() as u64).min(left) as usize;
        let n = f.read(&mut buf[..want]).await?;
        anyhow::ensure!(n > 0, "file is shorter than expected");
        h.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(h)
}

/// Open a partial for writing and return it with its hasher and length.
async fn open_partial(partial: &Path, size: u64) -> anyhow::Result<(tokio::fs::File, blake3::Hasher, u64)> {
    if let Some(p) = partial.parent() {
        tokio::fs::create_dir_all(p).await?;
    }
    let mut f = tokio::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(partial).await?;
    let mut have = f.metadata().await?.len();
    if have > size {
        f.set_len(0).await?;
        have = 0;
    }
    let h = hash_prefix(&mut f, have).await?;
    Ok((f, h, have))
}

/// Verify, set the time, flush to disk and atomically move into place.
async fn commit_partial(f: tokio::fs::File, partial: &Path, dest: &Path, ok: bool, mtime: (i64, u32)) -> anyhow::Result<()> {
    if !ok {
        drop(f);
        let _ = tokio::fs::remove_file(partial).await;
        anyhow::bail!("integrity check failed; the file changed or was damaged in transit");
    }
    let f = f.into_std().await;
    let (partial, dest) = (partial.to_path_buf(), dest.to_path_buf());
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let epoch = std::time::UNIX_EPOCH;
        let t = if mtime.0 >= 0 {
            epoch + std::time::Duration::new(mtime.0 as u64, mtime.1.min(999_999_999))
        } else {
            epoch - std::time::Duration::from_secs(mtime.0.unsigned_abs())
        };
        f.set_times(std::fs::FileTimes::new().set_modified(t))?;
        janus_core::flush::file(&f)?;
        drop(f);
        janus_core::execute::replace(&partial, &dest)
    })
    .await??;
    Ok(())
}

/// Stream a file from `offset`, then its full hash. `tick` runs per chunk and
/// may abort; `limits` are waited for before each chunk. Returns an error if the file changed meanwhile.
async fn stream_out<S: AsyncWrite + Unpin>(
    stream: &mut S, path: &Path, offset: u64, size: u64, mtime: (i64, u32), limits: [&Bucket; 2], tick: &mut (dyn FnMut(u64) -> bool + Send),
) -> anyhow::Result<()> {
    let mut f = tokio::fs::File::open(path).await?;
    let mut h = hash_prefix(&mut f, offset).await?;
    let mut buf = vec![0u8; (size as usize).clamp(4096, CHUNK_SIZE)];
    let mut sent = offset;
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 { break; }
        h.update(&buf[..n]);
        for l in limits { l.take(n as u64).await; }
        write_msg(stream, &Message::FileChunk { data: buf[..n].to_vec() }).await?;
        sent += n as u64;
        anyhow::ensure!(tick(n as u64), "cancelled");
    }
    let m = tokio::fs::metadata(path).await?;
    anyhow::ensure!(sent == size && m.len() == size && mtime_of(&m) == mtime, "file changed while it was being sent; compare again");
    write_msg(stream, &Message::FileEnd { blake3: *h.finalize().as_bytes() }).await?;
    Ok(())
}

/// Login messages must arrive promptly, or the stream is dropped.
async fn read_login<S: AsyncRead + Unpin>(s: &mut S) -> anyhow::Result<Message> {
    Ok(tokio::time::timeout(std::time::Duration::from_secs(20), read_msg(s)).await.map_err(|_| anyhow::anyhow!("login timed out"))??)
}

/// Serve one authenticated stream to completion. `binding` identifies the
/// encrypted channel it runs on.
pub async fn serve_connection<S>(mut stream: S, binding: [u8; 32], ctx: Arc<HostContext>) -> anyhow::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let s = &mut stream;
    let (client_id, client_name, client_nonce) = match read_login(s).await? {
        Message::ClientHello { version, device_id, name, nonce } => {
            if version != PROTOCOL_VERSION {
                write_msg(s, &Message::AuthResult {
                    ok: false, trusted: false,
                    message: "the two computers run different Janus versions; update both".into(),
                }).await?;
                anyhow::bail!("version mismatch");
            }
            (device_id, name.chars().take(64).collect::<String>(), nonce)
        }
        _ => anyhow::bail!("expected ClientHello"),
    };
    let my_id = ctx.identity.device_id();
    let server_nonce = random_nonce();
    write_msg(s, &Message::ServerHello {
        version: PROTOCOL_VERSION,
        device_id: my_id,
        name: ctx.name.clone(),
        nonce: server_nonce,
        sig: sig_to_vec(&ctx.identity.sign(&transcript("host", &client_nonce, &my_id, &client_id, &binding))),
    }).await?;
    let Message::ClientAuth { sig } = read_login(s).await? else { anyhow::bail!("expected ClientAuth") };
    let good = vec_to_sig(&sig).is_some_and(|sig| {
        Identity::verify(&client_id, &transcript("client", &server_nonce, &client_id, &my_id, &binding), &sig)
    });
    let trusted = good && ctx.trust.lock().is_trusted(&client_id);
    write_msg(s, &Message::AuthResult {
        ok: good, trusted,
        message: if !good { "authentication failed" } else if trusted { "welcome back" } else { "pairing required" }.into(),
    }).await?;
    anyhow::ensure!(good, "client auth failed");

    loop {
        let msg = match read_msg(s).await {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if let Message::PairStart { msg } = msg {
            host_pair(s, &ctx, &client_id, &client_name, &binding, &msg).await?;
            continue;
        }
        // Checked on every request, so revoking a device takes effect at once.
        if !ctx.trust.lock().is_trusted(&client_id) {
            write_msg(s, &Message::Error { message: "not paired".into() }).await?;
            continue;
        }
        match msg {
            Message::ListShares => {
                let shares = ctx.shares.lock().list().into_iter()
                    .map(|s| ShareInfo { name: s.name, access: s.access }).collect();
                write_msg(s, &Message::ShareList { shares }).await?;
            }
            Message::ScanShare { share, hash } => {
                let root = ctx.shares.lock().get(&share).map(|s| s.root.clone());
                let Some(root) = root else {
                    write_msg(s, &Message::Error { message: "no such share".into() }).await?;
                    continue;
                };
                let res = tokio::task::spawn_blocking(move || {
                    let opts = janus_core::scan::ScanOptions { hash, include_hidden: true };
                    janus_core::scan::scan(&root, opts, Arc::new(std::sync::atomic::AtomicBool::new(false)))
                }).await?;
                // Real host paths stay private: only the number of problems is sent.
                let message = if res.complete { String::new() } else { format!("{} item(s) could not be read on the remote computer", res.errors.len()) };
                let mut it = res.snapshot.entries.into_values().peekable();
                loop {
                    let entries: Vec<FileEntry> = it.by_ref().take(1000).collect();
                    let more = it.peek().is_some();
                    write_msg(s, &Message::ScanResult { ok: true, entries, message: message.clone(), more, complete: res.complete }).await?;
                    if !more { break; }
                }
            }
            Message::GetFile { share, rel, offset, limit } => {
                // Slow down here too: a receiver alone cannot stop data already on its way.
                let theirs = ctx.peer_down.lock().entry(client_id).or_default().clone();
                theirs.set(limit);
                let meta = match ctx.shares.lock().resolve(&share, &rel, false).map_err(|e| e.to_string()) {
                    Ok(p) => std::fs::metadata(&p).map(|m| (p, m)).map_err(|e| e.to_string()),
                    Err(e) => Err(e),
                };
                match meta {
                    Ok((p, m)) if m.is_file() && offset <= m.len() => {
                        let (size, mtime) = (m.len(), mtime_of(&m));
                        write_msg(s, &Message::FileInfo { size, mtime }).await?;
                        if let Err(e) = stream_out(s, &p, offset, size, mtime, [&ctx.limits.up, &theirs], &mut |_| true).await {
                            write_msg(s, &Message::Error { message: e.to_string() }).await?;
                        }
                    }
                    Ok(_) => write_msg(s, &Message::Error { message: "file changed; compare again".into() }).await?,
                    Err(message) => write_msg(s, &Message::Error { message }).await?,
                }
            }
            Message::PutFile { share, rel, size, mtime } => {
                let r = ctx.shares.lock().resolve(&share, &rel, true).map_err(|e| e.to_string());
                let opened = match r {
                    Ok(path) => {
                        let partial = partial_path(&path, &rel, size, mtime);
                        open_partial(&partial, size).await.map(|o| (path, partial, o)).map_err(|e| e.to_string())
                    }
                    Err(e) => Err(e),
                };
                let result = match opened {
                    // Nothing is sent after a refusal, so the stream stays in step.
                    Err(e) => Err(e),
                    Ok((path, partial, (mut f, mut h, have))) => {
                        write_msg(s, &Message::PutReady { offset: have, limit: ctx.limits.down.rate() }).await?;
                        let mut failed: Option<String> = None;
                        let mut got = have;
                        let sum = loop {
                            match read_msg(s).await? {
                                Message::FileChunk { data } => {
                                    got += data.len() as u64;
                                    if got > size { anyhow::bail!("peer sent more data than announced"); }
                                    ctx.limits.down.take(data.len() as u64).await;
                                    h.update(&data);
                                    if failed.is_none() {
                                        if let Err(e) = f.write_all(&data).await { failed = Some(e.to_string()); }
                                    }
                                }
                                Message::FileEnd { blake3 } => break blake3,
                                _ => anyhow::bail!("unexpected message during upload"),
                            }
                        };
                        if failed.is_none() { failed = f.flush().await.err().map(|e| e.to_string()); }
                        match failed {
                            Some(e) => Err(e),
                            None => commit_partial(f, &partial, &path, got == size && *h.finalize().as_bytes() == sum, mtime).await.map_err(|e| e.to_string()),
                        }
                    }
                };
                write_msg(s, &Message::PutResult { ok: result.is_ok(), message: result.err().unwrap_or_default() }).await?;
            }
            Message::MakeDir { share, rel } => {
                let r = ctx.shares.lock().resolve(&share, &rel, true).map_err(|e| e.to_string())
                    .and_then(|p| std::fs::create_dir_all(p).map_err(|e| e.to_string()));
                write_msg(s, &Message::PutResult { ok: r.is_ok(), message: r.err().unwrap_or_default() }).await?;
            }
            Message::DeletePath { share, rel } => {
                let r = ctx.shares.lock().resolve(&share, &rel, true).map_err(|e| e.to_string());
                let r = match r {
                    Ok(p) => tokio::task::spawn_blocking(move || {
                        if p.symlink_metadata().is_ok() { trash::delete(&p).map_err(|e| e.to_string()) } else { Ok(()) }
                    }).await?,
                    Err(e) => Err(e),
                };
                write_msg(s, &Message::DeleteResult { ok: r.is_ok(), message: r.err().unwrap_or_default() }).await?;
            }
            Message::Error { .. } => return Ok(()),
            _ => anyhow::bail!("unexpected message"),
        }
    }
}

fn spake_ids(client: &DeviceId, host: &DeviceId, binding: &[u8; 32]) -> (spake2::Identity, spake2::Identity) {
    let bind = |id: &DeviceId| [&id.0[..], &binding[..]].concat();
    (spake2::Identity::new(&bind(client)), spake2::Identity::new(&bind(host)))
}

fn pair_mac(key: &[u8], role: &str) -> blake3::Hash {
    let k = blake3::derive_key("janus pairing confirmation v2", key);
    blake3::keyed_hash(&k, role.as_bytes())
}

async fn host_pair<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S, ctx: &HostContext, client: &DeviceId, name: &str, binding: &[u8; 32], msg: &[u8],
) -> anyhow::Result<()> {
    let refuse = |message: String| Message::PairResult { ok: false, message, mac: [0; 32] };
    let code = match ctx.pairing.current() {
        Ok(c) => c,
        Err(e) => { write_msg(s, &refuse(e.to_string())).await?; return Ok(()); }
    };
    let (a, b) = spake_ids(client, &ctx.identity.device_id(), binding);
    let (state, reply) = spake2::Spake2::<spake2::Ed25519Group>::start_b(&spake2::Password::new(code.as_bytes()), &a, &b);
    let Ok(key) = state.finish(msg) else { anyhow::bail!("bad pairing message") };
    write_msg(s, &Message::PairReply { msg: reply }).await?;
    let Message::PairConfirm { mac } = read_msg(s).await? else { anyhow::bail!("expected PairConfirm") };
    // blake3::Hash equality is constant-time.
    if let Err(e) = ctx.pairing.finish(&code, pair_mac(&key, "client") == blake3::Hash::from(mac)) {
        write_msg(s, &refuse(e.to_string())).await?;
        return Ok(());
    }
    {
        let mut ts = ctx.trust.lock();
        ts.trust(TrustedDevice { id: *client, name: name.to_string(), paired_at: now_unix() });
        if let Some(p) = &ctx.trust_path {
            if let Err(e) = ts.save(p) { tracing::warn!("cannot save paired devices: {e}"); }
        }
    }
    write_msg(s, &Message::PairResult { ok: true, message: "paired".into(), mac: *pair_mac(&key, "host").as_bytes() }).await?;
    Ok(())
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Client side of one stream. After any transfer error the stream may be out of
/// step: drop it and open a new one (see [`crate::sync::RemoteSession`]).
pub struct Client<S> {
    stream: S,
    binding: [u8; 32],
    my_id: DeviceId,
    pub server_id: DeviceId,
    pub server_name: String,
    pub trusted: bool,
    /// This computer's bandwidth limits.
    pub limits: Arc<Limits>,
    /// The host's download limit, shared by all streams to it.
    pub peer_down: Arc<Bucket>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Client<S> {
    /// Perform the mutual-auth handshake as the client.
    pub async fn connect(mut stream: S, binding: [u8; 32], identity: &Identity, name: &str) -> anyhow::Result<Client<S>> {
        let my_id = identity.device_id();
        let nonce = random_nonce();
        write_msg(&mut stream, &Message::ClientHello { version: PROTOCOL_VERSION, device_id: my_id, name: name.into(), nonce }).await?;
        let (server_id, server_name, server_nonce, sig) = match read_msg(&mut stream).await? {
            Message::ServerHello { device_id, name, nonce, sig, .. } => (device_id, name, nonce, sig),
            Message::AuthResult { message, .. } => anyhow::bail!(message),
            _ => anyhow::bail!("expected ServerHello"),
        };
        let good = vec_to_sig(&sig).is_some_and(|sig| Identity::verify(&server_id, &transcript("host", &nonce, &server_id, &my_id, &binding), &sig));
        anyhow::ensure!(good, "the remote computer could not prove its identity");
        let sig = identity.sign(&transcript("client", &server_nonce, &my_id, &server_id, &binding));
        write_msg(&mut stream, &Message::ClientAuth { sig: sig_to_vec(&sig) }).await?;
        match read_msg(&mut stream).await? {
            Message::AuthResult { ok: true, trusted, .. } => Ok(Client { stream, binding, my_id, server_id, server_name, trusted, limits: Default::default(), peer_down: Default::default() }),
            Message::AuthResult { message, .. } => anyhow::bail!(message),
            _ => anyhow::bail!("expected AuthResult"),
        }
    }

    pub async fn pair(&mut self, code: &str) -> anyhow::Result<()> {
        let code = crate::pairing::normalize_code(code);
        let (a, b) = spake_ids(&self.my_id, &self.server_id, &self.binding);
        let (state, msg) = spake2::Spake2::<spake2::Ed25519Group>::start_a(&spake2::Password::new(code.as_bytes()), &a, &b);
        write_msg(&mut self.stream, &Message::PairStart { msg }).await?;
        let reply = match read_msg(&mut self.stream).await? {
            Message::PairReply { msg } => msg,
            Message::PairResult { message, .. } => anyhow::bail!(message),
            _ => anyhow::bail!("unexpected pairing response"),
        };
        let key = state.finish(&reply).map_err(|_| anyhow::anyhow!("bad pairing message"))?;
        write_msg(&mut self.stream, &Message::PairConfirm { mac: *pair_mac(&key, "client").as_bytes() }).await?;
        match read_msg(&mut self.stream).await? {
            Message::PairResult { ok: true, mac, .. } if pair_mac(&key, "host") == blake3::Hash::from(mac) => {
                self.trusted = true;
                Ok(())
            }
            Message::PairResult { ok: false, message, .. } => anyhow::bail!(message),
            _ => anyhow::bail!("the remote computer does not know this pairing code"),
        }
    }

    pub async fn list_shares(&mut self) -> anyhow::Result<Vec<ShareInfo>> {
        write_msg(&mut self.stream, &Message::ListShares).await?;
        match read_msg(&mut self.stream).await? {
            Message::ShareList { shares } => Ok(shares),
            Message::Error { message } => anyhow::bail!(message),
            _ => anyhow::bail!("unexpected response"),
        }
    }

    /// Ask the host to scan its own disk. Returns the listing, whether it is
    /// complete, and a note about problems.
    pub async fn scan(&mut self, share: &str, hash: bool) -> anyhow::Result<(TreeSnapshot, bool, String)> {
        write_msg(&mut self.stream, &Message::ScanShare { share: share.into(), hash }).await?;
        let mut snap = TreeSnapshot::new(PathBuf::from(format!("remote:{}/{share}", self.server_id.to_hex())));
        loop {
            match read_msg(&mut self.stream).await? {
                Message::ScanResult { entries, complete, more, message, .. } => {
                    for e in entries {
                        // Never let a peer name a path outside the chosen folder.
                        if !e.rel.split('/').any(|c| c == "..") { snap.entries.insert(e.rel.clone(), e); }
                    }
                    if !more { return Ok((snap, complete, message)); }
                }
                Message::Error { message } => anyhow::bail!(message),
                _ => anyhow::bail!("unexpected response"),
            }
        }
    }

    /// Download a file, resuming a partial of the same version if there is one.
    /// `tick` receives transferred bytes and returns false to stop.
    pub async fn get_file(&mut self, share: &str, e: &FileEntry, dest: &Path, tick: &mut (dyn FnMut(u64) -> bool + Send)) -> anyhow::Result<u64> {
        let mt = (e.mtime, e.mtime_nanos);
        let partial = partial_path(dest, &e.rel, e.size, mt);
        let (mut f, mut h, have) = open_partial(&partial, e.size).await?;
        write_msg(&mut self.stream, &Message::GetFile { share: share.into(), rel: e.rel.clone(), offset: have, limit: self.limits.down.rate() }).await?;
        match read_msg(&mut self.stream).await? {
            Message::FileInfo { size, mtime } if size == e.size && mtime == mt => {}
            Message::Error { message } => { drop(f); let _ = tokio::fs::remove_file(&partial).await; anyhow::bail!(message) }
            Message::FileInfo { .. } => { drop(f); let _ = tokio::fs::remove_file(&partial).await; anyhow::bail!("file changed on the remote computer; compare again") }
            _ => anyhow::bail!("expected FileInfo"),
        }
        anyhow::ensure!(tick(have), "cancelled");
        let mut got = have;
        let sum = loop {
            match read_msg(&mut self.stream).await? {
                Message::FileChunk { data } => {
                    got += data.len() as u64;
                    anyhow::ensure!(got <= e.size, "remote sent too much data");
                    self.limits.down.take(data.len() as u64).await;
                    h.update(&data);
                    f.write_all(&data).await?;
                    if !tick(data.len() as u64) { f.flush().await?; anyhow::bail!("cancelled"); }
                }
                Message::FileEnd { blake3 } => break blake3,
                Message::Error { message } => anyhow::bail!(message),
                _ => anyhow::bail!("unexpected message during download"),
            }
        };
        f.flush().await?;
        commit_partial(f, &partial, dest, got == e.size && *h.finalize().as_bytes() == sum, mt).await?;
        Ok(got)
    }

    /// Upload a file to a writable share, resuming on the host's partial.
    pub async fn put_file(&mut self, share: &str, rel: &str, local: &Path, tick: &mut (dyn FnMut(u64) -> bool + Send)) -> anyhow::Result<u64> {
        let m = tokio::fs::metadata(local).await?;
        let (size, mtime) = (m.len(), mtime_of(&m));
        write_msg(&mut self.stream, &Message::PutFile { share: share.into(), rel: rel.into(), size, mtime }).await?;
        let offset = match read_msg(&mut self.stream).await? {
            Message::PutReady { offset, limit } if offset <= size => { self.peer_down.set(limit); offset }
            Message::PutResult { message, .. } | Message::Error { message } => anyhow::bail!(message),
            _ => anyhow::bail!("unexpected put response"),
        };
        anyhow::ensure!(tick(offset), "cancelled");
        stream_out(&mut self.stream, local, offset, size, mtime, [&self.limits.up, &self.peer_down], tick).await?;
        self.expect_ok().await?;
        Ok(size)
    }

    pub async fn make_dir(&mut self, share: &str, rel: &str) -> anyhow::Result<()> {
        write_msg(&mut self.stream, &Message::MakeDir { share: share.into(), rel: rel.into() }).await?;
        self.expect_ok().await
    }

    /// Move a remote file or folder to that computer's Trash / Recycle Bin.
    pub async fn delete(&mut self, share: &str, rel: &str) -> anyhow::Result<()> {
        write_msg(&mut self.stream, &Message::DeletePath { share: share.into(), rel: rel.into() }).await?;
        self.expect_ok().await
    }

    async fn expect_ok(&mut self) -> anyhow::Result<()> {
        match read_msg(&mut self.stream).await? {
            Message::PutResult { ok: true, .. } | Message::DeleteResult { ok: true, .. } => Ok(()),
            Message::PutResult { message, .. } | Message::DeleteResult { message, .. } | Message::Error { message } => anyhow::bail!(message),
            _ => anyhow::bail!("unexpected response"),
        }
    }
}
