//! Authenticated-structure parsing and AES-XTS header decryption for NCA2/NCA3.
//!
//! This module deliberately separates structural validity from cryptographic
//! authenticity. AES-XTS decrypts the metadata but does not authenticate it;
//! RSA signature verification and section-data decryption are separate stages.

use aes::cipher::{
    BlockCipherDecrypt, KeyIvInit, StreamCipher, StreamCipherSeek,
    consts::{U16, U32}, Array, KeyInit,
};
use aes::Aes128;
use ctr::Ctr128BE;
use rsa::{PublicKey, sha2::Sha256 as RsaSha256};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;
use xts_mode::Xts128;

/// NCA metadata header size, excluding the two 0x100-byte RSA signatures.
pub const NCA_HEADER_BYTES: usize = 0x400;
/// Encrypted metadata area: NCA header plus four section headers.
pub const NCA_ENCRYPTED_HEADER_BYTES: usize = 0xC00;
/// XTS data-unit size used by NCA metadata.
pub const NCA_SECTOR_BYTES: usize = 0x200;
/// Number of section-table entries and filesystem headers.
pub const NCA_SECTION_COUNT: usize = 4;

const MAGIC_OFFSET: usize = 0x200;
const DISTRIBUTION_OFFSET: usize = 0x204;
const CONTENT_TYPE_OFFSET: usize = 0x205;
const KEY_GENERATION_OLD_OFFSET: usize = 0x206;
const KEY_AREA_INDEX_OFFSET: usize = 0x207;
const CONTENT_SIZE_OFFSET: usize = 0x208;
const PROGRAM_ID_OFFSET: usize = 0x210;
const CONTENT_INDEX_OFFSET: usize = 0x218;
const SDK_VERSION_OFFSET: usize = 0x21C;
const KEY_GENERATION_OFFSET: usize = 0x220;
const SIGNATURE_KEY_GENERATION_OFFSET: usize = 0x221;
const RIGHTS_ID_OFFSET: usize = 0x230;
const SECTION_ENTRIES_OFFSET: usize = 0x240;
const SECTION_HASHES_OFFSET: usize = 0x280;
const ENCRYPTED_KEY_AREA_OFFSET: usize = 0x300;
const FS_HEADERS_OFFSET: usize = NCA_HEADER_BYTES;

/// NCA metadata parsing or integrity-validation failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NcaError {
    /// The supplied NCA is shorter than its encrypted metadata area.
    TruncatedHeader,
    /// The encrypted header did not decrypt to a supported NCA2/NCA3 header.
    InvalidMagic,
    /// The header contains an unsupported distribution type.
    InvalidDistributionType,
    /// The header contains an unsupported content type.
    InvalidContentType,
    /// The declared NCA size is smaller than the metadata area or larger than
    /// the backing file.
    InvalidContentSize,
    /// A section has a zero, reversed, overlapping, or out-of-file range.
    InvalidSectionRange,
    /// A present section's filesystem header uses an unsupported version.
    UnsupportedFsHeaderVersion,
    /// A present section uses an unknown filesystem type.
    UnsupportedFsType,
    /// A present section uses an unknown hash type.
    UnsupportedHashType,
    /// A present section uses an unknown encryption type.
    UnsupportedEncryptionType,
    /// The filesystem-header SHA-256 digest does not match the NCA header.
    SectionHeaderHashMismatch,
    /// AES-XTS key handling failed due to an invalid key length.
    InvalidHeaderKey,
    /// Integer conversion or offset arithmetic overflowed.
    ArithmeticOverflow,
    /// A non-zero NPDM signature was present but no NPDM trust key was supplied.
    MissingNpdmSignatureKey,
    /// A rights-ID NCA requires its title key instead of the encrypted key area.
    RightsIdRequiresTitleKey,
    /// The NCA has no rights ID, so it cannot use a ticket title key.
    RightsIdNotPresent,
    /// The NCA key-area index is not application, ocean, or system.
    InvalidKeyAreaIndex,
    /// The NCA master-key generation is outside the supported 0..=31 range.
    UnsupportedMasterKeyGeneration,
    /// The selected section cipher is not ordinary AES-CTR.
    UnsupportedSectionCipher,
    /// An NCA RSA-PSS header signature did not verify against the supplied trust key.
    SignatureVerificationFailed,
}

/// Recognized NCA metadata generations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NcaVersion {
    /// NCA2: section headers are XTS data units indexed independently at zero.
    Nca2,
    /// NCA3: section headers continue XTS data-unit indexing after the NCA header.
    Nca3,
}

/// A validated NCA section range, in bytes relative to the start of the NCA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NcaSectionEntry {
    /// First 0x200-byte media block, inclusive.
    pub start_sector: u32,
    /// First 0x200-byte media block after the section, exclusive.
    pub end_sector: u32,
    /// Byte offset from the beginning of the NCA.
    pub byte_offset: u64,
    /// Section length in bytes.
    pub byte_len: u64,
}

/// Parsed 0x200-byte filesystem header belonging to one NCA section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NcaFsHeader {
    /// Filesystem-header version (currently 2).
    pub version: u16,
    /// 0 = RomFS, 1 = PartitionFS.
    pub fs_type: u8,
    /// Filesystem hash method.
    pub hash_type: u8,
    /// Filesystem section encryption method.
    pub encryption_type: u8,
    /// Metadata hash method introduced in newer firmware versions.
    pub metadata_hash_type: u8,
    /// Eight-byte section CTR seed stored at filesystem-header offset 0x140.
    pub section_ctr: [u8; 8],
    raw: [u8; NCA_SECTOR_BYTES],
}

impl NcaFsHeader {
    /// Returns the complete decrypted filesystem header.
    pub const fn as_bytes(&self) -> &[u8; NCA_SECTOR_BYTES] {
        &self.raw
    }
}

/// One section with a validated range and parsed filesystem header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NcaSection {
    /// Validated data range.
    pub entry: NcaSectionEntry,
    /// Decrypted filesystem metadata.
    pub fs_header: NcaFsHeader,
}

/// A derived AES-128 NCA key-area encryption key (KAEK).
///
/// The underlying key bytes are zeroized when this value is dropped.
pub struct NcaKeyAreaEncryptionKey {
    key: [u8; 16],
}

impl NcaKeyAreaEncryptionKey {
    /// Returns the derived KAEK by shared reference.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.key
    }
}

impl Drop for NcaKeyAreaEncryptionKey {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

/// A decrypted 128-bit content key, including ticket title keys.
///
/// Key bytes are zeroized when this value is dropped. The type intentionally
/// does not implement Debug to prevent accidental key disclosure in logs.
pub struct NcaContentKey {
    key: [u8; 16],
}

impl NcaContentKey {
    /// Constructs a zeroizing content-key wrapper from authenticated/decrypted bytes.
    pub(crate) fn from_decrypted_key(mut key: [u8; 16]) -> Self {
        let result = Self { key };
        key.zeroize();
        result
    }

    /// Returns the content key by shared reference.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.key
    }
}

impl Drop for NcaContentKey {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

/// Four content-encryption keys decrypted from an NCA key area.
///
/// Key material is zeroized when the value is dropped. Do not log or persist
/// this type. The caller remains responsible for supplying the correct
/// firmware-derived key-area encryption key for this NCA's key generation
/// and key-area index.
pub struct NcaKeyArea {
    keys: [[u8; 16]; 4],
}

impl NcaKeyArea {
    /// Returns one of the four decrypted 128-bit key slots.
    pub fn key(&self, index: usize) -> Option<&[u8; 16]> {
        self.keys.get(index)
    }

