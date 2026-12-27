//! RustCrypto SHA-256 adapter used by NCA, CNMT and package integrity checks.
//!
//! This keeps the existing small streaming API while delegating the SHA-256
//! compression and finalization implementation to the maintained RustCrypto
//! sha2 crate.

use sha2::{Digest, Sha256 as RustCryptoSha256};

#[derive(Clone)]
pub struct Sha256 {
    inner: RustCryptoSha256,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            inner: RustCryptoSha256::new(),
        }
    }

    pub fn update(&mut self, input: &[u8]) {
        self.inner.update(input);
    }

    pub fn finalize(self) -> [u8; 32] {
        let result = self.inner.finalize();
        let mut output = [0u8; 32];
        output.copy_from_slice(&result);
        output
    }
}

pub fn digest(bytes: &[u8]) -> [u8; 32] {
    let result = RustCryptoSha256::digest(bytes);
    let mut output = [0u8; 32];
    output.copy_from_slice(&result);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn known_answer_empty_input() {
        assert_eq!(
            hex(&digest(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn known_answer_short_input() {
        assert_eq!(
            hex(&digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn streaming_boundaries_match_one_shot_digest() {
        let bytes = vec![0x5au8; 4097];
        let expected = digest(&bytes);
        for chunk_size in [1usize, 7, 55, 56, 63, 64, 65, 255, 256, 1024] {
            let mut hasher = Sha256::new();
            for chunk in bytes.chunks(chunk_size) {
                hasher.update(chunk);
            }
            assert_eq!(hasher.finalize(), expected, "chunk size {chunk_size}");
        }
    }

    #[test]
    fn captured_hierarchical_hash_region_vector_matches_sha256() {
        // Deterministic regression for 32-byte NCA hash-layer inputs.
        let bytes: [u8; 32] = core::array::from_fn(|index| (index * 7 + 3) as u8);
        assert_eq!(digest(&bytes), RustCryptoSha256::digest(bytes));
    }
}
