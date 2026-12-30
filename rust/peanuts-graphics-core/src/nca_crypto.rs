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
use ctr::{
    cipher::{KeyIvInit, StreamCipher, StreamCipherSeek},
    Ctr128BE,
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

    /// Construct an owned, zeroizing AES-128 key from exactly 16 bytes.
    /// The caller's buffer is not retained.
    pub(crate) fn from_bytes(bytes: &[u8]) -> Result<Self, NcaCryptoError> {
        let key: &[u8; AES_BLOCK_SIZE] = bytes
            .try_into()
            .map_err(|_| NcaCryptoError::InvalidKeySize)?;
        Ok(Self(*key))
    }
}

impl Drop for SecretKey16 {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

pub(crate) fn aes128_decrypt_block(key: &[u8; AES_BLOCK_SIZE], input: &[u8; AES_BLOCK_SIZE])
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

/// Atmosphère SPL's AES key-generation source used by GenerateAesKey.
const KEY_GENERATION_SOURCE: [u8; AES_BLOCK_SIZE] = [
    0x89, 0x61, 0x5e, 0xe0, 0x5c, 0x31, 0xb6, 0x80,
    0x5f, 0xe5, 0x8f, 0x3d, 0xa2, 0x4f, 0x7a, 0xa8,
];

/// Reproduce Atmosphère's GenerateAesKey operation for the NCA AES-CTR slot.
///
/// GenerateAesKey first loads the supplied key-area access key with
/// KeyGenerationSource, then decrypts the selected encrypted key-area block.
/// This is two AES-128-ECB decryptions; treating the prod.keys access key as
/// the final AES key (one direct decrypt) is incorrect.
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

    let access_key: &[u8; AES_BLOCK_SIZE] = key_area_access_key
        .try_into()
        .map_err(|_| NcaCryptoError::InvalidKeySize)?;
    let encrypted_key: &[u8; AES_BLOCK_SIZE] = encrypted_key_area
        .get(AES_CTR_KEY_OFFSET..AES_CTR_KEY_OFFSET + AES_BLOCK_SIZE)
        .ok_or(NcaCryptoError::EncryptedKeyAreaTooSmall)?
        .try_into()
        .map_err(|_| NcaCryptoError::EncryptedKeyAreaTooSmall)?;

    // SPL LoadAesKey(access_key, KeyGenerationSource) derives the actual
    // AES key; SPL DecryptAes then decrypts the NCA's AES-CTR key slot.
    let mut derived_key = aes128_decrypt_block(access_key, &KEY_GENERATION_SOURCE);
    let mut result = aes128_decrypt_block(&derived_key, encrypted_key);
    derived_key.zeroize();
    let secret = SecretKey16(result);
    result.zeroize();
    Ok(secret)
}

/// Decrypt an arbitrary byte range of an NCA AES-CTR section in place.
///
/// The IV is [big-endian upper_iv][big-endian absolute_nca_offset / 16].
/// The absolute offset is relative to the beginning of the containing NCA
/// entry, not the section. Unaligned byte ranges are supported.
#[optimize(speed)]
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

    // Atmosphère's AES-CTR storage seeds the 128-bit big-endian counter with
    // [upper IV][absolute NCA block index]. RustCrypto's maintained ctr crate
    // owns the counter increment and stream buffering. Seek handles the
    // byte-within-block offset for random-access reads.
    let mut initial_counter = [0u8; AES_BLOCK_SIZE];
    initial_counter[..8].copy_from_slice(&upper_iv.to_be_bytes());
    initial_counter[8..].copy_from_slice(
        &(absolute_nca_offset / AES_BLOCK_SIZE as u64).to_be_bytes(),
    );
    let mut key_block = Array::from(*key_array);
    let mut counter_block = Array::from(initial_counter);
    let mut cipher = Ctr128BE::<Aes128>::new(&key_block, &counter_block);
    key_block.as_mut_slice().zeroize();
    counter_block.as_mut_slice().zeroize();
    initial_counter.zeroize();

    cipher.seek((absolute_nca_offset % AES_BLOCK_SIZE as u64) as u32);
    cipher.apply_keystream(bytes);
    Ok(())
}