    /// Returns all four decrypted key slots by shared reference.
    pub const fn keys(&self) -> &[[u8; 16]; 4] {
        &self.keys
    }
}

impl Drop for NcaKeyArea {
    fn drop(&mut self) {
        self.keys.zeroize();
    }
}

/// Decrypted, structurally validated NCA header metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NcaHeader {
    /// NCA2 or NCA3 layout.
    pub version: NcaVersion,
    /// 0 = download, 1 = game card.
    pub distribution_type: u8,
    /// 0 = program, 1 = meta, 2 = control, 3 = manual, 4 = data, 5 = public data.
    pub content_type: u8,
    /// Legacy key-generation field at 0x206.
    pub key_generation_old: u8,
    /// 0 = application, 1 = ocean, 2 = system.
    pub key_area_encryption_key_index: u8,
    /// Declared NCA file size.
    pub content_size: u64,
    /// Program/title ID.
    pub program_id: u64,
    /// Content index.
    pub content_index: u32,
    /// SDK/add-on version field.
    pub sdk_addon_version: u32,
    /// Master-key generation field.
    pub key_generation: u8,
    /// RSA signature-key generation field.
    pub signature_key_generation: u8,
    /// Rights ID; all-zero means no rights-ID/title-key path.
    pub rights_id: [u8; 16],
    /// Encrypted 0x40-byte key area. It is intentionally not decrypted here.
    pub encrypted_key_area: [u8; 0x40],
    /// The two 0x100-byte RSA signatures, still requiring trust-anchor validation.
    pub fixed_key_signature: [u8; 0x100],
    /// The NPDM-key signature, still requiring an NPDM trust/key path.
    pub npdm_key_signature: [u8; 0x100],
    signed_header_bytes: [u8; 0x200],
    sections: [Option<NcaSection>; NCA_SECTION_COUNT],
    fs_headers: [[u8; NCA_SECTOR_BYTES]; NCA_SECTION_COUNT],
}

impl NcaHeader {
    /// Returns the firmware master-key revision used for this NCA.
    ///
    /// Both encoded generations 0 and 1 select master-key revision 0;
    /// later generations are one greater than the corresponding revision.
    /// The revision index is derived from the maximum of the legacy and
    /// current header generation fields.
    pub fn master_key_revision(&self) -> Result<u8, NcaError> {
        let generation = self.key_generation_old.max(self.key_generation);
        let revision = generation.saturating_sub(1);
        if revision > 0x1f {
            return Err(NcaError::UnsupportedMasterKeyGeneration);
        }
        Ok(revision)
    }

    /// Decrypts the encrypted title key from a rights-ID ticket.
    ///
    /// The titlekek is derived by AES-128-ECB decrypting the caller-supplied
    /// titlekek_source with the selected firmware master key. The encrypted
    /// ticket title key is then AES-128-ECB decrypted with that titlekek.
    ///
    /// The caller must ensure that the ticket's rights ID matches this NCA's
    /// rights ID and supply the master key for master_key_revision().
    /// Neither titlekek sources nor secret key material are embedded here.
    pub fn decrypt_rights_id_title_key(
        &self,
        master_key: &[u8; 16],
        titlekek_source: &[u8; 16],
        encrypted_title_key: &[u8; 16],
    ) -> Result<NcaContentKey, NcaError> {
        if !self.has_rights_id() {
            return Err(NcaError::RightsIdNotPresent);
        }
        let mut titlekek = aes128_ecb_decrypt_block(master_key, titlekek_source);
        let key = aes128_ecb_decrypt_block(&titlekek, encrypted_title_key);
        titlekek.zeroize();
        Ok(NcaContentKey { key })
    }

    /// Decrypts an NCA header using the supplied 32-byte header XTS key.
    ///
    /// NCA3 decrypts the first two sectors with data-unit indexes 0 and 1,
    /// then decrypts the four section headers using indexes 2 through 5.
    /// NCA2 uses index 0 independently for each section header.
    ///
    /// The caller supplies its own key material. No key files are read here.
    pub fn decrypt(source: &[u8], header_key: &[u8; 32]) -> Result<Self, NcaError> {
        if source.len() < NCA_ENCRYPTED_HEADER_BYTES {
            return Err(NcaError::TruncatedHeader);
        }

        let key = Array::<u8, U32>(*header_key);
        let (key_one, key_two) = key.split::<U16>();
        let xts = Xts128::<Aes128>::new(
            Aes128::new(&key_one),
            Aes128::new(&key_two),
        );

        let mut decrypted = [0u8; NCA_ENCRYPTED_HEADER_BYTES];
        decrypted.copy_from_slice(&source[..NCA_ENCRYPTED_HEADER_BYTES]);

        xts.decrypt_area(
            &mut decrypted[..NCA_HEADER_BYTES],
            NCA_SECTOR_BYTES,
            0,
            nintendo_tweak,
        );

        let version = match &decrypted[MAGIC_OFFSET..MAGIC_OFFSET + 4] {
            b"NCA3" => NcaVersion::Nca3,
            b"NCA2" => NcaVersion::Nca2,
            _ => return Err(NcaError::InvalidMagic),
        };

        match version {
            NcaVersion::Nca3 => {
                xts.decrypt_area(
                    &mut decrypted[NCA_HEADER_BYTES..NCA_ENCRYPTED_HEADER_BYTES],
                    NCA_SECTOR_BYTES,
                    2,
                    nintendo_tweak,
                );
            }
            NcaVersion::Nca2 => {
                for section_index in 0..NCA_SECTION_COUNT {
                    let start = FS_HEADERS_OFFSET + section_index * NCA_SECTOR_BYTES;
                    let end = start + NCA_SECTOR_BYTES;
                    xts.decrypt_area(
                        &mut decrypted[start..end],
                        NCA_SECTOR_BYTES,
                        0,
                        nintendo_tweak,
                    );
                }
            }
        }

        Self::parse_decrypted(source.len(), &decrypted)
    }

