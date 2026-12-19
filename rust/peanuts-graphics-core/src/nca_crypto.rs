//! Pure Rust NCA AES operations and transactional header decryption.
//!
//! AES block operations are provided by RustCrypto. NCA-specific CTR and XTS
//! constructions are kept here with explicit offset/tweak semantics and known
//! answer regression vectors. XTS/CTR do not authenticate data; callers must
//! continue to verify the NCA integrity tree before trusting decrypted content.

use aes::{
    cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit},
    Aes128,
};
use zeroize::Zeroize;

use crate::{
    nca_main_header::{parse_decrypted_header, NcaMainHeaderMetadataFfi},
    sha256::digest,
};

pub const NCA_HEADER_REGION_SIZE: usize = 0xC00;
pub const NCA_HEADER_SECTOR_SIZE: usize = 0x200;
pub const AES_BLOCK_SIZE: usize = 16;
pub const ENCRYPTED_KEY_AREA_SIZE: usize = 0x100;
pub const AES_CTR_KEY_OFFSET: usize = 2 * AES_BLOCK_SIZE;
pub const NCA_HEADER_KEY_SIZE: usize = 32;
pub const SECTION_HEADER_OFFSET: usize = 0x400;
pub const SECTION_HEADER_SIZE: usize = 0x200;
pub const SECTION_HEADER_HASH_OFFSET: usize = 0x280;
pub const SECTION_HEADER_HASH_SIZE: usize = 0x20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NcaCryptoError {
    InvalidInput,
    InvalidKeySize,
    EncryptedKeyAreaTooSmall,
    OffsetOutOfRange,
    HeaderRegionTooSmall,
    EntryTooSmall,
    UnsupportedNcaVersion,
    InvalidDecryptedHeader(i32),
    SectionHeaderHashMismatch { index: usize, verified: usize },
}

pub struct SecretKey16([u8; AES_BLOCK_SIZE]);

impl SecretKey16 {
    pub fn as_bytes(&self) -> &[u8; AES_BLOCK_SIZE] {
        &self.0
    }
}