/// Bounded C ABI surface for the Android package-integrity adapter.
pub const NCA_CRYPTO_FFI_OK: i32 = 0;
pub const NCA_CRYPTO_FFI_INVALID_ARGUMENT: i32 = -1;
pub const NCA_CRYPTO_FFI_INVALID_KEY_SIZE: i32 = -2;
pub const NCA_CRYPTO_FFI_OFFSET_OUT_OF_RANGE: i32 = -3;
pub const NCA_CRYPTO_FFI_READ_TOO_LARGE: i32 = -4;
pub const NCA_CRYPTO_FFI_DECRYPTION_FAILED: i32 = -5;
pub const MAX_NCA_CTR_FFI_READ_BYTES: usize = 1024 * 1024;

fn clear_nca_ctr_key_output(output: *mut u8, output_capacity: usize) {
    if !output.is_null() && output_capacity != 0 {
        // Clear any writable prefix the caller actually declared, including
        // short buffers. The safety contract guarantees at least 16 writable
        // bytes for a non-null output pointer, but never clear beyond the key.
        let clear_len = output_capacity.min(AES_BLOCK_SIZE);
        unsafe {
            core::slice::from_raw_parts_mut(output, clear_len).zeroize();
        }
    }
}

/// Unwrap the NCA AES-CTR key slot using Atmosphere SPL GenerateAesKey.
///
/// The caller supplies the exact 0x100-byte encrypted NCA key area and the
/// 16-byte key-area access key parsed from prod.keys. Key bytes are never
/// returned in diagnostics or persisted. The output is cleared on failure.
///
/// # Safety
/// Non-null input pointers must reference the declared readable spans.
/// output must reference at least 16 writable bytes. Input and output ranges
/// must not overlap and must remain valid for this synchronous call.
#[no_mangle]
pub unsafe extern "C" fn peanuts_nca_aes_ctr_key_unwrap(
    encrypted_key_area: *const u8,
    encrypted_key_area_size: usize,
    key_area_access_key: *const u8,
    key_area_access_key_size: usize,
    output_key: *mut u8,
    output_capacity: usize,
) -> i32 {
    clear_nca_ctr_key_output(output_key, output_capacity);
    if encrypted_key_area.is_null()
        || key_area_access_key.is_null()
        || output_key.is_null()
        || output_capacity < AES_BLOCK_SIZE
        || encrypted_key_area_size != ENCRYPTED_KEY_AREA_SIZE
    {
        return NCA_CRYPTO_FFI_INVALID_ARGUMENT;
    }
    if key_area_access_key_size != AES_BLOCK_SIZE {
        return NCA_CRYPTO_FFI_INVALID_KEY_SIZE;
    }

    // SAFETY: validated by the caller contract and the exact-size checks.
    let encrypted = unsafe {
        core::slice::from_raw_parts(encrypted_key_area, ENCRYPTED_KEY_AREA_SIZE)
    };
    // SAFETY: validated by the caller contract and the exact-size check.
    let access_key = unsafe {
        core::slice::from_raw_parts(key_area_access_key, AES_BLOCK_SIZE)
    };

    match decrypt_aes_ctr_key(encrypted, access_key) {
        Ok(secret) => {
            // SAFETY: output_key is writable for at least 16 bytes.
            let output = unsafe {
                core::slice::from_raw_parts_mut(output_key, AES_BLOCK_SIZE)
            };
            output.copy_from_slice(secret.as_bytes());
            NCA_CRYPTO_FFI_OK
        }
        Err(NcaCryptoError::InvalidKeySize) => NCA_CRYPTO_FFI_INVALID_KEY_SIZE,
        Err(_) => NCA_CRYPTO_FFI_DECRYPTION_FAILED,
    }
}