    /// Parses an already-decrypted NCA metadata area.
    ///
    /// This is useful for deterministic format tests and for callers that
    /// obtain plaintext metadata from a separately audited storage layer.
    pub fn parse_decrypted(
        source_len: usize,
        decrypted: &[u8],
    ) -> Result<Self, NcaError> {
        if decrypted.len() < NCA_ENCRYPTED_HEADER_BYTES {
            return Err(NcaError::TruncatedHeader);
        }

        let version = match &decrypted[MAGIC_OFFSET..MAGIC_OFFSET + 4] {
            b"NCA3" => NcaVersion::Nca3,
            b"NCA2" => NcaVersion::Nca2,
            _ => return Err(NcaError::InvalidMagic),
        };

        let distribution_type = decrypted[DISTRIBUTION_OFFSET];
        if distribution_type > 1 {
            return Err(NcaError::InvalidDistributionType);
        }
        let content_type = decrypted[CONTENT_TYPE_OFFSET];
        if content_type > 5 {
            return Err(NcaError::InvalidContentType);
        }

        let content_size = read_u64(decrypted, CONTENT_SIZE_OFFSET)?;
        let source_len = u64::try_from(source_len).map_err(|_| NcaError::ArithmeticOverflow)?;
        if content_size < NCA_ENCRYPTED_HEADER_BYTES as u64 || content_size > source_len {
            return Err(NcaError::InvalidContentSize);
        }

        let mut sections = [None; NCA_SECTION_COUNT];
        let mut fs_headers = [[0u8; NCA_SECTOR_BYTES]; NCA_SECTION_COUNT];

        for section_index in 0..NCA_SECTION_COUNT {
            let entry_offset = SECTION_ENTRIES_OFFSET + section_index * 0x10;
            let start_sector = read_u32(decrypted, entry_offset)?;
            let end_sector = read_u32(decrypted, entry_offset + 4)?;

            if start_sector == 0 && end_sector == 0 {
                continue;
            }
            if start_sector == 0 || end_sector <= start_sector {
                return Err(NcaError::InvalidSectionRange);
            }

            let byte_offset = u64::from(start_sector)
                .checked_mul(NCA_SECTOR_BYTES as u64)
                .ok_or(NcaError::ArithmeticOverflow)?;
            let byte_end = u64::from(end_sector)
                .checked_mul(NCA_SECTOR_BYTES as u64)
                .ok_or(NcaError::ArithmeticOverflow)?;
            if byte_offset < NCA_ENCRYPTED_HEADER_BYTES as u64 || byte_end > content_size {
                return Err(NcaError::InvalidSectionRange);
            }
            let byte_len = byte_end.checked_sub(byte_offset)
                .ok_or(NcaError::InvalidSectionRange)?;

            let fs_start = FS_HEADERS_OFFSET + section_index * NCA_SECTOR_BYTES;
            let fs_end = fs_start + NCA_SECTOR_BYTES;
            fs_headers[section_index].copy_from_slice(&decrypted[fs_start..fs_end]);

            let fs_hash_offset = SECTION_HASHES_OFFSET + section_index * 0x20;
            let expected_hash = &decrypted[fs_hash_offset..fs_hash_offset + 0x20];
            let actual_hash: [u8; 32] = Sha256::digest(fs_headers[section_index]).into();
            if expected_hash != actual_hash {
                return Err(NcaError::SectionHeaderHashMismatch);
            }

            let fs_header = parse_fs_header(fs_headers[section_index])?;
            sections[section_index] = Some(NcaSection {
                entry: NcaSectionEntry {
                    start_sector,
                    end_sector,
                    byte_offset,
                    byte_len,
                },
                fs_header,
            });
        }

        for left_index in 0..NCA_SECTION_COUNT {
            let Some(left) = sections[left_index] else {
                continue;
            };
            let left_end = left.entry.byte_offset
                .checked_add(left.entry.byte_len)
                .ok_or(NcaError::ArithmeticOverflow)?;
            for right in sections.iter().skip(left_index + 1).flatten() {
                let right_end = right.entry.byte_offset
                    .checked_add(right.entry.byte_len)
                    .ok_or(NcaError::ArithmeticOverflow)?;
                if left.entry.byte_offset < right_end && right.entry.byte_offset < left_end {
                    return Err(NcaError::InvalidSectionRange);
                }
            }
        }

        let mut rights_id = [0u8; 16];
        rights_id.copy_from_slice(
            &decrypted[RIGHTS_ID_OFFSET..RIGHTS_ID_OFFSET + 16]
        );

        let mut encrypted_key_area = [0u8; 0x40];
        encrypted_key_area.copy_from_slice(
            &decrypted[ENCRYPTED_KEY_AREA_OFFSET..ENCRYPTED_KEY_AREA_OFFSET + 0x40]
        );

        let mut fixed_key_signature = [0u8; 0x100];
        fixed_key_signature.copy_from_slice(&decrypted[..0x100]);
        let mut npdm_key_signature = [0u8; 0x100];
        npdm_key_signature.copy_from_slice(&decrypted[0x100..0x200]);
        let mut signed_header_bytes = [0u8; 0x200];
        signed_header_bytes.copy_from_slice(&decrypted[MAGIC_OFFSET..MAGIC_OFFSET + 0x200]);

        Ok(Self {
            version,
            distribution_type,
            content_type,
            key_generation_old: decrypted[KEY_GENERATION_OLD_OFFSET],
            key_area_encryption_key_index: decrypted[KEY_AREA_INDEX_OFFSET],
            content_size,
            program_id: read_u64(decrypted, PROGRAM_ID_OFFSET)?,
            content_index: read_u32(decrypted, CONTENT_INDEX_OFFSET)?,
            sdk_addon_version: read_u32(decrypted, SDK_VERSION_OFFSET)?,
            key_generation: decrypted[KEY_GENERATION_OFFSET],
            signature_key_generation: decrypted[SIGNATURE_KEY_GENERATION_OFFSET],
            rights_id,
            encrypted_key_area,
            fixed_key_signature,
            npdm_key_signature,
            signed_header_bytes,
            sections,
            fs_headers,
        })
    }

    /// Returns a parsed section by its zero-based slot (0..4).
    pub fn section(&self, index: usize) -> Option<&NcaSection> {
        self.sections.get(index).and_then(Option::as_ref)
    }

    /// Returns all four section slots, preserving their original indexes.
    pub const fn sections(&self) -> &[Option<NcaSection>; NCA_SECTION_COUNT] {
        &self.sections
    }

    /// Returns the decrypted filesystem-header bytes for a section slot.
    pub fn filesystem_header_bytes(&self, index: usize) -> Option<&[u8; NCA_SECTOR_BYTES]> {
        self.fs_headers.get(index)
    }

    /// Returns true when the NCA carries a non-zero rights ID.
    pub fn has_rights_id(&self) -> bool {
        self.rights_id.iter().any(|byte| *byte != 0)
    }

    /// Decrypts an ordinary AES-CTR section range in place.
    ///
    /// The 128-bit counter is formed from the reversed 8-byte section CTR seed
    /// followed by the big-endian NCA media offset divided by 16. The stream is
    /// then advanced by the section-relative byte offset. Only FsHeader
    /// encryption type 3 (AES-CTR) is accepted; AES-CTR-Ex, skip-layer modes,
    /// XTS and BKTR are intentionally handled by separate pipelines.
    ///
    /// The caller supplies the content key. For standard key-area NCAs this is
    /// normally key slot 2; for rights-ID NCAs it is the resolved title key.
    pub fn decrypt_section_ctr_in_place(
        &self,
        section_index: usize,
        content_key: &[u8; 16],
        section_offset: u64,
        data: &mut [u8],
    ) -> Result<(), NcaError> {
        let section = self.section(section_index).ok_or(NcaError::InvalidSectionRange)?;
        if section.fs_header.encryption_type != 3 {
            return Err(NcaError::UnsupportedSectionCipher);
        }

        let data_len = u64::try_from(data.len()).map_err(|_| NcaError::ArithmeticOverflow)?;
        let range_end = section_offset.checked_add(data_len)
            .ok_or(NcaError::ArithmeticOverflow)?;
        if range_end > section.entry.byte_len {
            return Err(NcaError::InvalidSectionRange);
        }
        if data.is_empty() {
            return Ok(());
        }

        let counter = section_ctr_initial_counter(section);
        let key = Array::<u8, U16>(*content_key);
        let iv = Array::<u8, U16>(counter);
        let mut cipher = Ctr128BE::<Aes128>::new(&key, &iv);
        cipher.seek(section_offset);
        cipher.apply_keystream(data);
        Ok(())
    }

    /// Decrypts an ordinary AES-CTR section using a zeroizing content-key value.
    pub fn decrypt_section_ctr_with_content_key(
        &self,
        section_index: usize,
        content_key: &NcaContentKey,
        section_offset: u64,
        data: &mut [u8],
    ) -> Result<(), NcaError> {
        self.decrypt_section_ctr_in_place(
            section_index,
            content_key.as_bytes(),
            section_offset,
            data,
        )
    }