impl Drop for SecretKey16 {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

fn aes128_decrypt_block(key: &[u8; AES_BLOCK_SIZE], input: &[u8; AES_BLOCK_SIZE])
    -> [u8; AES_BLOCK_SIZE]
{
    let mut key_array = Array::from(*key);
    let cipher = Aes128::new(&key_array);
    key_array.as_mut_slice().zeroize();
    let mut block = Array::from(*input);
    cipher.decrypt_block(&mut block);
    let mut output = [0u8; AES_BLOCK_SIZE];
    output.copy_from_slice(&block);
    block.as_mut_slice().zeroize();
    output
}

fn aes128_encrypt_block(key: &[u8; AES_BLOCK_SIZE], input: &[u8; AES_BLOCK_SIZE])
    -> [u8; AES_BLOCK_SIZE]
{
    let mut key_array = Array::from(*key);
    let cipher = Aes128::new(&key_array);
    key_array.as_mut_slice().zeroize();
    let mut block = Array::from(*input);
    cipher.encrypt_block(&mut block);
    let mut output = [0u8; AES_BLOCK_SIZE];
    output.copy_from_slice(&block);
    block.as_mut_slice().zeroize();
    output
}

/// Decrypt the software AES-CTR key from encrypted_key_area + 2 * 16.
/// This is a single AES-128-ECB block unwrap; it does not derive key-area
/// access keys, resolve title keys, or handle rights-ID tickets.
pub fn decrypt_aes_ctr_key(
    encrypted_key_area: &[u8],
    key_area_access_key: &[u8],
) -> Result<SecretKey16, NcaCryptoError> {
    if encrypted_key_area.len() < ENCRYPTED_KEY_AREA_SIZE {
        return Err(NcaCryptoError::EncryptedKeyAreaTooSmall);
    }
    if key_area_access_key.len() != AES_BLOCK_SIZE {
        return Err(NcaCryptoError::InvalidKeySize);
    }

    let key: &[u8; AES_BLOCK_SIZE] = key_area_access_key
        .try_into()
        .map_err(|_| NcaCryptoError::InvalidKeySize)?;
    let encrypted_key: &[u8; AES_BLOCK_SIZE] = encrypted_key_area
        .get(AES_CTR_KEY_OFFSET..AES_CTR_KEY_OFFSET + AES_BLOCK_SIZE)
        .ok_or(NcaCryptoError::EncryptedKeyAreaTooSmall)?
        .try_into()
        .map_err(|_| NcaCryptoError::EncryptedKeyAreaTooSmall)?;

    Ok(SecretKey16(aes128_decrypt_block(key, encrypted_key)))
}

/// Decrypt an arbitrary byte range of an NCA AES-CTR section in place.
///
/// The IV is [big-endian upper_iv][big-endian absolute_nca_offset / 16].
/// The absolute offset is relative to the beginning of the containing NCA
/// entry, not the section. Unaligned byte ranges are supported.
pub fn decrypt_aes_ctr_at_offset(
    bytes: &mut [u8],
    key: &[u8],
    upper_iv: u64,
    absolute_nca_offset: u64,
) -> Result<(), NcaCryptoError> {
    if key.len() != AES_BLOCK_SIZE {
        return Err(NcaCryptoError::InvalidKeySize);
    }
    let maximum_offset = i64::MAX as u64;
    let byte_count = u64::try_from(bytes.len()).map_err(|_| NcaCryptoError::OffsetOutOfRange)?;
    if absolute_nca_offset > maximum_offset
        || byte_count > maximum_offset.saturating_sub(absolute_nca_offset)
    {
        return Err(NcaCryptoError::OffsetOutOfRange);
    }
    if bytes.is_empty() {
        return Ok(());
    }

    let key_array: &[u8; AES_BLOCK_SIZE] = key
        .try_into()
        .map_err(|_| NcaCryptoError::InvalidKeySize)?;
    let mut key_array = Array::from(*key_array);
    let cipher = Aes128::new(&key_array);
    key_array.as_mut_slice().zeroize();

    let mut counter = [0u8; AES_BLOCK_SIZE];
    counter[..8].copy_from_slice(&upper_iv.to_be_bytes());
    counter[8..].copy_from_slice(&(absolute_nca_offset / AES_BLOCK_SIZE as u64).to_be_bytes());

    let mut stream_offset = (absolute_nca_offset % AES_BLOCK_SIZE as u64) as usize;
    let mut consumed = 0usize;
    let mut stream_block = Array::from([0u8; AES_BLOCK_SIZE]);

    while consumed < bytes.len() {
        stream_block.copy_from_slice(&counter);
        cipher.encrypt_block(&mut stream_block);
        let amount = core::cmp::min(AES_BLOCK_SIZE - stream_offset, bytes.len() - consumed);
        for index in 0..amount {
            bytes[consumed + index] ^= stream_block[stream_offset + index];
        }
        consumed += amount;
        stream_offset = 0;

        // Atmosphère adds the next block number to the complete 128-bit
        // counter in big-endian order.
        for counter_index in (0..AES_BLOCK_SIZE).rev() {
            let (next, carry) = counter[counter_index].overflowing_add(1);
            counter[counter_index] = next;
            if !carry {
                break;
            }
        }
    }

    counter.zeroize();
    stream_block.as_mut_slice().zeroize();
    Ok(())
}

fn multiply_xts_tweak(tweak: &mut [u8; AES_BLOCK_SIZE]) {
    // XTS tweak is a little-endian polynomial. Carry exits byte 15 and the
    // reduction polynomial contributes 0x87 to byte 0.
    let reduce = (tweak[15] & 0x80) != 0;
    for index in (1..AES_BLOCK_SIZE).rev() {
        tweak[index] = (tweak[index] << 1) | (tweak[index - 1] >> 7);
    }
    tweak[0] <<= 1;
    if reduce {
        tweak[0] ^= 0x87;
    }
}

fn decrypt_xts_sector(
    encrypted: &[u8],
    plaintext: &mut [u8],
    data_cipher: &Aes128,
    tweak_cipher: &Aes128,
    sector_number: u64,
) {
    let mut iv = [0u8; AES_BLOCK_SIZE];
    iv[8..].copy_from_slice(&sector_number.to_be_bytes());
    let mut tweak_block = Array::from(iv);
    tweak_cipher.encrypt_block(&mut tweak_block);
    let mut tweak = [0u8; AES_BLOCK_SIZE];
    tweak.copy_from_slice(&tweak_block);

    for (ciphertext_block, plaintext_block) in encrypted
        .chunks_exact(AES_BLOCK_SIZE)
        .zip(plaintext.chunks_exact_mut(AES_BLOCK_SIZE))
    {
        let mut block = Array::from([0u8; AES_BLOCK_SIZE]);
        for index in 0..AES_BLOCK_SIZE {
            block[index] = ciphertext_block[index] ^ tweak[index];
        }
        data_cipher.decrypt_block(&mut block);
        for index in 0..AES_BLOCK_SIZE {
            plaintext_block[index] = block[index] ^ tweak[index];
        }
        multiply_xts_tweak(&mut tweak);
        block.as_mut_slice().zeroize();
    }

    iv.zeroize();
    tweak.zeroize();
    tweak_block.as_mut_slice().zeroize();
}

/// Decrypted NCA header data, published only after structural parsing and
/// every present section-header hash has been verified.
pub struct DecryptedNcaHeader {
    pub plaintext: [u8; NCA_HEADER_REGION_SIZE],
    pub metadata: NcaMainHeaderMetadataFfi,
    pub section_header_hashes_verified: usize,
}

fn constant_time_equal(lhs: &[u8; SECTION_HEADER_HASH_SIZE], rhs: &[u8]) -> bool {
    if rhs.len() != SECTION_HEADER_HASH_SIZE {
        return false;
    }
    let mut difference = 0u8;
    for index in 0..SECTION_HEADER_HASH_SIZE {
        difference |= lhs[index] ^ rhs[index];
    }
    difference == 0
}

fn verify_section_header_hashes(
    region: &[u8; NCA_HEADER_REGION_SIZE],
    metadata: &NcaMainHeaderMetadataFfi,
) -> Result<usize, (usize, usize)> {
    let mut verified = 0usize;
    for (index, fs_info) in metadata.file_systems.iter().enumerate() {
        if fs_info.start_sector == 0 && fs_info.end_sector == 0 {
            continue;
        }
        let header_start = SECTION_HEADER_OFFSET + index * SECTION_HEADER_SIZE;
        let expected_start = SECTION_HEADER_HASH_OFFSET + index * SECTION_HEADER_HASH_SIZE;
        let actual = digest(&region[header_start..header_start + SECTION_HEADER_SIZE]);
        if !constant_time_equal(
            &actual,
            &region[expected_start..expected_start + SECTION_HEADER_HASH_SIZE],
        ) {
            return Err((index, verified));
        }
        verified += 1;
    }
    Ok(verified)
}

/// Decrypt the first 0xC00 bytes of an NCA entry using its 32-byte header key.
///
/// NCA2 uses tweak sector 0 for each section-header sector. NCA3 uses sector
/// numbers 2 through 5. The first two sectors always use tweak values 0 and 1.
/// This operation does not verify the NCA RSA Sign1 signature.
pub fn decrypt_nca_header_region(
    encrypted: &[u8],
    header_key: &[u8],
    nca_entry_size: u64,
) -> Result<DecryptedNcaHeader, NcaCryptoError> {
    if header_key.len() != NCA_HEADER_KEY_SIZE {
        return Err(NcaCryptoError::InvalidKeySize);
    }
    if encrypted.len() < NCA_HEADER_REGION_SIZE {
        return Err(NcaCryptoError::HeaderRegionTooSmall);
    }
    if nca_entry_size < NCA_HEADER_REGION_SIZE as u64 {
        return Err(NcaCryptoError::EntryTooSmall);
    }

    let key1: &[u8; AES_BLOCK_SIZE] = header_key[..AES_BLOCK_SIZE]
        .try_into().map_err(|_| NcaCryptoError::InvalidKeySize)?;
    let key2: &[u8; AES_BLOCK_SIZE] = header_key[AES_BLOCK_SIZE..]
        .try_into().map_err(|_| NcaCryptoError::InvalidKeySize)?;
    let mut key1_array = Array::from(*key1);
    let mut key2_array = Array::from(*key2);
    let data_cipher = Aes128::new(&key1_array);
    let tweak_cipher = Aes128::new(&key2_array);
    key1_array.as_mut_slice().zeroize();
    key2_array.as_mut_slice().zeroize();

    let mut candidate = [0u8; NCA_HEADER_REGION_SIZE];
    candidate.copy_from_slice(&encrypted[..NCA_HEADER_REGION_SIZE]);

    for sector in 0..2usize {
        let offset = sector * NCA_HEADER_SECTOR_SIZE;
        decrypt_xts_sector(
            &encrypted[offset..offset + NCA_HEADER_SECTOR_SIZE],
            &mut candidate[offset..offset + NCA_HEADER_SECTOR_SIZE],
            &data_cipher,
            &tweak_cipher,
            sector as u64,
        );
    }

    let magic = &candidate[0x200..0x204];
    let is_nca2 = magic == b"NCA2";
    let is_nca3 = magic == b"NCA3";
    if !is_nca2 && !is_nca3 {
        candidate.zeroize();
        return Err(NcaCryptoError::UnsupportedNcaVersion);
    }

    for sector in 2..(NCA_HEADER_REGION_SIZE / NCA_HEADER_SECTOR_SIZE) {
        let offset = sector * NCA_HEADER_SECTOR_SIZE;
        let sector_number = if is_nca2 { 0 } else { sector as u64 };
        decrypt_xts_sector(
            &encrypted[offset..offset + NCA_HEADER_SECTOR_SIZE],
            &mut candidate[offset..offset + NCA_HEADER_SECTOR_SIZE],
            &data_cipher,
            &tweak_cipher,
            sector_number,
        );
    }

    let metadata = match parse_decrypted_header(&candidate[..0x400], nca_entry_size) {
        Ok(value) => value,
        Err(error) => {
            candidate.zeroize();
            return Err(NcaCryptoError::InvalidDecryptedHeader(error));
        }
    };

    let verified = match verify_section_header_hashes(&candidate, &metadata) {
        Ok(value) => value,
        Err((index, verified)) => {
            candidate.zeroize();
            return Err(NcaCryptoError::SectionHeaderHashMismatch { index, verified });
        }
    };

    Ok(DecryptedNcaHeader {
        plaintext: candidate,
        metadata,
        section_header_hashes_verified: verified,
    })
}

/// Verify fixed NCA crypto dimensions and the supported AES block size.
pub fn abi_self_check() -> bool {
    AES_BLOCK_SIZE == 16
        && NCA_HEADER_KEY_SIZE == 32
        && NCA_HEADER_REGION_SIZE == 0xC00
        && ENCRYPTED_KEY_AREA_SIZE == 0x100
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aes_key() -> [u8; AES_BLOCK_SIZE] {
        core::array::from_fn(|index| index as u8)
    }

    #[test]
    fn unwraps_aes_ctr_key_with_fips_197_known_answer() {
        const CIPHERTEXT: [u8; 16] = [
            0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30,
            0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4, 0xc5, 0x5a,
        ];
        const EXPECTED: [u8; 16] = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
            0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
        ];
        let mut encrypted = [0u8; ENCRYPTED_KEY_AREA_SIZE];
        encrypted[AES_CTR_KEY_OFFSET..AES_CTR_KEY_OFFSET + AES_BLOCK_SIZE]
            .copy_from_slice(&CIPHERTEXT);
        let output = decrypt_aes_ctr_key(&encrypted, &aes_key()).unwrap();
        assert_eq!(output.as_bytes(), &EXPECTED);
        assert_eq!(
            decrypt_aes_ctr_key(&encrypted[..ENCRYPTED_KEY_AREA_SIZE - 1], &aes_key())
                .err(),
            Some(NcaCryptoError::EncryptedKeyAreaTooSmall)
        );
        assert_eq!(
            decrypt_aes_ctr_key(&encrypted, &[0u8; 15]).err(),
            Some(NcaCryptoError::InvalidKeySize)
        );
    }

