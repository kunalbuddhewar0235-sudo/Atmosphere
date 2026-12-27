//! Random-access NCA AES-CTR section source.
//!
//! The wrapped source represents one complete NCA entry (offset zero is the
//! beginning of that NCA). Reads from this adapter are section-relative, while
//! the CTR block counter is derived from the corresponding absolute NCA byte
//! offset. It performs no allocation and never materializes an entire section.
//!
//! AES-CTR does not authenticate plaintext. Callers must verify the applicable
//! NCA integrity structure before trusting bytes returned by this source.

use zeroize::Zeroize;

use crate::{
    nca_crypto::{decrypt_aes_ctr_at_offset, SecretKey16},
    nca_main_header::NcaMainHeaderMetadataFfi,
    package::{ReadAt, SourceReadError},
};

pub const NCA_FS_HEADER_SIZE: usize = 0x200;
pub const NCA_FS_HEADER_VERSION: u16 = 2;
pub const NCA_FS_ENCRYPTION_AES_CTR: u8 = 3;
const CTR_GENERATION_OFFSET: usize = 0x140;
const CTR_SECURE_VALUE_OFFSET: usize = 0x144;
const MAXIMUM_CTR_ABSOLUTE_OFFSET: u64 = i64::MAX as u64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NcaCtrReaderError {
    FileSystemHeaderTooSmall,
    UnsupportedFileSystemHeaderVersion(u16),
    UnsupportedEncryptionType(u8),
    InvalidFileSystemHeader,
    InvalidSectionRange,
    SourceChanged,
    SourceRangeOutOfBounds,
}

/// Parse the AES-CTR upper IV from a decrypted 0x200-byte NCA FS header.
///
/// Atmosphère stores this value as a 64-bit union whose first little-endian
/// u32 is Generation and whose second little-endian u32 is SecureValue.
/// Its AES-CTR storage serializes the resulting u64 in big-endian order.
pub fn parse_nca_aes_ctr_upper_iv(
    fs_header: &[u8],
) -> Result<u64, NcaCtrReaderError> {
    let metadata = crate::nca_fs_header::parse_nca_fs_header(fs_header).map_err(|error| {
        match error {
            crate::nca_fs_header::NcaFsHeaderError::HeaderTooSmall =>
                NcaCtrReaderError::FileSystemHeaderTooSmall,
            crate::nca_fs_header::NcaFsHeaderError::UnsupportedVersion(version) =>
                NcaCtrReaderError::UnsupportedFileSystemHeaderVersion(version),
            crate::nca_fs_header::NcaFsHeaderError::InvalidEncryptionType(value) =>
                NcaCtrReaderError::UnsupportedEncryptionType(value),
            _ => NcaCtrReaderError::InvalidFileSystemHeader,
        }
    })?;
    if metadata.encryption_type != crate::nca_fs_header::NcaEncryptionType::AesCtr {
        return Err(NcaCtrReaderError::UnsupportedEncryptionType(metadata.encryption_type as u8));
    }
    Ok(metadata.aes_ctr_upper_iv)
}

/// A bounded, decrypting view over one NCA filesystem section.
///
/// `source` must be a ReadAt view whose byte zero is the beginning of the
/// containing NCA entry (for example, a PFS0EntrySource for an NCA). The
/// section offset is measured from that same NCA-entry origin. The key remains
/// owned by the caller and is zeroized when its SecretKey16 guard is dropped.
pub struct NcaCtrSectionSource<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    key: &'a SecretKey16,
    upper_iv: u64,
    section_offset: u64,
    section_size: u64,
}

