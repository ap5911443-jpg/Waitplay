//! Bridge authentication token: where the bridge publishes it and where clients look for it.
//!
//! There is exactly one place, the per-user signal directory (`<temp>/waitplay/.bridge-token`, owner-only). Clients never read a
//! token from the current directory or from the source tree: a file in an arbitrary folder could be planted by another program.

use crate::paths;
use std::fs;
use std::path::PathBuf;

const FILE: &str = ".bridge-token";

/// The one file the bridge writes and clients read.
pub fn token_file() -> PathBuf {
    paths::signal_dir().join(FILE)
}

/// `BRIDGE_AUTH_TOKEN`, else the token file; empty when there is none.
pub fn find_token() -> String {
    if let Ok(t) = std::env::var("BRIDGE_AUTH_TOKEN") {
        let t = t.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    match fs::read_to_string(token_file()) {
        Ok(t) => t.trim().to_string(),
        Err(_) => String::new(),
    }
}

/// What the bridge answers to `GET /health` with `x-bridge-nonce: <nonce>`: a hash only the holder of `token` can make. A client checks it
/// before it sends the token anywhere, so a program that got to the bridge's port first learns nothing and cannot answer a permission
/// request as if it were the bridge.
pub fn proof(token: &str, nonce: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"vibeplay-bridge-proof\0");
    h.update(token.as_bytes());
    h.update(b"\0");
    h.update(nonce.as_bytes());
    h.finalize().iter().map(|b| format!("{:02x}", b)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proof_needs_the_token_and_the_nonce() {
        let p = proof("tok", "nonce-0001");
        assert_eq!(p.len(), 64);
        assert_eq!(p, proof("tok", "nonce-0001"));
        assert_ne!(p, proof("tok2", "nonce-0001"));
        assert_ne!(p, proof("tok", "nonce-0002"));
    }

    #[test]
    fn the_token_comes_from_the_signal_directory_only() {
        assert_eq!(token_file(), paths::signal_dir().join(".bridge-token"));
    }
}