    /// Decrypts an ordinary AES-CTR section with standard NCA key-area slot 2.
    pub fn decrypt_section_ctr_with_key_area(
        &self,
        section_index: usize,
        key_area: &NcaKeyArea,
        section_offset: u64,
        data: &mut [u8],
    ) -> Result<(), NcaError> {
        self.decrypt_section_ctr_in_place(
            section_index,
            &key_area.keys[2],
            section_offset,
            data,
        )
    }

    /// Derives this NCA's KAEK from caller-supplied firmware key material.
    ///
    /// This follows the hactool key-generation sequence:
    /// 1. AES-ECB decrypt aes_kek_generation_source with the selected master key.
    /// 2. AES-ECB decrypt the selected application/ocean/system source with that KEK.
    /// 3. AES-ECB decrypt aes_key_generation_source with the intermediate key.
    ///
    /// No firmware keys or key sources are embedded in this library. The caller
    /// must select the master key using master_key_revision() and provide the
    /// three corresponding source values from its user-owned key set.
    pub fn derive_key_area_encryption_key(
        &self,
        master_key: &[u8; 16],
        aes_kek_generation_source: &[u8; 16],
        aes_key_generation_source: &[u8; 16],
        key_area_key_sources: &[[u8; 16]; 3],
    ) -> Result<NcaKeyAreaEncryptionKey, NcaError> {
        let source_index = usize::from(self.key_area_encryption_key_index);
        let key_area_key_source = key_area_key_sources
            .get(source_index)
            .ok_or(NcaError::InvalidKeyAreaIndex)?;

        let mut kek = aes128_ecb_decrypt_block(master_key, aes_kek_generation_source);
        let mut source_key = aes128_ecb_decrypt_block(&kek, key_area_key_source);
        let key = aes128_ecb_decrypt_block(&source_key, aes_key_generation_source);
        kek.zeroize();
        source_key.zeroize();

        Ok(NcaKeyAreaEncryptionKey { key })
    }

    /// Derives and applies the KAEK for this NCA using caller-provided keys.
    pub fn decrypt_key_area_from_sources(
        &self,
        master_key: &[u8; 16],
        aes_kek_generation_source: &[u8; 16],
        aes_key_generation_source: &[u8; 16],
        key_area_key_sources: &[[u8; 16]; 3],
    ) -> Result<NcaKeyArea, NcaError> {
        let key = self.derive_key_area_encryption_key(
            master_key,
            aes_kek_generation_source,
            aes_key_generation_source,
            key_area_key_sources,
        )?;
        self.decrypt_key_area(key.as_bytes())
    }

    /// Decrypts the four 16-byte key slots using a caller-derived AES-128
    /// key-area encryption key (KAEK).
    ///
    /// The NCA stores the 0x40-byte key area encrypted with AES-128-ECB,
    /// without padding. KAEK selection/derivation depends on firmware key
    /// generation and key-area index and must be performed by the caller.
    /// Rights-ID NCAs use title-key crypto instead of this key-area path.
    pub fn decrypt_key_area(
        &self,
        key_area_encryption_key: &[u8; 16],
    ) -> Result<NcaKeyArea, NcaError> {
        if self.has_rights_id() {
            return Err(NcaError::RightsIdRequiresTitleKey);
        }

        let cipher = Aes128::new(&Array::<u8, U16>(*key_area_encryption_key));
        let mut keys = [[0u8; 16]; 4];
        for (slot, key) in keys.iter_mut().enumerate() {
            let start = slot * 16;
            let end = start + 16;
            let mut block = Array::<u8, U16>([0u8; 16]);
            block.copy_from_slice(&self.encrypted_key_area[start..end]);
            cipher.decrypt_block(&mut block);
            key.copy_from_slice(&block);
        }
        Ok(NcaKeyArea { keys })
    }

    /// Returns true when the optional NPDM-key signature is present.
    pub fn has_npdm_signature(&self) -> bool {
        self.npdm_key_signature.iter().any(|byte| *byte != 0)
    }

    /// Verifies the fixed-key RSA-PSS signature using an externally supplied
    /// trust key. The key is not embedded in this crate.
    pub fn verify_fixed_key_signature(&self, key: &PublicKey) -> Result<(), NcaError> {
        key.pss_verify::<RsaSha256>(&self.signed_header_bytes, &self.fixed_key_signature)
            .map_err(|_| NcaError::SignatureVerificationFailed)
    }

    /// Verifies the optional NPDM-key RSA-PSS signature.
    ///
    /// A zero signature is valid for content that does not carry an NPDM
    /// signature. A non-zero signature requires the ACID public key supplied
    /// by the caller after parsing and validating the corresponding NPDM.
    pub fn verify_npdm_signature(&self, key: Option<&PublicKey>) -> Result<(), NcaError> {
        if !self.has_npdm_signature() {
            return Ok(());
        }
        let key = key.ok_or(NcaError::MissingNpdmSignatureKey)?;
        key.pss_verify::<RsaSha256>(&self.signed_header_bytes, &self.npdm_key_signature)
            .map_err(|_| NcaError::SignatureVerificationFailed)
    }

    /// Verifies both available header signatures against caller-owned trust keys.
    pub fn verify_signatures(
        &self,
        fixed_key: &PublicKey,
        npdm_key: Option<&PublicKey>,
    ) -> Result<(), NcaError> {
        self.verify_fixed_key_signature(fixed_key)?;
        self.verify_npdm_signature(npdm_key)
    }
}

/// Borrowed NCA image paired with its decrypted metadata.
#[derive(Debug)]
pub struct NcaArchive<'a> {
    source: &'a [u8],
    header: NcaHeader,
}

impl<'a> NcaArchive<'a> {
    /// Decrypts and validates the NCA header while retaining borrowed file data.
    pub fn open(source: &'a [u8], header_key: &[u8; 32]) -> Result<Self, NcaError> {
        let header = NcaHeader::decrypt(source, header_key)?;
        Ok(Self { source, header })
    }

    /// Parses a plaintext header and retains the original backing image.
    pub fn open_decrypted(
        source: &'a [u8],
        decrypted_header: &[u8],
    ) -> Result<Self, NcaError> {
        let header = NcaHeader::parse_decrypted(source.len(), decrypted_header)?;
        Ok(Self { source, header })
    }

    /// Returns validated NCA metadata.
    pub const fn header(&self) -> &NcaHeader {
        &self.header
    }

    /// Decrypts a rights-ID ticket title key with caller-owned key material.
    pub fn decrypt_rights_id_title_key(
        &self,
        master_key: &[u8; 16],
        titlekek_source: &[u8; 16],
        encrypted_title_key: &[u8; 16],
    ) -> Result<NcaContentKey, NcaError> {
        self.header.decrypt_rights_id_title_key(
            master_key,
            titlekek_source,
            encrypted_title_key,
        )
    }

    /// Decrypts this archive's key area with a caller-derived KAEK.
    pub fn decrypt_key_area(
        &self,
        key_area_encryption_key: &[u8; 16],
    ) -> Result<NcaKeyArea, NcaError> {
        self.header.decrypt_key_area(key_area_encryption_key)
    }

    /// Derives the KAEK and decrypts this archive's key area from user keys.
    pub fn decrypt_key_area_from_sources(
        &self,
        master_key: &[u8; 16],
        aes_kek_generation_source: &[u8; 16],
        aes_key_generation_source: &[u8; 16],
        key_area_key_sources: &[[u8; 16]; 3],
    ) -> Result<NcaKeyArea, NcaError> {
        self.header.decrypt_key_area_from_sources(
            master_key,
            aes_kek_generation_source,
            aes_key_generation_source,
            key_area_key_sources,
        )
    }