/// Decrypt one bounded random-access range from an NCA AES-CTR section.
///
/// The counter is derived from the absolute NCA-entry offset, exactly as in
/// Atmosphere's AesCtrStorage. The input buffer is decrypted in place.
///
/// # Safety
/// bytes must reference byte_len writable bytes (or be null when byte_len is
/// zero); key must reference 16 readable bytes. The ranges must not overlap
/// and must remain valid for this synchronous call.
#[no_mangle]
pub unsafe extern "C" fn peanuts_nca_aes_ctr_decrypt_at_offset(
    bytes: *mut u8,
    byte_len: usize,
    key: *const u8,
    key_len: usize,
    upper_iv: u64,
    absolute_nca_offset: u64,
) -> i32 {
    if key.is_null() || (byte_len != 0 && bytes.is_null()) {
        return NCA_CRYPTO_FFI_INVALID_ARGUMENT;
    }
    if key_len != AES_BLOCK_SIZE {
        return NCA_CRYPTO_FFI_INVALID_KEY_SIZE;
    }
    if byte_len > MAX_NCA_CTR_FFI_READ_BYTES {
        return NCA_CRYPTO_FFI_READ_TOO_LARGE;
    }
    // SAFETY: key is required to reference exactly 16 readable bytes.
    let key_bytes = unsafe { core::slice::from_raw_parts(key, AES_BLOCK_SIZE) };
    // SAFETY: bytes is required to reference byte_len writable bytes.
    let output = if byte_len == 0 {
        &mut []
    } else {
        unsafe { core::slice::from_raw_parts_mut(bytes, byte_len) }
    };
    match decrypt_aes_ctr_at_offset(output, key_bytes, upper_iv, absolute_nca_offset) {
        Ok(()) => NCA_CRYPTO_FFI_OK,
        Err(NcaCryptoError::InvalidKeySize) => NCA_CRYPTO_FFI_INVALID_KEY_SIZE,
        Err(NcaCryptoError::OffsetOutOfRange) => NCA_CRYPTO_FFI_OFFSET_OUT_OF_RANGE,
        Err(_) => NCA_CRYPTO_FFI_DECRYPTION_FAILED,
    }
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

impl Drop for DecryptedNcaHeader {
    fn drop(&mut self) {
        self.plaintext.zeroize();
    }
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

/// Encrypt a synthetic NCA2 header for integration tests. This is test-only
/// fixture construction and does not add an encryption API to production.
#[cfg(test)]
pub(crate) fn encrypt_nca2_header_for_test(
    plaintext: &[u8; NCA_HEADER_REGION_SIZE],
    header_key: &[u8; NCA_HEADER_KEY_SIZE],
) -> [u8; NCA_HEADER_REGION_SIZE] {
    let key1: &[u8; AES_BLOCK_SIZE] = header_key[..AES_BLOCK_SIZE].try_into().unwrap();
    let key2: &[u8; AES_BLOCK_SIZE] = header_key[AES_BLOCK_SIZE..].try_into().unwrap();
    let key1_array = Array::from(*key1);
    let key2_array = Array::from(*key2);
    let data_cipher = Aes128::new(&key1_array);
    let tweak_cipher = Aes128::new(&key2_array);
    let mut encrypted = [0u8; NCA_HEADER_REGION_SIZE];

    for sector in 0..(NCA_HEADER_REGION_SIZE / NCA_HEADER_SECTOR_SIZE) {
        let offset = sector * NCA_HEADER_SECTOR_SIZE;
        let sector_number = if sector < 2 { sector as u64 } else { 0 };
        let mut iv = [0u8; AES_BLOCK_SIZE];
        iv[8..].copy_from_slice(&sector_number.to_be_bytes());
        let mut tweak_block = Array::from(iv);
        tweak_cipher.encrypt_block(&mut tweak_block);
        let mut tweak = [0u8; AES_BLOCK_SIZE];
        tweak.copy_from_slice(&tweak_block);

        for (plain, cipher_text) in plaintext[offset..offset + NCA_HEADER_SECTOR_SIZE]
            .chunks_exact(AES_BLOCK_SIZE)
            .zip(encrypted[offset..offset + NCA_HEADER_SECTOR_SIZE].chunks_exact_mut(AES_BLOCK_SIZE))
        {
            let mut block = Array::from([0u8; AES_BLOCK_SIZE]);
            for index in 0..AES_BLOCK_SIZE {
                block[index] = plain[index] ^ tweak[index];
            }
            data_cipher.encrypt_block(&mut block);
            for index in 0..AES_BLOCK_SIZE {
                cipher_text[index] = block[index] ^ tweak[index];
            }
            multiply_xts_tweak(&mut tweak);
            block.as_mut_slice().zeroize();
        }

        iv.zeroize();
        tweak.zeroize();
        tweak_block.as_mut_slice().zeroize();
    }
    encrypted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aes_key() -> [u8; AES_BLOCK_SIZE] {
        core::array::from_fn(|index| index as u8)
    }


    fn encrypt_xts_sector_for_test(
        plaintext: &[u8],
        ciphertext: &mut [u8],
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
        for (plain, cipher_text) in plaintext.chunks_exact(AES_BLOCK_SIZE)
            .zip(ciphertext.chunks_exact_mut(AES_BLOCK_SIZE))
        {
            let mut block = Array::from([0u8; AES_BLOCK_SIZE]);
            for index in 0..AES_BLOCK_SIZE {
                block[index] = plain[index] ^ tweak[index];
            }
            data_cipher.encrypt_block(&mut block);
            for index in 0..AES_BLOCK_SIZE {
                cipher_text[index] = block[index] ^ tweak[index];
            }
            multiply_xts_tweak(&mut tweak);
            block.as_mut_slice().zeroize();
        }
        iv.zeroize();
        tweak.zeroize();
        tweak_block.as_mut_slice().zeroize();
    }

    #[test]
    fn decrypts_nca2_header_using_repeated_zero_section_tweaks() {
        let mut plaintext = [0u8; NCA_HEADER_REGION_SIZE];
        plaintext[0x200..0x204].copy_from_slice(b"NCA2");
        plaintext[0x204] = 0;
        plaintext[0x205] = 0;
        plaintext[0x206] = 1;
        plaintext[0x207] = 0;
        plaintext[0x208..0x210].copy_from_slice(&0x4000u64.to_le_bytes());
        plaintext[0x210..0x218].copy_from_slice(&0x0102030405060708u64.to_le_bytes());
        plaintext[0x240..0x244].copy_from_slice(&6u32.to_le_bytes());
        plaintext[0x244..0x248].copy_from_slice(&16u32.to_le_bytes());
        plaintext[0x400..0x600].fill(0x5A);
        let section_hash = digest(&plaintext[0x400..0x600]);
        plaintext[0x280..0x2A0].copy_from_slice(&section_hash);

        let key = fixture_header_key();
        let key1: &[u8; 16] = key[..16].try_into().unwrap();
        let key2: &[u8; 16] = key[16..].try_into().unwrap();
        let key1_array = Array::from(*key1);
        let key2_array = Array::from(*key2);
        let data_cipher = Aes128::new(&key1_array);
        let tweak_cipher = Aes128::new(&key2_array);
        let mut encrypted = [0u8; NCA_HEADER_REGION_SIZE];

        for sector in 0..(NCA_HEADER_REGION_SIZE / NCA_HEADER_SECTOR_SIZE) {
            let offset = sector * NCA_HEADER_SECTOR_SIZE;
            let tweak_sector = if sector < 2 { sector as u64 } else { 0 };
            encrypt_xts_sector_for_test(
                &plaintext[offset..offset + NCA_HEADER_SECTOR_SIZE],
                &mut encrypted[offset..offset + NCA_HEADER_SECTOR_SIZE],
                &data_cipher,
                &tweak_cipher,
                tweak_sector,
            );
        }

        let result = decrypt_nca_header_region(&encrypted, &key, 0x4000).unwrap();
        assert_eq!(&result.plaintext, &plaintext);
        assert_eq!(result.metadata.format_version, 2);
        assert_eq!(result.metadata.program_id, 0x0102030405060708);
        assert_eq!(result.section_header_hashes_verified, 1);
    }

    fn decode_base64(input: &str) -> Vec<u8> {
        fn value(byte: u8) -> Option<u8> {
            match byte {
                b'A'..=b'Z' => Some(byte - b'A'),
                b'a'..=b'z' => Some(byte - b'a' + 26),
                b'0'..=b'9' => Some(byte - b'0' + 52),
                b'+' => Some(62),
                b'/' => Some(63),
                _ => None,
            }
        }
        let mut output = Vec::with_capacity(input.len() * 3 / 4);
        let mut accumulator = 0u32;
        let mut bits = 0u32;
        for byte in input.bytes() {
            if byte == b'=' || byte.is_ascii_whitespace() { continue; }
            let digit = value(byte).expect("valid base64 fixture");
            accumulator = (accumulator << 6) | u32::from(digit);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                output.push((accumulator >> bits) as u8);
                accumulator &= (1u32 << bits) - 1;
            }
        }
        output
    }

    const NCA3_ENCRYPTED_BASE64: &str = concat!(
        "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",
        "KH1TjnpJ1Xs8rE3l",
    );

    fn fixture_header_key() -> [u8; 32] {
        core::array::from_fn(|index| index as u8)
    }

    #[test]
    fn decrypts_captured_nca3_header_and_verifies_section_hashes() {
        let encrypted = decode_base64(NCA3_ENCRYPTED_BASE64);
        assert_eq!(encrypted.len(), NCA_HEADER_REGION_SIZE);
        let result = decrypt_nca_header_region(&encrypted, &fixture_header_key(), 0x40000).unwrap();
        let metadata = result.metadata;
        assert_eq!(metadata.format_version, 3);
        assert_eq!(metadata.distribution_type, 0);
        assert_eq!(metadata.content_type, 0);
        assert_eq!(metadata.key_generation, 2);
        assert_eq!(metadata.key_generation2, 3);
        assert_eq!(metadata.proper_key_generation, 3);
        assert_eq!(metadata.key_index, 0);
        assert_eq!(metadata.content_size, 0x40000);
        assert_eq!(metadata.program_id, 0x0100000000001000);
        assert_eq!(metadata.content_index, 7);
        assert_eq!(metadata.sdk_addon_version, 0x12345678);
        assert_eq!(metadata.section_count as usize, result.section_header_hashes_verified);
        for (index, byte) in metadata.rights_id.iter().enumerate() {
            assert_eq!(*byte, index as u8);
        }
        for section in 0..4 {
            let offset = SECTION_HEADER_OFFSET + section * SECTION_HEADER_SIZE;
            assert_eq!(result.plaintext[offset], 2);
            assert_eq!(result.plaintext[offset + 1], 0);
            assert_eq!(result.plaintext[offset + 2], 1);
            assert_eq!(result.plaintext[offset + 3], 2);
            assert_eq!(result.plaintext[offset + 4], 3);
            for i in 8..0x20 {
                assert_eq!(result.plaintext[offset + i], (section + 1) as u8);
            }
        }
    }

    #[test]
    fn wrong_xts_key_and_short_header_are_transactional() {
        let encrypted = decode_base64(NCA3_ENCRYPTED_BASE64);
        let mut key = fixture_header_key();
        key[0] ^= 0x80;
        assert_eq!(
            decrypt_nca_header_region(&encrypted, &key, 0x40000).err(),
            Some(NcaCryptoError::UnsupportedNcaVersion)
        );
        assert_eq!(
            decrypt_nca_header_region(&encrypted[..NCA_HEADER_REGION_SIZE - 1], &fixture_header_key(), 0x40000).err(),
            Some(NcaCryptoError::HeaderRegionTooSmall)
        );
        assert_eq!(
            decrypt_nca_header_region(&encrypted, &fixture_header_key(), 0xBFF).err(),
            Some(NcaCryptoError::EntryTooSmall)
        );
    }

    #[test]
    fn unwraps_aes_ctr_key_using_atmosphere_generate_aes_key_sequence() {
        // OpenSSL AES-128-ECB reference fixture. Atmosphere's SPL operation
        // first decrypts KeyGenerationSource under the key-area access key,
        // then decrypts the NCA AES-CTR slot under that derived AES key.
        const ACCESS_KEY: [u8; 16] = [
            0x00,0x01,0x02,0x03,0x04,0x05,0x06,0x07,
            0x08,0x09,0x0a,0x0b,0x0c,0x0d,0x0e,0x0f,
        ];
        const CIPHERTEXT: [u8; 16] = [
            0xf0,0x82,0x7b,0x20,0x5a,0xe9,0xcc,0xf0,
            0x1b,0x82,0xca,0xdd,0xf2,0x18,0x69,0x48,
        ];
        const EXPECTED: [u8; 16] = [
            0x00,0x11,0x22,0x33,0x44,0x55,0x66,0x77,
            0x88,0x99,0xaa,0xbb,0xcc,0xdd,0xee,0xff,
        ];
        let mut encrypted = [0u8; ENCRYPTED_KEY_AREA_SIZE];
        encrypted[AES_CTR_KEY_OFFSET..AES_CTR_KEY_OFFSET + AES_BLOCK_SIZE]
            .copy_from_slice(&CIPHERTEXT);
        let output = decrypt_aes_ctr_key(&encrypted, &ACCESS_KEY).unwrap();
        assert_eq!(output.as_bytes(), &EXPECTED);
        assert_eq!(
            decrypt_aes_ctr_key(&encrypted[..ENCRYPTED_KEY_AREA_SIZE - 1], &ACCESS_KEY)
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
    fn rustcrypto_ctr_matches_openssl_absolute_nca_offset_vector() {
        const KEY: [u8; 16] = [
            0x00,0x01,0x02,0x03,0x04,0x05,0x06,0x07,
            0x08,0x09,0x0a,0x0b,0x0c,0x0d,0x0e,0x0f,
        ];
        const UPPER_IV: u64 = 0x5566_7788_1122_3344;
        const ABSOLUTE_NCA_OFFSET: u64 = 0x0C00;
        const PLAINTEXT: [u8; 64] = [
            0x0b,0x30,0x55,0x7a,0x9f,0xc4,0xe9,0x0e,
            0x33,0x58,0x7d,0xa2,0xc7,0xec,0x11,0x36,
            0x5b,0x80,0xa5,0xca,0xef,0x14,0x39,0x5e,
            0x83,0xa8,0xcd,0xf2,0x17,0x3c,0x61,0x86,
            0xab,0xd0,0xf5,0x1a,0x3f,0x64,0x89,0xae,
            0xd3,0xf8,0x1d,0x42,0x67,0x8c,0xb1,0xd6,
            0xfb,0x20,0x45,0x6a,0x8f,0xb4,0xd9,0xfe,
            0x23,0x48,0x6d,0x92,0xb7,0xdc,0x01,0x26,
        ];
        const CIPHERTEXT: [u8; 64] = [
            0xbc,0xf3,0x81,0xd0,0xa6,0x78,0x2b,0xf4,
            0x37,0x2b,0x46,0x82,0x80,0xbf,0x75,0x24,
            0x36,0xb4,0x14,0x63,0x3e,0x48,0x27,0x93,
            0x30,0xf7,0x83,0xb4,0x18,0x10,0xdd,0x94,
            0x3b,0x28,0xb7,0x4c,0x3f,0x9e,0x5d,0x67,
            0x17,0x8b,0xbb,0x3d,0xa9,0xec,0x9e,0x7e,
            0xbb,0xec,0xbe,0xcf,0x10,0x1d,0xb5,0xdd,
            0x57,0x82,0x64,0x83,0xb2,0xac,0x04,0xd3,
        ];

        let mut whole = CIPHERTEXT;
        decrypt_aes_ctr_at_offset(
            &mut whole, &KEY, UPPER_IV, ABSOLUTE_NCA_OFFSET,
        ).unwrap();
        assert_eq!(whole, PLAINTEXT);

        let mut ffi_whole = CIPHERTEXT;
        // SAFETY: the FFI buffers are distinct, fixed-size local arrays which
        // remain valid and writable for this synchronous call.
        let ffi_status = unsafe {
            peanuts_nca_aes_ctr_decrypt_at_offset(
                ffi_whole.as_mut_ptr(),
                ffi_whole.len(),
                KEY.as_ptr(),
                KEY.len(),
                UPPER_IV,
                ABSOLUTE_NCA_OFFSET,
            )
        };
        assert_eq!(ffi_status, NCA_CRYPTO_FFI_OK);
        assert_eq!(ffi_whole, PLAINTEXT);

        let mut partial = CIPHERTEXT[7..31].to_vec();
        decrypt_aes_ctr_at_offset(
            &mut partial, &KEY, UPPER_IV, ABSOLUTE_NCA_OFFSET + 7,
        ).unwrap();
        assert_eq!(partial, PLAINTEXT[7..31]);
    }

    #[test]
    fn rust_nca_crypto_ffi_unwraps_and_clears_failed_output() {
        const ACCESS_KEY: [u8; 16] = [
            0x00,0x01,0x02,0x03,0x04,0x05,0x06,0x07,
            0x08,0x09,0x0a,0x0b,0x0c,0x0d,0x0e,0x0f,
        ];
        const CIPHERTEXT: [u8; 16] = [
            0xf0,0x82,0x7b,0x20,0x5a,0xe9,0xcc,0xf0,
            0x1b,0x82,0xca,0xdd,0xf2,0x18,0x69,0x48,
        ];
        const EXPECTED: [u8; 16] = [
            0x00,0x11,0x22,0x33,0x44,0x55,0x66,0x77,
            0x88,0x99,0xaa,0xbb,0xcc,0xdd,0xee,0xff,
        ];
        let mut encrypted_area = [0u8; ENCRYPTED_KEY_AREA_SIZE];
        encrypted_area[AES_CTR_KEY_OFFSET..AES_CTR_KEY_OFFSET + AES_BLOCK_SIZE]
            .copy_from_slice(&CIPHERTEXT);
        let mut output = [0xa5u8; AES_BLOCK_SIZE];
        // SAFETY: all slices remain valid and non-overlapping for this call.
        let status = unsafe {
            peanuts_nca_aes_ctr_key_unwrap(
                encrypted_area.as_ptr(), encrypted_area.len(),
                ACCESS_KEY.as_ptr(), ACCESS_KEY.len(),
                output.as_mut_ptr(), output.len(),
            )
        };
        assert_eq!(status, NCA_CRYPTO_FFI_OK);
        assert_eq!(output, EXPECTED);

        output.fill(0xa5);
        // SAFETY: pointers and capacities satisfy the FFI contract.
        let status = unsafe {
            peanuts_nca_aes_ctr_key_unwrap(
                encrypted_area.as_ptr(), encrypted_area.len(),
                ACCESS_KEY.as_ptr(), ACCESS_KEY.len() - 1,
                output.as_mut_ptr(), output.len(),
            )
        };
        assert_eq!(status, NCA_CRYPTO_FFI_INVALID_KEY_SIZE);
        assert_eq!(output, [0; AES_BLOCK_SIZE]);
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
