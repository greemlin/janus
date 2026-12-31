//! Host- and client-side session logic that runs over any framed async stream.
//!
//! The same code path is exercised in tests over an in-process duplex and over
//! real TCP/QUIC loopback, so "the actual network protocol" is what the tests
//! run. Security properties enforced here:
//! * Mutual authentication: both peers sign the other's random nonce.
//! * Untrusted peers can do nothing except attempt pairing (rate-limited).
//! * Every file/scan/delete request is permission- and path-checked on the host.

use crate::identity::{DeviceId, Identity};
use crate::pairing::{PairingManager, TrustStore, TrustedDevice};
use crate::permissions::{Access, Shares};
use crate::protocol::*;
use ed25519_dalek::Signature;
use parking_lot::Mutex;
use rand::RngCore;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use janus_core::hash::hash_file;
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

/// Serve a single inbound connection to completion.
pub async fn serve_connection<S>(mut stream: S, ctx: Arc<HostContext>) -> anyhow::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    // ---- Handshake ----
    let client_hello = read_msg(&mut stream).await?;
    let (client_id, _client_name, client_nonce) = match client_hello {
        Message::ClientHello { version, device_id, name, nonce } => {
            if version != PROTOCOL_VERSION {
                write_msg(&mut stream, &Message::AuthResult {
                    ok: false, trusted: false,
                    message: format!("unsupported protocol version {version}"),
                }).await?;
                anyhow::bail!("version mismatch");
            }
            (device_id, name, nonce)
        }
        _ => anyhow::bail!("expected ClientHello"),
    };

    // Server signs the client's nonce, and sends its own nonce.
    let server_nonce = random_nonce();
    let server_sig = ctx.identity.sign(&client_nonce);
    write_msg(&mut stream, &Message::ServerHello {
        version: PROTOCOL_VERSION,
        device_id: ctx.identity.device_id(),
        name: ctx.name.clone(),
        nonce: server_nonce,
        sig: sig_to_vec(&server_sig),
    }).await?;

    // Client proves itself by signing server nonce.
    let client_sig = match read_msg(&mut stream).await? {
        Message::ClientAuth { sig } => sig,
        _ => anyhow::bail!("expected ClientAuth"),
    };
    let client_sig = vec_to_sig(&client_sig).ok_or_else(|| anyhow::anyhow!("bad client signature"))?;
    if !Identity::verify(&client_id, &server_nonce, &client_sig) {
        write_msg(&mut stream, &Message::AuthResult {
            ok: false, trusted: false, message: "authentication failed".into(),
        }).await?;
        anyhow::bail!("client auth failed");
    }

    let mut trusted = ctx.trust.lock().is_trusted(&client_id);
    write_msg(&mut stream, &Message::AuthResult {
        ok: true, trusted,
        message: if trusted { "welcome back".into() } else { "pairing required".into() },
    }).await?;

    // ---- Request loop ----
    loop {
        let msg = match read_msg(&mut stream).await {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        };

        // Untrusted peers may ONLY attempt pairing.
        if !trusted {
            match msg {
                Message::PairRequest { code } => {
                    match ctx.pairing.try_pair(&code) {
                        Ok(()) => {
                            let dev = TrustedDevice {
                                id: client_id,
                                name: _client_name.clone(),
                                paired_at: now_unix(),
                            };
                            {
                                let mut ts = ctx.trust.lock();
                                ts.trust(dev);
                                if let Some(p) = &ctx.trust_path {
                                    let _ = ts.save(p);
                                }
                            }
                            trusted = true;
                            write_msg(&mut stream, &Message::PairResult { ok: true, message: "paired".into() }).await?;
                        }
                        Err(e) => {
                            write_msg(&mut stream, &Message::PairResult { ok: false, message: e.to_string() }).await?;
                        }
                    }
                }
                _ => {
                    write_msg(&mut stream, &Message::Error { message: "not paired".into() }).await?;
                }
            }
            continue;
        }

        // Trusted peer requests.
        match msg {
            Message::ListShares => {
                let shares = ctx.shares.lock().list().into_iter()
                    .map(|s| ShareInfo { name: s.name, access: s.access })
                    .collect();
                write_msg(&mut stream, &Message::ShareList { shares }).await?;
            }
            Message::ScanShare { share, hash } => {
                let root = ctx.shares.lock().get(&share).map(|s| s.root.clone());
                match root {
                    Some(root) => {
                        let opts = janus_core::scan::ScanOptions { hash, include_hidden: true };
                        let res = janus_core::scan::scan(&root, opts, Arc::new(std::sync::atomic::AtomicBool::new(false)));
                        let entries: Vec<FileEntry> = res.snapshot.entries.into_values().collect();
                        write_msg(&mut stream, &Message::ScanResult {
                            ok: res.complete, entries,
                            message: if res.complete { String::new() } else { "scan incomplete".into() },
                            complete: res.complete,
                        }).await?;
                    }
                    None => {
                        write_msg(&mut stream, &Message::ScanResult {
                            ok: false, entries: vec![], message: "no such share".into(), complete: false,
                        }).await?;
                    }
                }
            }
            Message::GetFile { share, rel, offset } => {
                let resolved = ctx.shares.lock().resolve(&share, &rel, false);
                match resolved {
                    Ok(path) => {
                        if let Err(e) = send_file(&mut stream, &path, offset).await {
                            write_msg(&mut stream, &Message::Error { message: format!("read failed: {e}") }).await?;
                        }
                    }
                    Err(e) => {
                        write_msg(&mut stream, &Message::Error { message: e.to_string() }).await?;
                    }
                }
            }
            Message::PutFile { share, rel, size, blake3, mtime } => {
                let resolved = ctx.shares.lock().resolve(&share, &rel, true);
                match resolved {
                    Ok(path) => {
                        match recv_file(&mut stream, &path, size, &blake3, mtime).await {
                            Ok(()) => write_msg(&mut stream, &Message::PutResult { ok: true, message: "ok".into() }).await?,
                            Err(e) => write_msg(&mut stream, &Message::PutResult { ok: false, message: e.to_string() }).await?,
                        }
                    }
                    Err(e) => {
                        // consume nothing; report error
                        write_msg(&mut stream, &Message::PutResult { ok: false, message: e.to_string() }).await?;
                    }
                }
            }
            Message::DeletePath { share, rel } => {
                let resolved = ctx.shares.lock().resolve(&share, &rel, true);
                match resolved {
                    Ok(path) => {
                        let r = if path.exists() { trash::delete(&path).map_err(|e| e.to_string()) } else { Ok(()) };
                        match r {
                            Ok(()) => write_msg(&mut stream, &Message::DeleteResult { ok: true, message: "ok".into() }).await?,
                            Err(e) => write_msg(&mut stream, &Message::DeleteResult { ok: false, message: e }).await?,
                        }
                    }
                    Err(e) => write_msg(&mut stream, &Message::DeleteResult { ok: false, message: e.to_string() }).await?,
                }
            }
            Message::Error { .. } => break,
            _ => {
                write_msg(&mut stream, &Message::Error { message: "unexpected message".into() }).await?;
            }
        }
    }
    Ok(())
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Host side: stream a file from `offset` to the client with integrity info.
async fn send_file<S: AsyncWrite + Unpin>(stream: &mut S, path: &Path, offset: u64) -> anyhow::Result<()> {
    use tokio::io::AsyncReadExt;
    let meta = tokio::fs::metadata(path).await?;
    let size = meta.len();
    let full_hash = {
        let p = path.to_path_buf();
        tokio::task::spawn_blocking(move || hash_file(&p)).await??
    };
    let mtime = meta.modified().ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    write_msg(stream, &Message::FileInfo { size, blake3: full_hash, mtime }).await?;

    let mut f = tokio::fs::File::open(path).await?;
    if offset > 0 {
        use tokio::io::AsyncSeekExt;
        f.seek(std::io::SeekFrom::Start(offset)).await?;
    }
    let mut buf = vec![0u8; CHUNK_SIZE];
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        write_msg(stream, &Message::FileChunk { data: buf[..n].to_vec() }).await?;
    }
    write_msg(stream, &Message::FileEnd).await?;
    Ok(())
}