    /// Decrypts an ordinary AES-CTR section range with a caller-supplied key.
    pub fn decrypt_section_ctr_in_place(
        &self,
        section_index: usize,
        content_key: &[u8; 16],
        section_offset: u64,
        data: &mut [u8],
    ) -> Result<(), NcaError> {
        self.header.decrypt_section_ctr_in_place(
            section_index,
            content_key,
            section_offset,
            data,
        )
    }

    /// Decrypts an ordinary AES-CTR section using a zeroizing content key.
    pub fn decrypt_section_ctr_with_content_key(
        &self,
        section_index: usize,
        content_key: &NcaContentKey,
        section_offset: u64,
        data: &mut [u8],
    ) -> Result<(), NcaError> {
        self.header.decrypt_section_ctr_with_content_key(
            section_index,
            content_key,
            section_offset,
            data,
        )
    }

    /// Decrypts an ordinary AES-CTR section using standard key-area slot 2.
    pub fn decrypt_section_ctr_with_key_area(
        &self,
        section_index: usize,
        key_area: &NcaKeyArea,
        section_offset: u64,
        data: &mut [u8],
    ) -> Result<(), NcaError> {
        self.header.decrypt_section_ctr_with_key_area(
            section_index,
            key_area,
            section_offset,
            data,
        )
    }

    /// Returns a borrowed byte view of a validated section.
    pub fn section_bytes(&self, index: usize) -> Option<&'a [u8]> {
        let section = self.header.section(index)?;
        let start = usize::try_from(section.entry.byte_offset).ok()?;
        let end = start.checked_add(usize::try_from(section.entry.byte_len).ok()?)?;
        self.source.get(start..end)
    }
}

fn aes128_ecb_decrypt_block(key: &[u8; 16], ciphertext: &[u8; 16]) -> [u8; 16] {
    let cipher = Aes128::new(&Array::<u8, U16>(*key));
    let mut block = Array::<u8, U16>(*ciphertext);
    cipher.decrypt_block(&mut block);

    let mut plaintext = [0u8; 16];
    plaintext.copy_from_slice(&block);
    plaintext
}

fn section_ctr_initial_counter(section: &NcaSection) -> [u8; 16] {
    let mut counter = [0u8; 16];
    for (destination, source) in counter[..8]
        .iter_mut()
        .zip(section.fs_header.section_ctr.iter().rev())
    {
        *destination = *source;
    }
    let section_media_offset = section.entry.byte_offset >> 4;
    counter[8..].copy_from_slice(&section_media_offset.to_be_bytes());
    counter
}

fn parse_fs_header(raw: [u8; NCA_SECTOR_BYTES]) -> Result<NcaFsHeader, NcaError> {
    let version = u16::from_le_bytes([raw[0], raw[1]]);
    if version != 2 {
        return Err(NcaError::UnsupportedFsHeaderVersion);
    }
    let fs_type = raw[2];
    if fs_type > 1 {
        return Err(NcaError::UnsupportedFsType);
    }
    let hash_type = raw[3];
    if hash_type > 6 {
        return Err(NcaError::UnsupportedHashType);
    }
    let encryption_type = raw[4];
    if encryption_type > 6 {
        return Err(NcaError::UnsupportedEncryptionType);
    }
    let metadata_hash_type = raw[5];
    if metadata_hash_type > 1 {
        return Err(NcaError::UnsupportedHashType);
    }
    let mut section_ctr = [0u8; 8];
    section_ctr.copy_from_slice(&raw[0x140..0x148]);

    Ok(NcaFsHeader {
        version,
        fs_type,
        hash_type,
        encryption_type,
        metadata_hash_type,
        section_ctr,
        raw,
    })
}

fn read_u32(source: &[u8], offset: usize) -> Result<u32, NcaError> {
    let end = offset.checked_add(4).ok_or(NcaError::ArithmeticOverflow)?;
    let bytes = source.get(offset..end).ok_or(NcaError::TruncatedHeader)?;
    let raw: [u8; 4] = bytes.try_into().map_err(|_| NcaError::TruncatedHeader)?;
    Ok(u32::from_le_bytes(raw))
}

fn read_u64(source: &[u8], offset: usize) -> Result<u64, NcaError> {
    let end = offset.checked_add(8).ok_or(NcaError::ArithmeticOverflow)?;
    let bytes = source.get(offset..end).ok_or(NcaError::TruncatedHeader)?;
    let raw: [u8; 8] = bytes.try_into().map_err(|_| NcaError::TruncatedHeader)?;
    Ok(u64::from_le_bytes(raw))
}