    #[test]
    fn decrypts_nca_ctr_full_range_and_unaligned_random_access() {
        const PLAINTEXT: [u8; 64] = [
            0x07,0x14,0x21,0x2e,0x3b,0x48,0x55,0x62,
            0x6f,0x7c,0x89,0x96,0xa3,0xb0,0xbd,0xca,
            0xd7,0xe4,0xf1,0xfe,0x0b,0x18,0x25,0x32,
            0x3f,0x4c,0x59,0x66,0x73,0x80,0x8d,0x9a,
            0xa7,0xb4,0xc1,0xce,0xdb,0xe8,0xf5,0x02,
            0x0f,0x1c,0x29,0x36,0x43,0x50,0x5d,0x6a,
            0x77,0x84,0x91,0x9e,0xab,0xb8,0xc5,0xd2,
            0xdf,0xec,0xf9,0x06,0x13,0x20,0x2d,0x3a,
        ];
        const CIPHERTEXT: [u8; 64] = [
            0x1f,0xae,0x48,0x95,0x7d,0x29,0xab,0x87,
            0xc8,0xb0,0x17,0x57,0x04,0x81,0x5f,0xb2,
            0x18,0x75,0x5c,0x60,0xd6,0xe1,0xeb,0x56,
            0x64,0x1d,0x07,0x45,0xf1,0x51,0x45,0x56,
            0xc7,0xb6,0xa9,0x2c,0xad,0x4d,0xe8,0x05,
            0x26,0x18,0x87,0x7c,0x45,0x17,0x4f,0xde,
            0x13,0xb7,0xf8,0x73,0x5e,0x8c,0xdd,0x4a,
            0x73,0x9c,0xfe,0x2d,0xb2,0x2c,0x7a,0xa5,
        ];
        let key = aes_key();
        let upper_iv = 0x0102_0304_0506_0708;
        let mut whole = CIPHERTEXT;
        decrypt_aes_ctr_at_offset(&mut whole, &key, upper_iv, 0).unwrap();
        assert_eq!(whole, PLAINTEXT);

        let mut partial = CIPHERTEXT[0x25..0x25 + 23].to_vec();
        decrypt_aes_ctr_at_offset(&mut partial, &key, upper_iv, 0x25).unwrap();
        assert_eq!(&partial, &PLAINTEXT[0x25..0x25 + 23]);

        assert_eq!(
            decrypt_aes_ctr_at_offset(&mut partial, &[0u8; 15], upper_iv, 0x25),
            Err(NcaCryptoError::InvalidKeySize)
        );
        assert_eq!(
            decrypt_aes_ctr_at_offset(&mut partial, &key, upper_iv, i64::MAX as u64 + 1),
            Err(NcaCryptoError::OffsetOutOfRange)
        );
    }

