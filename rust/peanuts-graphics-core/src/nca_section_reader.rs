//! Bounded random-access plaintext view over an AES-CTR encrypted NCA section.
//!
//! The wrapper keeps NCA-specific offset calculation in Rust and decrypts only
//! the requested range. It does not authenticate bytes: callers must verify
//! the NCA hierarchical SHA-256 tree before treating plaintext as trusted.

use crate::nca_crypto::{decrypt_aes_ctr_at_offset, AES_BLOCK_SIZE};
use crate::package::{ReadAt, SourceReadError};
use zeroize::Zeroize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NcaCtrReadError {
    InvalidKeySize,
    SourceChanged,
    OutOfBounds,
    OffsetOverflow,
}

pub struct NcaCtrReadAt<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    section_offset: u64,
    size: u64,
    upper_iv: u64,
    key: [u8; AES_BLOCK_SIZE],
}

impl<'a> NcaCtrReadAt<'a> {
    /// Create a bounded view of one encrypted NCA section.
    ///
    /// `section_offset` is the section's byte offset from the beginning of
    /// the containing NCA entry. `size` is its exact byte length.
    pub fn new(
        source: &'a dyn ReadAt,
        section_offset: u64,
        size: u64,
        key: &[u8],
        upper_iv: u64,
    ) -> Result<Self, NcaCtrReadError> {
        if key.len() != AES_BLOCK_SIZE {
            return Err(NcaCtrReadError::InvalidKeySize);
        }
        if !source.is_stable() {
            return Err(NcaCtrReadError::SourceChanged);
        }
        let source_len = source.len();
        if section_offset > source_len || size > source_len - section_offset {
            return Err(NcaCtrReadError::OutOfBounds);
        }
        let end = section_offset.checked_add(size)
            .ok_or(NcaCtrReadError::OffsetOverflow)?;
        if end > i64::MAX as u64 {
            return Err(NcaCtrReadError::OffsetOverflow);
        }

        let mut secret = [0u8; AES_BLOCK_SIZE];
        secret.copy_from_slice(key);
        Ok(Self {
            source,
            source_len,
            section_offset,
            size,
            upper_iv,
            key: secret,
        })
    }
}

impl ReadAt for NcaCtrReadAt<'_> {
    fn len(&self) -> u64 {
        if self.is_stable() { self.size } else { 0 }
    }

    fn is_stable(&self) -> bool {
        self.source.is_stable() && self.source.len() == self.source_len
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        if !self.is_stable() {
            return Err(SourceReadError::SourceChanged);
        }
        let requested = u64::try_from(output.len())
            .map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.size || requested > self.size - offset {
            return Err(SourceReadError::OutOfBounds);
        }
        let absolute_offset = self.section_offset.checked_add(offset)
            .ok_or(SourceReadError::OutOfBounds)?;
        self.source.read_exact_at(absolute_offset, output, self.source_len)?;

        if decrypt_aes_ctr_at_offset(
            output,
            &self.key,
            self.upper_iv,
            absolute_offset,
        ).is_err() {
            output.zeroize();
            return Err(SourceReadError::ReadFailed);
        }
        if !self.is_stable() {
            output.zeroize();
            return Err(SourceReadError::SourceChanged);
        }
        Ok(())
    }
}

impl Drop for NcaCtrReadAt<'_> {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::SliceSource;

    #[test]
    fn decrypts_unaligned_random_access_ranges_with_absolute_nca_offsets() {
        let key: [u8; AES_BLOCK_SIZE] = core::array::from_fn(|index| index as u8);
        let upper_iv = 0x1020_3040_5060_7080;
        let section_offset = 0x37u64;
        let plaintext: Vec<u8> = (0..173).map(|index| (index * 29) as u8).collect();
        let mut encrypted_source = vec![0xA5; 512];
        encrypted_source[section_offset as usize..section_offset as usize + plaintext.len()]
            .copy_from_slice(&plaintext);
        crate::nca_crypto::decrypt_aes_ctr_at_offset(
            &mut encrypted_source[section_offset as usize..section_offset as usize + plaintext.len()],
            &key,
            upper_iv,
            section_offset,
        ).unwrap();

        let source = SliceSource::new(&encrypted_source);
        let view = NcaCtrReadAt::new(
            &source,
            section_offset,
            plaintext.len() as u64,
            &key,
            upper_iv,
        ).unwrap();

        let mut first = [0u8; 31];
        view.read_at(7, &mut first).unwrap();
        assert_eq!(&first, &plaintext[7..38]);

        let mut across_counter_boundary = [0u8; 49];
        view.read_at(15, &mut across_counter_boundary).unwrap();
        assert_eq!(&across_counter_boundary, &plaintext[15..64]);

        let mut full = vec![0u8; plaintext.len()];
        view.read_at(0, &mut full).unwrap();
        assert_eq!(full, plaintext);
    }

    #[test]
    fn rejects_invalid_keys_and_ranges_before_reading() {
        let bytes = [0u8; 128];
        let source = SliceSource::new(&bytes);
        assert_eq!(
            NcaCtrReadAt::new(&source, 0, 32, &[0; 15], 0).err(),
            Some(NcaCtrReadError::InvalidKeySize)
        );
        assert_eq!(
            NcaCtrReadAt::new(&source, 120, 16, &[0; 16], 0).err(),
            Some(NcaCtrReadError::OutOfBounds)
        );
        let view = NcaCtrReadAt::new(&source, 16, 32, &[0; 16], 0).unwrap();
        let mut output = [0xCC; 17];
        assert_eq!(view.read_at(16, &mut output), Err(SourceReadError::OutOfBounds));
        assert_eq!(output, [0xCC; 17]);
    }

    #[test]
    fn detects_source_mutation_and_clears_partial_output() {
        struct MutableSource {
            bytes: std::cell::RefCell<Vec<u8>>,
            stable: std::cell::Cell<bool>,
        }
        impl ReadAt for MutableSource {
            fn len(&self) -> u64 { self.bytes.borrow().len() as u64 }
            fn is_stable(&self) -> bool { self.stable.get() }
            fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
                let start = usize::try_from(offset).map_err(|_| SourceReadError::OutOfBounds)?;
                let end = start.checked_add(output.len()).ok_or(SourceReadError::OutOfBounds)?;
                let bytes = self.bytes.borrow();
                let range = bytes.get(start..end).ok_or(SourceReadError::OutOfBounds)?;
                output.copy_from_slice(range);
                Ok(())
            }
        }
        let source = MutableSource {
            bytes: std::cell::RefCell::new(vec![0x5A; 64]),
            stable: std::cell::Cell::new(true),
        };
        let view = NcaCtrReadAt::new(&source, 0, 64, &[0; 16], 0).unwrap();
        source.stable.set(false);
        let mut output = [0xCC; 16];
        assert_eq!(view.read_at(0, &mut output), Err(SourceReadError::SourceChanged));
        assert_eq!(output, [0xCC; 16]);
    }
}
