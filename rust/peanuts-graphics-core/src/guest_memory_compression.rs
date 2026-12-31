//! Bounded pure-Rust compression for cold 4 KiB guest-memory pages.
//!
//! Fast pages use the LZ4 block format; pages selected for deeper cold storage
//! use the interoperable Zstandard frame format. Every stored page records its
//! exact uncompressed length and SHA-256 digest, and decode is capped at one
//! guest page before the restored bytes are made visible to the runtime.

use crate::sha256;
use lz4_flex::block;
use zstandard::{
    decode_all_with_options, encode_all_with_options, DecoderOptions, EncoderOptions,
};

pub const GUEST_PAGE_SIZE: usize = 4096;
pub const MINIMUM_COMPRESSION_SAVINGS_BYTES: usize = 64;
pub const MAXIMUM_COMPRESSED_PAGE_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageCompressionTier {
    /// Low-latency LZ4 block compression for recently-cold pages.
    FastLz4,
    /// Higher-ratio Zstandard compression for pages cold for longer.
    DeepZstandard,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageCompressionCodec {
    Lz4Block,
    Zstandard,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PageCompressionError {
    InvalidPageLength,
    InvalidCompressedLength,
    UnsupportedCodec,
    CorruptPayload,
    ChecksumMismatch,
    AllocationFailure,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompressedGuestPage {
    codec: PageCompressionCodec,
    uncompressed_len: u32,
    checksum: [u8; 32],
    payload: Vec<u8>,
}

impl CompressedGuestPage {
    pub fn compress(
        input: &[u8],
        tier: PageCompressionTier,
    ) -> Result<Option<Self>, PageCompressionError> {
        if input.len() != GUEST_PAGE_SIZE {
            return Err(PageCompressionError::InvalidPageLength);
        }
        let payload = match tier {
            PageCompressionTier::FastLz4 => block::compress_prepend_size(input),
            PageCompressionTier::DeepZstandard => {
                let options = EncoderOptions {
                    checksum: true,
                    ..EncoderOptions::default()
                };
                encode_all_with_options(input, options)
                    .map_err(|_| PageCompressionError::CorruptPayload)?
            }
        };
        if payload.len() > MAXIMUM_COMPRESSED_PAGE_BYTES {
            return Ok(None);
        }
        if payload.len().saturating_add(MINIMUM_COMPRESSION_SAVINGS_BYTES) >= input.len() {
            return Ok(None);
        }
        let codec = match tier {
            PageCompressionTier::FastLz4 => PageCompressionCodec::Lz4Block,
            PageCompressionTier::DeepZstandard => PageCompressionCodec::Zstandard,
        };
        Ok(Some(Self {
            codec,
            uncompressed_len: GUEST_PAGE_SIZE as u32,
            checksum: sha256::digest(input),
            payload,
        }))
    }

    pub fn codec(&self) -> PageCompressionCodec {
        self.codec
    }

    pub fn uncompressed_len(&self) -> usize {
        self.uncompressed_len as usize
    }

    pub fn compressed_len(&self) -> usize {
        self.payload.len()
    }

    pub fn savings_bytes(&self) -> usize {
        self.uncompressed_len().saturating_sub(self.compressed_len())
    }

    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// Restore into caller-owned memory, refusing oversized, truncated,
    /// concatenated or checksum-invalid payloads before publishing the page.
    pub fn decompress_into(
        &self,
        output: &mut [u8],
    ) -> Result<(), PageCompressionError> {
        if self.uncompressed_len as usize != GUEST_PAGE_SIZE || output.len() != GUEST_PAGE_SIZE {
            return Err(PageCompressionError::InvalidCompressedLength);
        }
        let restored = match self.codec {
            PageCompressionCodec::Lz4Block => {
                let (declared_len, _) = block::uncompressed_size(&self.payload)
                    .map_err(|_| PageCompressionError::CorruptPayload)?;
                if declared_len != GUEST_PAGE_SIZE {
                    return Err(PageCompressionError::InvalidCompressedLength);
                }
                block::decompress_size_prepended(&self.payload)
                    .map_err(|_| PageCompressionError::CorruptPayload)?
            }
            PageCompressionCodec::Zstandard => {
                let options = DecoderOptions {
                    max_window_size: Some(GUEST_PAGE_SIZE as u64),
                    max_output_size: Some(GUEST_PAGE_SIZE),
                    verify_checksum: true,
                    single_frame: true,
                    ..DecoderOptions::default()
                };
                decode_all_with_options(&self.payload, options)
                    .map_err(|_| PageCompressionError::CorruptPayload)?
            }
        };
        if restored.len() != GUEST_PAGE_SIZE {
            return Err(PageCompressionError::InvalidCompressedLength);
        }
        if sha256::digest(&restored) != self.checksum {
            return Err(PageCompressionError::ChecksumMismatch);
        }
        output.copy_from_slice(&restored);
        Ok(())
    }

    pub fn try_clone(&self) -> Result<Self, PageCompressionError> {
        let mut payload = Vec::new();
        payload.try_reserve_exact(self.payload.len())
            .map_err(|_| PageCompressionError::AllocationFailure)?;
        payload.extend_from_slice(&self.payload);
        Ok(Self {
            codec: self.codec,
            uncompressed_len: self.uncompressed_len,
            checksum: self.checksum,
            payload,
        })
    }
}

pub fn abi_self_check() -> bool {
    GUEST_PAGE_SIZE == 4096
        && MINIMUM_COMPRESSION_SAVINGS_BYTES < GUEST_PAGE_SIZE
        && MAXIMUM_COMPRESSED_PAGE_BYTES >= GUEST_PAGE_SIZE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patterned_page() -> [u8; GUEST_PAGE_SIZE] {
        let mut page = [0u8; GUEST_PAGE_SIZE];
        for (index, byte) in page.iter_mut().enumerate() {
            *byte = ((index / 128) % 7) as u8;
        }
        page
    }

    #[test]
    fn lz4_fast_tier_compresses_and_restores_exact_guest_page() {
        let source = patterned_page();
        let compressed = CompressedGuestPage::compress(
            &source,
            PageCompressionTier::FastLz4,
        ).unwrap().unwrap();
        assert_eq!(compressed.codec(), PageCompressionCodec::Lz4Block);
        assert!(compressed.compressed_len() + MINIMUM_COMPRESSION_SAVINGS_BYTES < source.len());
        let mut restored = [0u8; GUEST_PAGE_SIZE];
        compressed.decompress_into(&mut restored).unwrap();
        assert_eq!(restored, source);
    }

    #[test]
    fn zstandard_deep_tier_compresses_and_restores_exact_guest_page() {
        let source = patterned_page();
        let compressed = CompressedGuestPage::compress(
            &source,
            PageCompressionTier::DeepZstandard,
        ).unwrap().unwrap();
        assert_eq!(compressed.codec(), PageCompressionCodec::Zstandard);
        let mut restored = [0u8; GUEST_PAGE_SIZE];
        compressed.decompress_into(&mut restored).unwrap();
        assert_eq!(restored, source);
    }

    #[test]
    fn incompressible_page_is_not_stored_as_a_larger_blob() {
        let mut source = [0u8; GUEST_PAGE_SIZE];
        let mut state = 0xA5A5_1234u32;
        for byte in &mut source {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            *byte = state as u8;
        }
        assert_eq!(
            CompressedGuestPage::compress(&source, PageCompressionTier::FastLz4).unwrap(),
            None,
        );
    }

    #[test]
    fn decoder_rejects_bad_page_length_and_corrupted_payload() {
        let source = patterned_page();
        assert_eq!(
            CompressedGuestPage::compress(&source[..GUEST_PAGE_SIZE - 1], PageCompressionTier::FastLz4),
            Err(PageCompressionError::InvalidPageLength),
        );
        let mut compressed = CompressedGuestPage::compress(
            &source,
            PageCompressionTier::FastLz4,
        ).unwrap().unwrap();
        compressed.payload[0] ^= 0xFF;
        let mut restored = [0u8; GUEST_PAGE_SIZE];
        assert_eq!(
            compressed.decompress_into(&mut restored),
            Err(PageCompressionError::InvalidCompressedLength),
        );
    }

    #[test]
    fn compressed_page_clone_owns_an_independent_payload() {
        let source = patterned_page();
        let compressed = CompressedGuestPage::compress(
            &source,
            PageCompressionTier::DeepZstandard,
        ).unwrap().unwrap();
        let clone = compressed.try_clone().unwrap();
        assert_eq!(clone, compressed);
    }
}