// Nintendo's NCA metadata XTS tweak serializes the sector index big-endian.
fn nintendo_tweak(sector_index: u128) -> Array<u8, U16> {
    Array(sector_index.to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KEY: [u8; 32] = [0x4d; 32];


    const TEST_FIXED_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAnlHBu310C4CdFnTtCWKQ\nIqtfCbIGB5HmzuXQ4cnlwL5gGS2fmnDIjCL0SxJug2SJjKNDHMX1EsRb0e9yIDK0\nWAV2pe++j4qOg6fGYxaQTl4wwD1IwDyggS0kbd2JAjq63c1wbWkYIKHgIO5ssWBo\n0bhvxTVp7DosamTgFpTKLlH5en1vq2DH6U/KBF5kuUR4cnsfo1dRUOmpAWFR29of\nuMWcTZ4qk5Fx2ybh0tlg+FItlYme8//Wq6REtWcdqjEMOezHCAuH4kuzaSP5L2Os\nH9j0JbjSqP8dMsklo2g3G8z6b6YgFE/W7GfsoKOSyaBl4IlOmMyY88TUSdGXR5ru\nmwIDAQAB\n-----END PUBLIC KEY-----";
    const TEST_FIXED_SIGNATURE: [u8; 256] = [
        116, 22, 61, 30, 58, 66, 210, 198, 246, 198, 198, 135, 10, 193, 19, 250,
        37, 112, 5, 100, 162, 103, 217, 59, 181, 56, 109, 228, 140, 194, 177, 65,
        166, 1, 41, 96, 191, 77, 94, 34, 44, 33, 169, 247, 141, 200, 254, 36,
        17, 209, 84, 241, 159, 193, 5, 111, 43, 152, 153, 16, 126, 15, 16, 126,
        19, 197, 130, 74, 200, 125, 82, 197, 35, 69, 185, 22, 180, 215, 8, 133,
        101, 158, 206, 165, 237, 40, 37, 84, 221, 229, 181, 192, 140, 94, 117, 53,
        24, 31, 67, 156, 119, 127, 255, 208, 237, 193, 246, 76, 1, 27, 163, 166,
        241, 202, 58, 48, 242, 28, 209, 251, 4, 84, 206, 148, 252, 206, 181, 162,
        184, 101, 171, 188, 141, 164, 230, 26, 20, 237, 97, 184, 120, 23, 42, 7,
        196, 211, 176, 158, 68, 57, 212, 219, 29, 101, 148, 146, 98, 79, 194, 17,
        170, 96, 52, 245, 181, 246, 237, 16, 93, 40, 185, 229, 139, 154, 228, 131,
        176, 237, 127, 17, 140, 74, 160, 253, 231, 141, 13, 217, 115, 57, 114,
        241, 245, 23, 62, 198, 40, 17, 252, 146, 166, 150, 173, 36, 100, 152,
        218, 90, 125, 20, 125, 89, 19, 229, 123, 51, 130, 11, 127, 190, 156,
        183, 67, 9, 64, 71, 225, 99, 50, 213, 82, 8, 87, 122, 41, 236, 26, 92,
        237, 127, 57, 246, 137, 253, 241, 11, 115, 99, 6, 161, 80, 171, 228,
        166, 144, 148,
    ];

    #[test]
    fn verifies_fixed_header_rsa_pss_signature_with_external_key() {
        use rsa::pkcs8::DecodePublicKey;

        let public_key = match rsa::PublicKey::from_public_key_pem(TEST_FIXED_KEY_PEM) {
            Ok(key) => key,
            Err(error) => panic!("test public key is invalid: {error:?}"),
        };
        let mut plaintext = build_decrypted_header(NcaVersion::Nca3);
        plaintext[..0x100].copy_from_slice(&TEST_FIXED_SIGNATURE);
        let header = match NcaHeader::parse_decrypted(0x2000, &plaintext) {
            Ok(header) => header,
            Err(error) => panic!("signed NCA header fixture rejected: {error:?}"),
        };
        assert!(header.verify_fixed_key_signature(&public_key).is_ok());
        assert!(header.verify_signatures(&public_key, None).is_ok());
        assert!(!header.has_npdm_signature());
    }

    #[test]
    fn rejects_modified_header_under_valid_rsa_pss_signature() {
        use rsa::pkcs8::DecodePublicKey;

        let public_key = match rsa::PublicKey::from_public_key_pem(TEST_FIXED_KEY_PEM) {
            Ok(key) => key,
            Err(error) => panic!("test public key is invalid: {error:?}"),
        };
        let mut plaintext = build_decrypted_header(NcaVersion::Nca3);
        plaintext[..0x100].copy_from_slice(&TEST_FIXED_SIGNATURE);
        plaintext[PROGRAM_ID_OFFSET] ^= 1;
        let header = match NcaHeader::parse_decrypted(0x2000, &plaintext) {
            Ok(header) => header,
            Err(error) => panic!("modified NCA header fixture rejected structurally: {error:?}"),
        };
        assert_eq!(
            header.verify_fixed_key_signature(&public_key),
            Err(NcaError::SignatureVerificationFailed)
        );
    }

    #[test]
    fn requires_npdm_key_when_npdm_signature_is_present() {
        let mut plaintext = build_decrypted_header(NcaVersion::Nca3);
        plaintext[0x100] = 1;
        let header = match NcaHeader::parse_decrypted(0x2000, &plaintext) {
            Ok(header) => header,
            Err(error) => panic!("NPDM signature fixture rejected: {error:?}"),
        };
        assert!(header.has_npdm_signature());
        assert_eq!(
            header.verify_npdm_signature(None),
            Err(NcaError::MissingNpdmSignatureKey)
        );
    }


    fn build_decrypted_header(version: NcaVersion) -> [u8; NCA_ENCRYPTED_HEADER_BYTES] {
        let mut bytes = [0u8; NCA_ENCRYPTED_HEADER_BYTES];
        bytes[MAGIC_OFFSET..MAGIC_OFFSET + 4].copy_from_slice(match version {
            NcaVersion::Nca2 => b"NCA2",
            NcaVersion::Nca3 => b"NCA3",
        });
        bytes[DISTRIBUTION_OFFSET] = 0;
        bytes[CONTENT_TYPE_OFFSET] = 0;
        bytes[KEY_GENERATION_OLD_OFFSET] = 2;
        bytes[KEY_AREA_INDEX_OFFSET] = 0;
        bytes[CONTENT_SIZE_OFFSET..CONTENT_SIZE_OFFSET + 8]
            .copy_from_slice(&0x2000u64.to_le_bytes());
        bytes[PROGRAM_ID_OFFSET..PROGRAM_ID_OFFSET + 8]
            .copy_from_slice(&0x0100_0000_0000_1000u64.to_le_bytes());
        bytes[CONTENT_INDEX_OFFSET..CONTENT_INDEX_OFFSET + 4]
            .copy_from_slice(&3u32.to_le_bytes());
        bytes[SDK_VERSION_OFFSET..SDK_VERSION_OFFSET + 4]
            .copy_from_slice(&0x0012_0000u32.to_le_bytes());
        bytes[KEY_GENERATION_OFFSET] = 0x17;
        bytes[SIGNATURE_KEY_GENERATION_OFFSET] = 0x09;

        let section_slot = 0usize;
        let entry_offset = SECTION_ENTRIES_OFFSET + section_slot * 0x10;
        bytes[entry_offset..entry_offset + 4].copy_from_slice(&8u32.to_le_bytes());
        bytes[entry_offset + 4..entry_offset + 8].copy_from_slice(&16u32.to_le_bytes());

        let fs_start = FS_HEADERS_OFFSET + section_slot * NCA_SECTOR_BYTES;
        bytes[fs_start..fs_start + 2].copy_from_slice(&2u16.to_le_bytes());
        bytes[fs_start + 2] = 1;
        bytes[fs_start + 3] = 2;
        bytes[fs_start + 4] = 3;
        bytes[fs_start + 0x140..fs_start + 0x148]
            .copy_from_slice(&[7, 6, 5, 4, 3, 2, 1, 0]);
        let digest: [u8; 32] = Sha256::digest(&bytes[fs_start..fs_start + NCA_SECTOR_BYTES]).into();
        let hash_start = SECTION_HASHES_OFFSET + section_slot * 0x20;
        bytes[hash_start..hash_start + 0x20].copy_from_slice(&digest);

        bytes
    }

    fn encrypt_header(
        mut plain: [u8; NCA_ENCRYPTED_HEADER_BYTES],
        version: NcaVersion,
    ) -> [u8; NCA_ENCRYPTED_HEADER_BYTES] {
        let key = Array::<u8, U32>(TEST_KEY);
        let (key_one, key_two) = key.split::<U16>();
        let xts = Xts128::<Aes128>::new(
            Aes128::new(&key_one),
            Aes128::new(&key_two),
        );
        xts.encrypt_area(
            &mut plain[..NCA_HEADER_BYTES],
            NCA_SECTOR_BYTES,
            0,
            nintendo_tweak,
        );
        match version {
            NcaVersion::Nca3 => xts.encrypt_area(
                &mut plain[NCA_HEADER_BYTES..],
                NCA_SECTOR_BYTES,
                2,
                nintendo_tweak,
            ),
            NcaVersion::Nca2 => {
                for section_index in 0..NCA_SECTION_COUNT {
                    let start = FS_HEADERS_OFFSET + section_index * NCA_SECTOR_BYTES;
                    let end = start + NCA_SECTOR_BYTES;
                    xts.encrypt_area(
                        &mut plain[start..end],
                        NCA_SECTOR_BYTES,
                        0,
                        nintendo_tweak,
                    );
                }
            }
        }
        plain
    }

    fn nca_fixture(version: NcaVersion) -> Vec<u8> {
        let encrypted = encrypt_header(build_decrypted_header(version), version);
        let mut file = vec![0u8; 0x2000];
        file[..NCA_ENCRYPTED_HEADER_BYTES].copy_from_slice(&encrypted);
        file
    }



    #[test]
    fn derives_nca_kaek_from_master_key_and_key_sources() {
        let plaintext_header = build_decrypted_header(NcaVersion::Nca3);
        let header = match NcaHeader::parse_decrypted(0x2000, &plaintext_header) {
            Ok(header) => header,
            Err(error) => panic!("valid NCA KAEK fixture rejected: {error:?}"),
        };

        let master_key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6,
            0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
        ];
        let aes_kek_generation_source = [
            0x8d, 0xf4, 0xe9, 0xaa, 0xc5, 0xc7, 0x57, 0x3a,
            0x27, 0xd8, 0xd0, 0x55, 0xd6, 0xe4, 0xd6, 0x4b,
        ];
        let aes_key_generation_source = [
            0x80, 0xe7, 0xd7, 0x50, 0xa2, 0x1b, 0x14, 0x6a,
            0x09, 0x9a, 0x1a, 0x07, 0x65, 0x08, 0x93, 0xf1,
        ];
        let key_area_key_sources = [
            [
                0x72, 0x21, 0x39, 0x39, 0x18, 0xa2, 0x4d, 0x7d,
                0x0e, 0xe3, 0xf2, 0x22, 0x3b, 0xfa, 0x5b, 0x35,
            ],
            [0u8; 16],
            [0u8; 16],
        ];

        assert_eq!(header.master_key_revision(), Ok(0x16));
        let kaek = match header.derive_key_area_encryption_key(
            &master_key,
            &aes_kek_generation_source,
            &aes_key_generation_source,
            &key_area_key_sources,
        ) {
            Ok(key) => key,
            Err(error) => panic!("KAEK derivation failed: {error:?}"),
        };
        assert_eq!(
            kaek.as_bytes(),
            &[
                0x0f, 0x0e, 0x0d, 0x0c, 0x0b, 0x0a, 0x09, 0x08,
                0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x00,
            ]
        );
    }

    #[test]
    fn rejects_invalid_nca_key_area_index() {
        let mut plaintext_header = build_decrypted_header(NcaVersion::Nca3);
        plaintext_header[KEY_AREA_INDEX_OFFSET] = 3;
        let header = match NcaHeader::parse_decrypted(0x2000, &plaintext_header) {
            Ok(header) => header,
            Err(error) => panic!("invalid KAEK index should be rejected at derivation: {error:?}"),
        };
        assert_eq!(
            header.derive_key_area_encryption_key(
                &[0x11; 16],
                &[0x22; 16],
                &[0x33; 16],
                &[[0x44; 16]; 3],
            ).err(),
            Some(NcaError::InvalidKeyAreaIndex)
        );
    }

    #[test]
    fn maps_both_zero_and_one_generation_to_master_key_zero() {
        let mut plaintext_header = build_decrypted_header(NcaVersion::Nca3);
        plaintext_header[KEY_GENERATION_OLD_OFFSET] = 0;
        plaintext_header[KEY_GENERATION_OFFSET] = 1;
        let first = match NcaHeader::parse_decrypted(0x2000, &plaintext_header) {
            Ok(header) => header,
            Err(error) => panic!("generation zero fixture rejected: {error:?}"),
        };
        assert_eq!(first.master_key_revision(), Ok(0));

        plaintext_header[KEY_GENERATION_OLD_OFFSET] = 1;
        plaintext_header[KEY_GENERATION_OFFSET] = 0;
        let second = match NcaHeader::parse_decrypted(0x2000, &plaintext_header) {
            Ok(header) => header,
            Err(error) => panic!("generation one fixture rejected: {error:?}"),
        };
        assert_eq!(second.master_key_revision(), Ok(0));
    }


    #[test]
    fn decrypts_rights_id_ticket_title_key_with_selected_master_key() {
        let mut plaintext_header = build_decrypted_header(NcaVersion::Nca3);
        plaintext_header[RIGHTS_ID_OFFSET..RIGHTS_ID_OFFSET + 16]
            .copy_from_slice(&[
                0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
            ]);
        let header = match NcaHeader::parse_decrypted(0x2000, &plaintext_header) {
            Ok(header) => header,
            Err(error) => panic!("rights-ID NCA fixture rejected: {error:?}"),
        };

        let master_key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6,
            0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
        ];
        let titlekek_source = [
            0x8d, 0xf4, 0xe9, 0xaa, 0xc5, 0xc7, 0x57, 0x3a,
            0x27, 0xd8, 0xd0, 0x55, 0xd6, 0xe4, 0xd6, 0x4b,
        ];
        let encrypted_title_key = [
            0x72, 0x21, 0x39, 0x39, 0x18, 0xa2, 0x4d, 0x7d,
            0x0e, 0xe3, 0xf2, 0x22, 0x3b, 0xfa, 0x5b, 0x35,
        ];
        let title_key = match header.decrypt_rights_id_title_key(
            &master_key,
            &titlekek_source,
            &encrypted_title_key,
        ) {
            Ok(key) => key,
            Err(error) => panic!("ticket title key decryption failed: {error:?}"),
        };
        assert_eq!(
            title_key.as_bytes(),
            &[
                0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88,
                0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00,
            ]
        );
    }

    #[test]
    fn refuses_ticket_title_key_path_without_rights_id() {
        let plaintext_header = build_decrypted_header(NcaVersion::Nca3);
        let header = match NcaHeader::parse_decrypted(0x2000, &plaintext_header) {
            Ok(header) => header,
            Err(error) => panic!("valid NCA fixture rejected: {error:?}"),
        };
        assert_eq!(
            header.decrypt_rights_id_title_key(
                &[0x11; 16],
                &[0x22; 16],
                &[0x33; 16],
            ).err(),
            Some(NcaError::RightsIdNotPresent)
        );
    }

    #[test]
    fn decrypts_four_nca_key_area_blocks_with_aes128_ecb() {
        let mut plaintext_header = build_decrypted_header(NcaVersion::Nca3);
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6,
            0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
        ];
        let plaintext_block = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96,
            0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17, 0x2a,
        ];
        let ciphertext_block = [
            0x3a, 0xd7, 0x7b, 0xb4, 0x0d, 0x7a, 0x36, 0x60,
            0xa8, 0x9e, 0xca, 0xf3, 0x24, 0x66, 0xef, 0x97,
        ];
        for slot in 0..4 {
            let start = ENCRYPTED_KEY_AREA_OFFSET + slot * 16;
            plaintext_header[start..start + 16].copy_from_slice(&ciphertext_block);
        }
        let header = match NcaHeader::parse_decrypted(0x2000, &plaintext_header) {
            Ok(header) => header,
            Err(error) => panic!("valid key-area fixture rejected: {error:?}"),
        };
        let keys = match header.decrypt_key_area(&key) {
            Ok(keys) => keys,
            Err(error) => panic!("valid key area could not be decrypted: {error:?}"),
        };
        for slot in 0..4 {
            assert_eq!(keys.key(slot), Some(&plaintext_block));
        }
    }

    #[test]
    fn refuses_key_area_decryption_for_rights_id_ncas() {
        let mut plaintext_header = build_decrypted_header(NcaVersion::Nca3);
        plaintext_header[RIGHTS_ID_OFFSET] = 1;
        let header = match NcaHeader::parse_decrypted(0x2000, &plaintext_header) {
            Ok(header) => header,
            Err(error) => panic!("rights-ID fixture rejected: {error:?}"),
        };
        assert_eq!(
            header.decrypt_key_area(&[0x42; 16]).err(),
            Some(NcaError::RightsIdRequiresTitleKey)
        );
    }


    #[test]
    fn decrypts_nca_ctr_section_using_nca_media_offset_counter() {
        let plaintext_header = build_decrypted_header(NcaVersion::Nca3);
        let header = match NcaHeader::parse_decrypted(0x2000, &plaintext_header) {
            Ok(header) => header,
            Err(error) => panic!("valid NCA CTR fixture rejected: {error:?}"),
        };
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6,
            0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
        ];
        let mut ciphertext = [
            0xd3, 0x37, 0xd5, 0x9e, 0x80, 0x96, 0x9a, 0x3e,
            0x9c, 0x9e, 0x65, 0xa1, 0xd8, 0xa9, 0xb9, 0x22,
        ];
        assert!(header.decrypt_section_ctr_in_place(0, &key, 0, &mut ciphertext).is_ok());
        assert_eq!(
            ciphertext,
            [
                0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96,
                0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17, 0x2a,
            ]
        );
    }

    #[test]
    fn decrypts_unaligned_ctr_ranges_and_uses_key_area_slot_two() {
        let plaintext_header = build_decrypted_header(NcaVersion::Nca3);
        let header = match NcaHeader::parse_decrypted(0x2000, &plaintext_header) {
            Ok(header) => header,
            Err(error) => panic!("valid NCA CTR fixture rejected: {error:?}"),
        };
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6,
            0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
        ];
        let section = match header.section(0) {
            Some(section) => section,
            None => panic!("NCA section not present in fixture"),
        };
        let counter = section_ctr_initial_counter(section);
        let key_array = Array::<u8, U16>(key);
        let iv = Array::<u8, U16>(counter);
        let mut encryptor = Ctr128BE::<Aes128>::new(&key_array, &iv);
        encryptor.seek(7);
        let mut ciphertext = *b"unaligned CTR payload";
        let expected = ciphertext;
        encryptor.apply_keystream(&mut ciphertext);

        let mut decrypted = ciphertext;
        let keys = NcaKeyArea { keys: [key, key, key, key] };
        assert!(header.decrypt_section_ctr_with_key_area(0, &keys, 7, &mut decrypted).is_ok());
        assert_eq!(decrypted, expected);
    }

    #[test]
    fn rejects_ctr_range_outside_section_and_unsupported_ctr_ex() {
        let mut plaintext_header = build_decrypted_header(NcaVersion::Nca3);
        let header = match NcaHeader::parse_decrypted(0x2000, &plaintext_header) {
            Ok(header) => header,
            Err(error) => panic!("valid NCA CTR fixture rejected: {error:?}"),
        };
        let mut bytes = [0u8; 8];
        assert_eq!(
            header.decrypt_section_ctr_in_place(0, &[0x11; 16], 0x1000 - 4, &mut bytes),
            Err(NcaError::InvalidSectionRange)
        );

        let fs_start = FS_HEADERS_OFFSET;
        plaintext_header[fs_start + 4] = 4;
        let digest: [u8; 32] =
            Sha256::digest(&plaintext_header[fs_start..fs_start + NCA_SECTOR_BYTES]).into();
        plaintext_header[SECTION_HASHES_OFFSET..SECTION_HASHES_OFFSET + 0x20]
            .copy_from_slice(&digest);
        let ctr_ex_header = match NcaHeader::parse_decrypted(0x2000, &plaintext_header) {
            Ok(header) => header,
            Err(error) => panic!("CTR-Ex fixture rejected during parse: {error:?}"),
        };
        assert_eq!(
            ctr_ex_header.decrypt_section_ctr_in_place(0, &[0x11; 16], 0, &mut bytes),
            Err(NcaError::UnsupportedSectionCipher)
        );
    }

    #[test]
    fn decrypts_nca3_header_with_contiguous_xts_sector_indexes() {
        let fixture = nca_fixture(NcaVersion::Nca3);
        let archive = NcaArchive::open(&fixture, &TEST_KEY);
        assert!(archive.is_ok());
        let archive = match archive {
            Ok(archive) => archive,
            Err(error) => panic!("NCA3 fixture rejected: {error:?}"),
        };
        assert_eq!(archive.header().version, NcaVersion::Nca3);
        assert_eq!(archive.header().program_id, 0x0100_0000_0000_1000);
        assert_eq!(archive.header().key_generation, 0x17);
        assert_eq!(archive.header().content_size, 0x2000);
        assert_eq!(archive.header().section(0).map(|s| s.entry.byte_offset), Some(0x1000));
        assert_eq!(archive.section_bytes(0).map(<[u8]>::len), Some(0x1000));
    }

    #[test]
    fn decrypts_nca2_section_headers_as_independent_xts_units() {
        let fixture = nca_fixture(NcaVersion::Nca2);
        let header = NcaHeader::decrypt(&fixture, &TEST_KEY);
        assert!(header.is_ok());
        assert_eq!(header.map(|parsed| parsed.version), Ok(NcaVersion::Nca2));
    }

    #[test]
    fn rejects_wrong_header_key() {
        let fixture = nca_fixture(NcaVersion::Nca3);
        let wrong_key = [0xA7; 32];
        assert_eq!(NcaHeader::decrypt(&fixture, &wrong_key), Err(NcaError::InvalidMagic));
    }

    #[test]
    fn rejects_truncated_metadata() {
        assert_eq!(
            NcaHeader::decrypt(&[0u8; NCA_ENCRYPTED_HEADER_BYTES - 1], &TEST_KEY),
            Err(NcaError::TruncatedHeader)
        );
    }

    #[test]
    fn rejects_section_header_hash_mismatch() {
        let mut header = build_decrypted_header(NcaVersion::Nca3);
        header[SECTION_HASHES_OFFSET] ^= 0x80;
        assert_eq!(
            NcaHeader::parse_decrypted(0x2000, &header),
            Err(NcaError::SectionHeaderHashMismatch)
        );
    }

    #[test]
    fn rejects_section_ranges_outside_declared_content_size() {
        let mut header = build_decrypted_header(NcaVersion::Nca3);
        let entry_offset = SECTION_ENTRIES_OFFSET;
        header[entry_offset + 4..entry_offset + 8].copy_from_slice(&32u32.to_le_bytes());
        assert_eq!(
            NcaHeader::parse_decrypted(0x2000, &header),
            Err(NcaError::InvalidSectionRange)
        );
    }

    #[test]
    fn rejects_overlapping_sections() {
        let mut header = build_decrypted_header(NcaVersion::Nca3);
        header[CONTENT_SIZE_OFFSET..CONTENT_SIZE_OFFSET + 8]
            .copy_from_slice(&0x3000u64.to_le_bytes());
        let second_entry = SECTION_ENTRIES_OFFSET + 0x10;
        header[second_entry..second_entry + 4].copy_from_slice(&12u32.to_le_bytes());
        header[second_entry + 4..second_entry + 8].copy_from_slice(&20u32.to_le_bytes());
        let second_fs = FS_HEADERS_OFFSET + NCA_SECTOR_BYTES;
        header[second_fs..second_fs + 2].copy_from_slice(&2u16.to_le_bytes());
        let hash: [u8; 32] = Sha256::digest(&header[second_fs..second_fs + NCA_SECTOR_BYTES]).into();
        let hash_start = SECTION_HASHES_OFFSET + 0x20;
        header[hash_start..hash_start + 0x20].copy_from_slice(&hash);
        assert_eq!(
            NcaHeader::parse_decrypted(0x3000, &header),
            Err(NcaError::InvalidSectionRange)
        );
    }

    #[test]
    fn validates_nca_section_header_filesystem_fields() {
        let mut header = build_decrypted_header(NcaVersion::Nca3);
        let fs_start = FS_HEADERS_OFFSET;
        header[fs_start + 3] = 7;
        let hash: [u8; 32] = Sha256::digest(&header[fs_start..fs_start + NCA_SECTOR_BYTES]).into();
        header[SECTION_HASHES_OFFSET..SECTION_HASHES_OFFSET + 0x20].copy_from_slice(&hash);
        assert_eq!(
            NcaHeader::parse_decrypted(0x2000, &header),
            Err(NcaError::UnsupportedHashType)
        );
    }
}