/// Host side: receive a pushed file into `path` using temp + atomic rename,
/// verifying the BLAKE3 and preserving mtime.
#[allow(deprecated)]
async fn recv_file<S: AsyncRead + Unpin>(stream: &mut S, path: &Path, _size: u64, expect_hash: &str, mtime: i64) -> anyhow::Result<()> {
    // Note: PutReady is sent by the higher-level flow in the client helper; here
    // we read chunks directly since the host already resolved the path.
    use tokio::io::AsyncWriteExt;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp = path.with_extension("janus-partial");
    let mut out = tokio::fs::File::create(&tmp).await?;
    let mut hasher = blake3::Hasher::new();
    loop {
        match read_msg(stream).await? {
            Message::FileChunk { data } => {
                hasher.update(&data);
                out.write_all(&data).await?;
            }
            Message::FileEnd => break,
            _ => anyhow::bail!("unexpected message during file upload"),
        }
    }
    out.flush().await?;
    out.sync_all().await?;
    drop(out);
    let got = hasher.finalize().to_hex().to_string();
    if got != expect_hash {
        let _ = tokio::fs::remove_file(&tmp).await;
        anyhow::bail!("integrity check failed");
    }
    tokio::fs::rename(&tmp, path).await?;
    let ft = filetime::FileTime::from_unix_time(mtime, 0);
    let p = path.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || filetime::set_file_mtime(&p, ft)).await;
    Ok(())
}


