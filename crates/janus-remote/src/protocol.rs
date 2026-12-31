//! Wire protocol: message types plus length-prefixed bincode framing over any
//! `AsyncRead`/`AsyncWrite` stream (tokio duplex, TCP, or QUIC bi-stream).
//!
//! Keeping the protocol transport-agnostic lets us unit-test the full host/client
//! conversation over an in-process duplex and over real TCP/QUIC loopback with
//! the exact same code that production uses.

use crate::identity::DeviceId;
use crate::permissions::Access;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use janus_core::model::FileEntry;

/// Chunk size for file streaming (256 KiB): a good balance for mixed small and
/// large files over a network.
pub const CHUNK_SIZE: usize = 256 * 1024;

/// Maximum frame size we will accept (guards against a hostile peer; file data
/// is chunked so no legitimate frame should approach this).
pub const MAX_FRAME: u32 = 8 * 1024 * 1024;

/// Protocol version for forward-compatibility checks during the handshake.
pub const PROTOCOL_VERSION: u16 = 3;

/// Info about a share exposed to a peer (never reveals the real host path).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShareInfo {
    pub name: String,
    pub access: Access,
}

/// A single protocol message.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Message {
    // ---- Handshake / mutual authentication ----
    ClientHello {
        version: u16,
        device_id: DeviceId,
        name: String,
        /// Random nonce the server must sign to prove its identity.
        nonce: [u8; 32],
    },
    ServerHello {
        version: u16,
        device_id: DeviceId,
        name: String,
        /// Server's nonce for the client to sign.
        nonce: [u8; 32],
        /// Server's signature over the client's nonce.
        sig: Vec<u8>,
    },
    ClientAuth {
        /// Client's signature over the server's nonce.
        sig: Vec<u8>,
    },
    /// Sent by server to indicate the handshake outcome.
    AuthResult {
        ok: bool,
        /// True if this peer is already trusted; false means pairing is required.
        trusted: bool,
        message: String,
    },

    // ---- Pairing ----
    /// SPAKE2 exchange: the code itself is never sent.
    PairStart {
        msg: Vec<u8>,
    },
    PairReply {
        msg: Vec<u8>,
    },
    /// Client proves it derived the same key.
    PairConfirm {
        mac: [u8; 32],
    },
    PairResult {
        ok: bool,
        message: String,
        /// Host's own proof, checked by the client before it trusts the host.
        mac: [u8; 32],
    },

    // ---- Share discovery ----
    ListShares,
    ShareList {
        shares: Vec<ShareInfo>,
    },

    // ---- Scan ----
    ScanShare {
        share: String,
        hash: bool,
    },
    ScanResult {
        ok: bool,
        /// Entries of the remote snapshot (rel-keyed order preserved).
        entries: Vec<FileEntry>,
        message: String,
        /// More batches follow.
        more: bool,
        /// Whether the remote scan completed fully (false => never infer deletions).
        complete: bool,
    },

    // ---- File transfer (pull): client requests a file from the host ----
    GetFile {
        share: String,
        rel: String,
        /// Resume offset in bytes.
        offset: u64, limit: u64,
    },
    /// Sent before the chunks: total size and modified time.
    FileInfo {
        size: u64,
        mtime: (i64, u32),
    },
    FileChunk {
        data: Vec<u8>,
    },
    /// Ends a transfer; BLAKE3 of the whole file (including any resumed part).
    FileEnd {
        blake3: [u8; 32],
    },

    // ---- File transfer (push): client sends a file to the host (ReadWrite) ----
    PutFile {
        share: String,
        rel: String,
        size: u64,
        mtime: (i64, u32),
    },
    MakeDir {
        share: String,
        rel: String,
    },
    /// Host's answer to a PutFile: offset to resume from (0 if fresh).
    PutReady {
        offset: u64, limit: u64,
    },
    PutResult {
        ok: bool,
        message: String,
    },

    // ---- Delete (ReadWrite shares, mirror/two-way) ----
    DeletePath {
        share: String,
        rel: String,
    },
    DeleteResult {
        ok: bool,
        message: String,
    },

    // ---- Generic error ----
    Error {
        message: String,
    },
}

/// Write one framed message.
pub async fn write_msg<W: AsyncWrite + Unpin>(w: &mut W, msg: &Message) -> std::io::Result<()> {
    let body = bincode::serialize(msg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    if body.len() as u64 > MAX_FRAME as u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    w.write_all(&(body.len() as u32).to_be_bytes()).await?;
    w.write_all(&body).await?;
    w.flush().await?;
    Ok(())
}

/// Read one framed message.
pub async fn read_msg<R: AsyncRead + Unpin>(r: &mut R) -> std::io::Result<Message> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf);
    if len > MAX_FRAME {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body).await?;
    bincode::deserialize(&body)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frame_roundtrip_over_duplex() {
        let (mut a, mut b) = tokio::io::duplex(64 * 1024);
        let msg = Message::ListShares;
        write_msg(&mut a, &msg).await.unwrap();
        let got = read_msg(&mut b).await.unwrap();
        assert!(matches!(got, Message::ListShares));
    }

    #[tokio::test]
    async fn file_chunk_roundtrip() {
        let (mut a, mut b) = tokio::io::duplex(1024 * 1024);
        let data = vec![7u8; CHUNK_SIZE];
        write_msg(&mut a, &Message::FileChunk { data: data.clone() }).await.unwrap();
        match read_msg(&mut b).await.unwrap() {
            Message::FileChunk { data: got } => assert_eq!(got, data),
            _ => panic!("wrong msg"),
        }
    }
}