impl<'a> NcaCtrSectionSource<'a> {
    pub fn new(
        source: &'a dyn ReadAt,
        key: &'a SecretKey16,
        upper_iv: u64,
        section_offset: u64,
        section_size: u64,
    ) -> Result<Self, NcaCtrReaderError> {
        if !source.is_stable() {
            return Err(NcaCtrReaderError::SourceChanged);
        }
        if section_size == 0
            || section_offset < crate::nca_crypto::NCA_HEADER_REGION_SIZE as u64
            || section_offset % 0x200 != 0
        {
            return Err(NcaCtrReaderError::InvalidSectionRange);
        }
        let source_len = source.len();
        if !source.is_stable() || source.len() != source_len {
            return Err(NcaCtrReaderError::SourceChanged);
        }
        let section_end = section_offset
            .checked_add(section_size)
            .ok_or(NcaCtrReaderError::InvalidSectionRange)?;
        if section_end > source_len || section_end > MAXIMUM_CTR_ABSOLUTE_OFFSET {
            return Err(NcaCtrReaderError::SourceRangeOutOfBounds);
        }

        Ok(Self {
            source,
            source_len,
            key,
            upper_iv,
            section_offset,
            section_size,
        })
    }

    /// Construct a decrypting view from an already validated NCA main
    /// header and the corresponding decrypted 0x200-byte FS header.
    pub fn from_file_system(
        source: &'a dyn ReadAt,
        key: &'a SecretKey16,
        main_header: &NcaMainHeaderMetadataFfi,
        fs_header: &[u8],
        file_system_index: usize,
    ) -> Result<Self, NcaCtrReaderError> {
        let fs_info = main_header.file_systems
            .get(file_system_index)
            .ok_or(NcaCtrReaderError::InvalidSectionRange)?;
        if fs_info.start_sector == 0 || fs_info.end_sector <= fs_info.start_sector {
            return Err(NcaCtrReaderError::InvalidSectionRange);
        }

        let section_offset = u64::from(fs_info.start_sector)
            .checked_mul(0x200)
            .ok_or(NcaCtrReaderError::InvalidSectionRange)?;
        let section_size = u64::from(fs_info.end_sector - fs_info.start_sector)
            .checked_mul(0x200)
            .ok_or(NcaCtrReaderError::InvalidSectionRange)?;
        let upper_iv = parse_nca_aes_ctr_upper_iv(fs_header)?;

        Self::new(source, key, upper_iv, section_offset, section_size)
    }

    pub fn section_offset(&self) -> u64 {
        self.section_offset
    }

    pub fn section_size(&self) -> u64 {
        self.section_size
    }

    fn source_is_stable(&self) -> bool {
        self.source.is_stable() && self.source.len() == self.source_len
    }
}

impl ReadAt for NcaCtrSectionSource<'_> {
    fn len(&self) -> u64 {
        if self.source_is_stable() {
            self.section_size
        } else {
            0
        }
    }

    fn is_stable(&self) -> bool {
        self.source_is_stable()
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        let requested = u64::try_from(output.len())
            .map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.section_size || requested > self.section_size - offset {
            return Err(SourceReadError::OutOfBounds);
        }

        let absolute_nca_offset = self.section_offset
            .checked_add(offset)
            .ok_or(SourceReadError::OutOfBounds)?;
        let absolute_end = absolute_nca_offset
            .checked_add(requested)
            .ok_or(SourceReadError::OutOfBounds)?;
        if absolute_end > MAXIMUM_CTR_ABSOLUTE_OFFSET {
            return Err(SourceReadError::OutOfBounds);
        }

        if output.is_empty() {
            return if self.source_is_stable() {
                Ok(())
            } else {
                Err(SourceReadError::SourceChanged)
            };
        }

        if let Err(error) = self.source.read_exact_at(
            absolute_nca_offset,
            output,
            self.source_len,
        ) {
            output.zeroize();
            return Err(error);
        }

        if decrypt_aes_ctr_at_offset(
            output,
            self.key.as_bytes(),
            self.upper_iv,
            absolute_nca_offset,
        ).is_err() {
            output.zeroize();
            return Err(SourceReadError::OutOfBounds);
        }

        // The wrapped positional exact read validated backing identity
        // before and after I/O. Its copied bytes are independent of later
        // file changes, so avoid a second outer metadata check here.
        Ok(())
    }

    fn read_exact_at(
        &self,
        offset: u64,
        output: &mut [u8],
        expected_source_len: u64,
    ) -> Result<(), SourceReadError> {
        if expected_source_len != self.section_size {
            return Err(SourceReadError::SourceChanged);
        }
        self.read_at(offset, output)
    }
}