/// Client-side wrapper over a connected stream.
pub struct Client<S> {
    stream: S,
    pub server_id: Option<DeviceId>,
    pub server_name: String,
    pub trusted: bool,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Client<S> {
    /// Perform the mutual-auth handshake as the client.
    pub async fn connect(mut stream: S, identity: &Identity, name: &str) -> anyhow::Result<Client<S>> {
        let client_nonce = random_nonce();
        write_msg(&mut stream, &Message::ClientHello {
            version: PROTOCOL_VERSION,
            device_id: identity.device_id(),
            name: name.to_string(),
            nonce: client_nonce,
        }).await?;

        let (server_id, server_name, server_nonce, server_sig) = match read_msg(&mut stream).await? {
            Message::ServerHello { device_id, name, nonce, sig, .. } => (device_id, name, nonce, sig),
            Message::AuthResult { message, .. } => anyhow::bail!("server rejected: {message}"),
            _ => anyhow::bail!("expected ServerHello"),
        };
        let server_sig = vec_to_sig(&server_sig).ok_or_else(|| anyhow::anyhow!("bad server signature"))?;
        if !Identity::verify(&server_id, &client_nonce, &server_sig) {
            anyhow::bail!("server authentication failed");
        }

        let my_sig = identity.sign(&server_nonce);
        write_msg(&mut stream, &Message::ClientAuth { sig: sig_to_vec(&my_sig) }).await?;

        let (ok, trusted) = match read_msg(&mut stream).await? {
            Message::AuthResult { ok, trusted, .. } => (ok, trusted),
            _ => anyhow::bail!("expected AuthResult"),
        };
        if !ok {
            anyhow::bail!("authentication failed");
        }
        Ok(Client { stream, server_id: Some(server_id), server_name, trusted })
    }

    pub async fn pair(&mut self, code: &str) -> anyhow::Result<()> {
        write_msg(&mut self.stream, &Message::PairRequest { code: code.to_string() }).await?;
        match read_msg(&mut self.stream).await? {
            Message::PairResult { ok: true, .. } => {
                self.trusted = true;
                Ok(())
            }
            Message::PairResult { ok: false, message } => anyhow::bail!("pairing failed: {message}"),
            _ => anyhow::bail!("unexpected pairing response"),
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

    pub async fn scan(&mut self, share: &str, hash: bool) -> anyhow::Result<(TreeSnapshot, bool)> {
        write_msg(&mut self.stream, &Message::ScanShare { share: share.to_string(), hash }).await?;
        match read_msg(&mut self.stream).await? {
            Message::ScanResult { entries, complete, .. } => {
                let mut snap = TreeSnapshot::new(PathBuf::from(format!("remote:{share}")));
                for e in entries {
                    snap.entries.insert(e.rel.clone(), e);
                }
                Ok((snap, complete))
            }
            Message::Error { message } => anyhow::bail!(message),
            _ => anyhow::bail!("unexpected response"),
        }
    }

    /// Pull a file from the host into `dest`, resuming from any existing partial,
    /// using temp + atomic rename and verifying integrity.
    #[allow(deprecated)]
    pub async fn get_file(&mut self, share: &str, rel: &str, dest: &Path) -> anyhow::Result<u64> {
        use tokio::io::AsyncWriteExt;
        let partial = dest.with_extension("janus-partial");
        let resume_from = tokio::fs::metadata(&partial).await.map(|m| m.len()).unwrap_or(0);

        write_msg(&mut self.stream, &Message::GetFile {
            share: share.to_string(), rel: rel.to_string(), offset: resume_from,
        }).await?;

        let (size, expect_hash, mtime) = match read_msg(&mut self.stream).await? {
            Message::FileInfo { size, blake3, mtime } => (size, blake3, mtime),
            Message::Error { message } => anyhow::bail!(message),
            _ => anyhow::bail!("expected FileInfo"),
        };

        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        // Open the partial for append when resuming, else create fresh.
        let mut out = if resume_from > 0 {
            tokio::fs::OpenOptions::new().append(true).open(&partial).await?
        } else {
            tokio::fs::File::create(&partial).await?
        };

        let mut written = resume_from;
        loop {
            match read_msg(&mut self.stream).await? {
                Message::FileChunk { data } => {
                    out.write_all(&data).await?;
                    written += data.len() as u64;
                }
                Message::FileEnd => break,
                Message::Error { message } => anyhow::bail!(message),
                _ => anyhow::bail!("unexpected message during download"),
            }
        }
        out.flush().await?;
        out.sync_all().await?;
        drop(out);

        // Verify integrity of the full assembled file.
        let p = partial.clone();
        let got = tokio::task::spawn_blocking(move || hash_file(&p)).await??;
        if got != expect_hash {
            anyhow::bail!("integrity verification failed (expected {expect_hash}, got {got})");
        }
        let _ = size; // size is informational; hash is authoritative
        tokio::fs::rename(&partial, dest).await?;
        let ft = filetime::FileTime::from_unix_time(mtime, 0);
        let d = dest.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || filetime::set_file_mtime(&d, ft)).await;
        Ok(written)
    }

    /// Push a local file to a ReadWrite host share.
    pub async fn put_file(&mut self, share: &str, rel: &str, local: &Path) -> anyhow::Result<()> {
        use tokio::io::AsyncReadExt;
        let meta = tokio::fs::metadata(local).await?;
        let size = meta.len();
        let mtime = meta.modified().ok()
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64).unwrap_or(0);
        let lp = local.to_path_buf();
        let hash = tokio::task::spawn_blocking(move || hash_file(&lp)).await??;

        write_msg(&mut self.stream, &Message::PutFile {
            share: share.to_string(), rel: rel.to_string(), size, blake3: hash, mtime,
        }).await?;

        let mut f = tokio::fs::File::open(local).await?;
        let mut buf = vec![0u8; CHUNK_SIZE];
        loop {
            let n = f.read(&mut buf).await?;
            if n == 0 { break; }
            write_msg(&mut self.stream, &Message::FileChunk { data: buf[..n].to_vec() }).await?;
        }
        write_msg(&mut self.stream, &Message::FileEnd).await?;

        match read_msg(&mut self.stream).await? {
            Message::PutResult { ok: true, .. } => Ok(()),
            Message::PutResult { ok: false, message } => anyhow::bail!(message),
            _ => anyhow::bail!("unexpected put response"),
        }
    }

    pub async fn delete(&mut self, share: &str, rel: &str) -> anyhow::Result<()> {
        write_msg(&mut self.stream, &Message::DeletePath { share: share.to_string(), rel: rel.to_string() }).await?;
        match read_msg(&mut self.stream).await? {
            Message::DeleteResult { ok: true, .. } => Ok(()),
            Message::DeleteResult { ok: false, message } => anyhow::bail!(message),
            _ => anyhow::bail!("unexpected delete response"),
        }
    }

    pub fn is_share_writable(shares: &[ShareInfo], name: &str) -> bool {
        shares.iter().any(|s| s.name == name && s.access == Access::ReadWrite)
    }
}