    #[test]
    fn xts_tweak_multiplication_matches_little_endian_polynomial() {
        let mut tweak = [0u8; AES_BLOCK_SIZE];
        tweak[15] = 0x80;
        multiply_xts_tweak(&mut tweak);
        assert_eq!(tweak[0], 0x87);
        assert!(tweak[1..].iter().all(|value| *value == 0));
    }

    #[test]
    fn header_region_validation_is_transactional() {
        assert_eq!(
            decrypt_nca_header_region(&[0u8; NCA_HEADER_REGION_SIZE - 1], &[0u8; 32], 0x40000)
                .err(),
            Some(NcaCryptoError::HeaderRegionTooSmall)
        );
        assert_eq!(
            decrypt_nca_header_region(&[0u8; NCA_HEADER_REGION_SIZE], &[0u8; 31], 0x40000)
                .err(),
            Some(NcaCryptoError::InvalidKeySize)
        );
        assert_eq!(
            decrypt_nca_header_region(&[0u8; NCA_HEADER_REGION_SIZE], &[0u8; 32], 0xBFF)
                .err(),
            Some(NcaCryptoError::EntryTooSmall)
        );
        assert_eq!(
            decrypt_nca_header_region(&[0u8; NCA_HEADER_REGION_SIZE], &[0u8; 32], 0x40000)
                .err(),
            Some(NcaCryptoError::UnsupportedNcaVersion)
        );
    }
}