pub fn abi_self_check() -> bool {
    NCA_FS_HEADER_SIZE == 0x200
        && NCA_FS_HEADER_VERSION == 2
        && NCA_FS_ENCRYPTION_AES_CTR == 3
        && CTR_GENERATION_OFFSET == 0x140
        && CTR_SECURE_VALUE_OFFSET == 0x144
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        nca_crypto::{decrypt_aes_ctr_at_offset, decrypt_aes_ctr_key, ENCRYPTED_KEY_AREA_SIZE, AES_CTR_KEY_OFFSET},
        package::SliceSource,
    };

    fn test_key() -> SecretKey16 {
        // OpenSSL reference for Atmosphère GenerateAesKey using access
        // key 00..0f: the key-generation source is first unwrapped, then this
        // encrypted AES-CTR slot yields section key 00 11 22 ... ff.
        const ENCRYPTED_BLOCK: [u8; 16] = [
            0xf0, 0x82, 0x7b, 0x20, 0x5a, 0xe9, 0xcc, 0xf0,
            0x1b, 0x82, 0xca, 0xdd, 0xf2, 0x18, 0x69, 0x48,
        ];
        let access_key: [u8; 16] = core::array::from_fn(|index| index as u8);
        let mut encrypted_key_area = [0u8; ENCRYPTED_KEY_AREA_SIZE];
        encrypted_key_area[AES_CTR_KEY_OFFSET..AES_CTR_KEY_OFFSET + 16]
            .copy_from_slice(&ENCRYPTED_BLOCK);
        decrypt_aes_ctr_key(&encrypted_key_area, &access_key).unwrap()
    }

    #[test]
    fn parses_upper_iv_from_generation_and_secure_value() {
        let mut header = [0u8; NCA_FS_HEADER_SIZE];
        header[0..2].copy_from_slice(&NCA_FS_HEADER_VERSION.to_le_bytes());
        header[4] = NCA_FS_ENCRYPTION_AES_CTR;
        header[CTR_GENERATION_OFFSET..CTR_GENERATION_OFFSET + 4]
            .copy_from_slice(&0x1122_3344u32.to_le_bytes());
        header[CTR_SECURE_VALUE_OFFSET..CTR_SECURE_VALUE_OFFSET + 4]
            .copy_from_slice(&0x5566_7788u32.to_le_bytes());

        assert_eq!(
            parse_nca_aes_ctr_upper_iv(&header),
            Ok(0x5566_7788_1122_3344)
        );
    }

    #[test]
    fn builds_section_view_from_validated_nca_metadata() {
        let key = test_key();
        let nca = vec![0u8; 0x3000];
        let source = SliceSource::new(&nca);
        let mut main_header = NcaMainHeaderMetadataFfi::default();
        main_header.file_systems[0].start_sector = 12;
        main_header.file_systems[0].end_sector = 14;

        let mut fs_header = [0u8; NCA_FS_HEADER_SIZE];
        fs_header[0..2].copy_from_slice(&NCA_FS_HEADER_VERSION.to_le_bytes());
        fs_header[4] = NCA_FS_ENCRYPTION_AES_CTR;
        fs_header[CTR_GENERATION_OFFSET..CTR_GENERATION_OFFSET + 4]
            .copy_from_slice(&0x0102_0304u32.to_le_bytes());
        fs_header[CTR_SECURE_VALUE_OFFSET..CTR_SECURE_VALUE_OFFSET + 4]
            .copy_from_slice(&0x0506_0708u32.to_le_bytes());

        let section = NcaCtrSectionSource::from_file_system(
            &source,
            &key,
            &main_header,
            &fs_header,
            0,
        ).unwrap();
        assert_eq!(section.section_offset(), 0x1800);
        assert_eq!(section.section_size(), 0x400);

        assert_eq!(
            NcaCtrSectionSource::from_file_system(
                &source,
                &key,
                &main_header,
                &fs_header,
                4,
            ).err(),
            Some(NcaCtrReaderError::InvalidSectionRange)
        );
    }

    #[test]
    fn rejects_unsupported_header_version_and_encryption() {
        let mut header = [0u8; NCA_FS_HEADER_SIZE];
        header[0..2].copy_from_slice(&1u16.to_le_bytes());
        header[4] = NCA_FS_ENCRYPTION_AES_CTR;
        assert_eq!(
            parse_nca_aes_ctr_upper_iv(&header),
            Err(NcaCtrReaderError::UnsupportedFileSystemHeaderVersion(1))
        );

        header[0..2].copy_from_slice(&NCA_FS_HEADER_VERSION.to_le_bytes());
        header[4] = 1;
        assert_eq!(
            parse_nca_aes_ctr_upper_iv(&header),
            Err(NcaCtrReaderError::UnsupportedEncryptionType(1))
        );
        assert_eq!(
            parse_nca_aes_ctr_upper_iv(&header[..NCA_FS_HEADER_SIZE - 1]),
            Err(NcaCtrReaderError::FileSystemHeaderTooSmall)
        );
    }

    #[test]
    fn reads_decrypted_section_at_absolute_nca_counter_offset() {
        const SECTION_OFFSET: u64 = 0x1800;
        const SECTION_SIZE: usize = 0x345;
        const UPPER_IV: u64 = 0x5566_7788_1122_3344;

        let key = test_key();
        let plaintext: Vec<u8> = (0..SECTION_SIZE)
            .map(|index| (index.wrapping_mul(37) & 0xff) as u8)
            .collect();
        let mut ciphertext = plaintext.clone();
        decrypt_aes_ctr_at_offset(
            &mut ciphertext,
            key.as_bytes(),
            UPPER_IV,
            SECTION_OFFSET,
        ).unwrap();

        let mut nca = vec![0u8; SECTION_OFFSET as usize + SECTION_SIZE];
        nca[SECTION_OFFSET as usize..SECTION_OFFSET as usize + SECTION_SIZE]
            .copy_from_slice(&ciphertext);
        let source = SliceSource::new(&nca);
        let section = NcaCtrSectionSource::new(
            &source,
            &key,
            UPPER_IV,
            SECTION_OFFSET,
            SECTION_SIZE as u64,
        ).unwrap();

        let mut full = vec![0u8; SECTION_SIZE];
        section.read_exact_at(0, &mut full, SECTION_SIZE as u64).unwrap();
        assert_eq!(full, plaintext);

        let partial_offset = 0x25u64;
        let mut partial = [0u8; 23];
        section.read_at(partial_offset, &mut partial).unwrap();
        assert_eq!(
            &partial,
            &plaintext[partial_offset as usize..partial_offset as usize + partial.len()]
        );
    }

    #[test]
    fn rejects_out_of_range_reads_without_modifying_destination() {
        const SECTION_OFFSET: u64 = 0x1000;
        const SECTION_SIZE: u64 = 0x100;
        let key = test_key();
        let nca = vec![0u8; (SECTION_OFFSET + SECTION_SIZE) as usize];
        let source = SliceSource::new(&nca);
        let section = NcaCtrSectionSource::new(
            &source,
            &key,
            0,
            SECTION_OFFSET,
            SECTION_SIZE,
        ).unwrap();

        let mut output = [0xA5u8; 8];
        assert_eq!(
            section.read_at(SECTION_SIZE - 4, &mut output),
            Err(SourceReadError::OutOfBounds)
        );
        assert_eq!(output, [0xA5; 8]);
    }

    #[test]
    fn rejects_invalid_section_extents_before_reading() {
        let key = test_key();
        let nca = [0u8; 32];
        let source = SliceSource::new(&nca);
        assert_eq!(
            NcaCtrSectionSource::new(&source, &key, 0, 0x1000, 17).err(),
            Some(NcaCtrReaderError::SourceRangeOutOfBounds)
        );
        assert_eq!(
            NcaCtrSectionSource::new(&source, &key, 0, 0, 0).err(),
            Some(NcaCtrReaderError::InvalidSectionRange)
        );
        assert_eq!(
            NcaCtrSectionSource::new(&source, &key, 0, 0xC01, 0x200).err(),
            Some(NcaCtrReaderError::InvalidSectionRange)
        );
        assert_eq!(
            NcaCtrSectionSource::new(&source, &key, 0, 0xA00, 0x200).err(),
            Some(NcaCtrReaderError::InvalidSectionRange)
        );
    }
}
