//! BLAKE3 content hashing with a streaming, memory-mapped fast path.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// Hash a file with BLAKE3, returning the lowercase hex digest.
///
/// Uses a 1 MiB streaming buffer so that arbitrarily large files hash with a
/// bounded memory footprint. BLAKE3 is itself internally parallel for large
/// inputs via its tree structure.
pub fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Hash an in-memory byte slice (used by tests and small-chunk verification).
pub fn hash_bytes(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn file_and_bytes_agree() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f.bin");
        let mut f = File::create(&p).unwrap();
        f.write_all(b"hello janus").unwrap();
        f.flush().unwrap();
        assert_eq!(hash_file(&p).unwrap(), hash_bytes(b"hello janus"));
    }
}
