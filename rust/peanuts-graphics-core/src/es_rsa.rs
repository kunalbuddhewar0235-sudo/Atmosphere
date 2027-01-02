//! Pure Rust RSA PKCS#1 v1.5 verification for legacy Nintendo ES signatures.
//!
//! Supports 2048- and 4096-bit moduli with public exponent 65537 and SHA-1 or
//! SHA-256 DigestInfo encodings. Callers must authenticate the modulus through
//! an independently validated certificate chain; this module does not choose
//! or embed a trust anchor.

const RSA2048_BYTES: usize = 256;
const RSA4096_BYTES: usize = 512;

const SHA1_DIGEST_INFO_PREFIX: &[u8] = &[
    0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e,
    0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14,
];

const SHA256_DIGEST_INFO_PREFIX: &[u8] = &[
    0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86,
    0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05,
    0x00, 0x04, 0x20,
];

const MAXIMUM_RSA_LIMBS: usize = RSA4096_BYTES / 8;
type U4096 = [u64; MAXIMUM_RSA_LIMBS];

fn compare_limbs(lhs: &U4096, rhs: &U4096, active_limbs: usize) -> core::cmp::Ordering {
    for index in (0..active_limbs).rev() {
        match lhs[index].cmp(&rhs[index]) {
            core::cmp::Ordering::Equal => {}
            ordering => return ordering,
        }
    }
    core::cmp::Ordering::Equal
}

fn big_endian_to_limbs(bytes: &[u8]) -> Option<(U4096, usize)> {
    if bytes.len() != RSA2048_BYTES && bytes.len() != RSA4096_BYTES {
        return None;
    }
    let active_limbs = bytes.len() / 8;
    let mut result = [0u64; MAXIMUM_RSA_LIMBS];
    for index in 0..bytes.len() {
        let reverse_index = bytes.len() - 1 - index;
        result[index / 8] |= u64::from(bytes[reverse_index]) << ((index % 8) * 8);
    }
    Some((result, active_limbs))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RsaPublicOperationError {
    UnsupportedModulusLength,
    SignatureLengthMismatch,
    ModulusNotFullWidth,
    ModulusNotOdd,
    SignatureOutOfRange,
    OutputBufferAllocationFailed,
}

fn limbs_to_big_endian(
    value: &U4096,
    output_size: usize,
) -> Result<Vec<u8>, RsaPublicOperationError> {
    if output_size != RSA2048_BYTES && output_size != RSA4096_BYTES {
        return Err(RsaPublicOperationError::UnsupportedModulusLength);
    }
    let active_limbs = output_size / 8;
    let mut result = Vec::new();
    result
        .try_reserve_exact(output_size)
        .map_err(|_| RsaPublicOperationError::OutputBufferAllocationFailed)?;
    result.resize(output_size, 0);
    for index in 0..output_size {
        let limb_index = index / 8;
        let shift = (index % 8) * 8;
        if limb_index >= active_limbs {
            return Err(RsaPublicOperationError::UnsupportedModulusLength);
        }
        result[output_size - 1 - index] = (value[limb_index] >> shift) as u8;
    }
    Ok(result)
}

/// Subtract rhs from lhs. The caller must establish lhs >= rhs.
fn subtract_limbs(lhs: &U4096, rhs: &U4096, active_limbs: usize) -> U4096 {
    debug_assert!(compare_limbs(lhs, rhs, active_limbs) != core::cmp::Ordering::Less);
    let mut result = [0u64; MAXIMUM_RSA_LIMBS];
    let mut borrow = false;
    for index in 0..active_limbs {
        let (first, first_borrow) = lhs[index].overflowing_sub(rhs[index]);
        let (second, second_borrow) = first.overflowing_sub(u64::from(borrow));
        result[index] = second;
        borrow = first_borrow || second_borrow;
    }
    debug_assert!(!borrow);
    result
}

/// Add two limbs values. Used only after proving their sum is below modulus.
fn add_without_overflow(lhs: &U4096, rhs: &U4096, active_limbs: usize) -> U4096 {
    let mut result = [0u64; MAXIMUM_RSA_LIMBS];
    let mut carry = false;
    for index in 0..active_limbs {
        let (first, first_carry) = lhs[index].overflowing_add(rhs[index]);
        let (second, second_carry) = first.overflowing_add(u64::from(carry));
        result[index] = second;
        carry = first_carry || second_carry;
    }
    debug_assert!(!carry);
    result
}

/// Add lhs and rhs modulo modulus. Preconditions: lhs,rhs < modulus and
/// modulus has its top bit set, so the selected branch never overflows.
fn add_mod(lhs: &U4096, rhs: &U4096, modulus: &U4096, active_limbs: usize) -> U4096 {
    let modulus_minus_rhs = subtract_limbs(modulus, rhs, active_limbs);
    if compare_limbs(lhs, &modulus_minus_rhs, active_limbs) != core::cmp::Ordering::Less {
        subtract_limbs(lhs, &modulus_minus_rhs, active_limbs)
    } else {
        add_without_overflow(lhs, rhs, active_limbs)
    }
}

/// Multiply modulo n using bounded double-and-add over fixed-size stack limbs.
/// No heap allocations occur in the modular multiplication loop.
fn multiply_mod(
    lhs: &U4096,
    rhs: &U4096,
    modulus: &U4096,
    active_limbs: usize,
) -> U4096 {
    let mut result = [0u64; MAXIMUM_RSA_LIMBS];
    let mut addend = *lhs;
    for bit in 0..(active_limbs * 64) {
        if ((rhs[bit / 64] >> (bit % 64)) & 1) != 0 {
            result = add_mod(&result, &addend, modulus, active_limbs);
        }
        if bit + 1 < active_limbs * 64 {
            addend = add_mod(&addend, &addend, modulus, active_limbs);
        }
    }
    result
}

/// RSA public operation with the Switch ES certificate exponent 65537.
fn rsa_public_operation_65537(
    signature: &[u8],
    modulus: &[u8],
) -> Result<Vec<u8>, RsaPublicOperationError> {
    if modulus.len() != RSA2048_BYTES && modulus.len() != RSA4096_BYTES {
        return Err(RsaPublicOperationError::UnsupportedModulusLength);
    }
    if signature.len() != modulus.len() {
        return Err(RsaPublicOperationError::SignatureLengthMismatch);
    }
    if modulus[0] & 0x80 == 0 {
        return Err(RsaPublicOperationError::ModulusNotFullWidth);
    }
    if modulus[modulus.len() - 1] & 1 == 0 {
        return Err(RsaPublicOperationError::ModulusNotOdd);
    }

    let (n, active_limbs) = big_endian_to_limbs(modulus)
        .ok_or(RsaPublicOperationError::UnsupportedModulusLength)?;
    let (s, signature_limbs) = big_endian_to_limbs(signature)
        .ok_or(RsaPublicOperationError::SignatureLengthMismatch)?;
    if active_limbs != signature_limbs {
        return Err(RsaPublicOperationError::SignatureLengthMismatch);
    }
    if compare_limbs(&s, &n, active_limbs) != core::cmp::Ordering::Less {
        return Err(RsaPublicOperationError::SignatureOutOfRange);
    }

    // 65537 = 2^16 + 1.
    let mut result = s;
    for _ in 0..16 {
        result = multiply_mod(&result, &result, &n, active_limbs);
    }
    result = multiply_mod(&result, &s, &n, active_limbs);
    limbs_to_big_endian(&result, modulus.len())
}

fn constant_time_equal(lhs: &[u8], rhs: &[u8]) -> bool {
    if lhs.len() != rhs.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in lhs.iter().zip(rhs.iter()) {
        difference |= *left ^ *right;
    }
    difference == 0
}

fn verify_pkcs1_v1_5_detailed(
    signature: &[u8],
    modulus: &[u8],
    digest_info_prefix: &[u8],
    digest: &[u8],
) -> Result<(), RsaVerificationError> {
    let encoded = rsa_public_operation_65537(signature, modulus)
        .map_err(RsaVerificationError::PublicOperationFailed)?;
    if encoded.len() < 11 || encoded[0] != 0 || encoded[1] != 1 {
        return Err(RsaVerificationError::InvalidPkcs1Padding);
    }

    let mut separator = 2usize;
    while separator < encoded.len() && encoded[separator] == 0xff {
        separator += 1;
    }
    // EMSA-PKCS1-v1_5 requires at least eight 0xff padding octets.
    if separator < 10
        || separator >= encoded.len()
        || encoded[separator] != 0
    {
        return Err(RsaVerificationError::InvalidPkcs1Padding);
    }

    let payload = &encoded[separator + 1..];
    let expected_payload_len = digest_info_prefix.len() + digest.len();
    if payload.len() != expected_payload_len {
        return Err(RsaVerificationError::DigestInfoLengthMismatch);
    }
    if !constant_time_equal(&payload[..digest_info_prefix.len()], digest_info_prefix) {
        return Err(RsaVerificationError::DigestInfoPrefixMismatch);
    }
    if !constant_time_equal(&payload[digest_info_prefix.len()..], digest) {
        return Err(RsaVerificationError::DigestMismatch);
    }

    Ok(())
}

/// Detailed failure stage for RSA PKCS#1 v1.5 verification.
///
/// These values describe verification outcomes only. They never contain
/// signatures, modulus bytes, digests, or other key material.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RsaVerificationError {
    PublicOperationFailed(RsaPublicOperationError),
    InvalidPkcs1Padding,
    DigestInfoLengthMismatch,
    DigestInfoPrefixMismatch,
    DigestMismatch,
}

/// Verify RSA-2048 or RSA-4096 PKCS#1 v1.5 with SHA-1 and exponent 65537,
/// returning a non-secret failure category for diagnostics.
pub fn verify_rsa_pkcs1_sha1_detailed(
    signature: &[u8],
    modulus: &[u8],
    message: &[u8],
) -> Result<(), RsaVerificationError> {
    let digest = crate::sha1::digest(message);
    verify_pkcs1_v1_5_detailed(signature, modulus, SHA1_DIGEST_INFO_PREFIX, &digest)
}

/// Verify RSA-2048 or RSA-4096 PKCS#1 v1.5 with SHA-256 and exponent 65537,
/// returning a non-secret failure category for diagnostics.
pub fn verify_rsa_pkcs1_sha256_detailed(
    signature: &[u8],
    modulus: &[u8],
    message: &[u8],
) -> Result<(), RsaVerificationError> {
    let digest = crate::sha256::digest(message);
    verify_pkcs1_v1_5_detailed(signature, modulus, SHA256_DIGEST_INFO_PREFIX, &digest)
}

/// Compatibility wrapper for callers that only need a boolean result.
pub fn verify_rsa_pkcs1_sha1(signature: &[u8], modulus: &[u8], message: &[u8]) -> bool {
    verify_rsa_pkcs1_sha1_detailed(signature, modulus, message).is_ok()
}

/// Compatibility wrapper for callers that only need a boolean result.
pub fn verify_rsa_pkcs1_sha256(signature: &[u8], modulus: &[u8], message: &[u8]) -> bool {
    verify_rsa_pkcs1_sha256_detailed(signature, modulus, message).is_ok()
}

pub fn abi_self_check() -> bool {
    SHA1_DIGEST_INFO_PREFIX.len() == 15
        && SHA256_DIGEST_INFO_PREFIX.len() == 19
        && RSA2048_BYTES == 256
        && RSA4096_BYTES == 512
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESSAGE: &[u8] = b"peanuts-ticket-pki-rsa-pkcs1-regression";

    fn decode_hex(value: &str) -> Vec<u8> {
        fn nibble(byte: u8) -> u8 {
            match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => panic!("invalid test hex"),
            }
        }
        assert_eq!(value.len() % 2, 0);
        value
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| (nibble(pair[0]) << 4) | nibble(pair[1]))
            .collect()
    }

    const RSA2048_MODULUS: &str = "ef7244872b96a11c9cf63b0de53c2b0e4db0caf639f791d2a04c9e541db6e5e7d0dfc48660bf2d723ee95706388f4848e80e99b6dd310dce58f1f05d2a171726366306d0913df757770cc83a71634241a25e6395fb344b3661ffb6ea3aec4e8ffe9bab263e35bc7ae9e3b6b3e9783907a186868366e15f07114a4ad2a13b7200185a34703610f2658086724f3705d5e130d616e2120ae91b60481c09399c0b0e1de0eb4faf32915b2371eadeece42c7149b416426551e4ae3708fb813752e39cb07a59c9856ae1099ee48d0d3bab89236e18d321ef6a92cfbcf09e7dd7ef6be48ca89f0bd7c4844f489d7121ab378f478167aa66c7f0ebc681dfbf591f598d89";
    const RSA2048_SHA1_SIGNATURE: &str = "48eb979c412e5ecec25ac802b9c1eab466d0952d32d7c5b748b190e665fd3704d57dd6ed1f82f7d9e7c24ee47e8390c7d090451f45e1b6d2194fe527906ccca3997a2ca3f83ce266675700c8736783f2b9f14d0a685060c1ec5446cd6819e7a6b4d78c83a89bc3b1a981120c5f6abaa35390bf72bcf057382f5b22c2e80ec451b0658ef0986b6a5760a6688a7c13cc552aaaba566ea96c5019b0f76e1eb2b3f22cb59678671e4635220e3ef65c22e8956042fccb3c7a7002a51669bc947c4820bc108abc4d707cf129e80704a616255dd5fc3c78e42431e4a15516cc9e542d0271392bc875d2e8055d4d3d5389db20b04187b73c70287358fe8fce38d682923a";
    const RSA2048_SHA256_SIGNATURE: &str = "b3972ea0247a3d71e31aa7f6e7d32c9848efd4529b65af22935ec1685661808b4632051552229c141febca8cc8aad663ad8893998818e398d4857ab6c568bc29e2b11f421ba72627e1c1f4b7f42885cfaf51ea5955420d32467b79a7c1d83a35686a44f993f453f4435ab190c1459ba302e2806d25eac44ab5a389b7fba54038e2e57d6ae305c9e0af49ed9cb174aa39423a5a0af76023a895712feba7c6c4112ea8a06b97d14126ef6064b7d2381c50e241de1302a3057c43b53b33619e5376a11f0b5fcf936657cf5940b7dd37a2458184ba3da9e7a515798f828c4016b5386821749192204340d96309451cb836b52c251d653ea7f83ba8d177a81fc69bb4";

    const RSA4096_MODULUS: &str = "8d237dba1b2473f5d002ab20d8305e9f05dc97b8d5b32d41072cc3b4f90bebaee444e1c0e1b1e0adb78613ed37a469c8e6ff7277d2af67d7b9e8c223a24310b75731d645ca707ec2cad8fe882af36306dcf5960e5cb90db869d0d59aea52742ba233e03b461b05d1fbcc6428d69a019d81344b50ed25f8a5925da416a6d3d0596ea9e6474f1e5686d3b9dce0de8d458dc8023fab8cbb8fc615c522005bb3ef57c4a3fa28f039bd0caf66895ef0bd591c1d520bce9c1a08f7cce2b41af55be12ba31b721c538af1a32222cc5fdf9cc89aa6e267a35b6395791bd8fdd552d5ea9443cf06d9c59b6feebf406eaf25e1ee4ec4914f4d223c12aee68bdeba99ee8ddc163ac72d463eba5cf7cad97a309d420612ec138262256db80f100b1c17e70770a79ea1e4787ef09e87ed300ec62eb0e701446e096a3ccbb1cd2df24e76ed57ab49d34346d90a7d5802e3980034a270b0c14262d10a40d800f2f4775c23b7a3ef504dbd78fe2d38cbe0c9f21afc369cbc31a0369115b3738edc132f25f774531e12797f6a5bd93c0eb6b8c6186f19ded1abe0ae4be3dffc2b4e74ab03b57aa4fef29d9fb8f3c79c8ecf3d153155ef6ac7ccb4ec4010c87f7433a48d409f88a7316e1dd256eb707e155ae35fb7e17da3795c2e49d2e7e406511d49336a208b75a043717545c84df0db291cd2bb0bd929f3e8a19c0efe12510cbe94a07b854b7317";
    const RSA4096_SHA1_SIGNATURE: &str = "348528cfcef9ef35eca02e27997c5587ba78a7add47bb70d6ec772266bebfe0d1556a70f5529fb57c9b51a7aef64c510bc996b614a9ffcaab8b025bc272b894f841c6ff51ba611ecb26b38d4751f2a8131f5a009acadb7600887128fc09c534f7876948229402dc10d3161de32a57dadc356ced1be4a3c4e9ac6d658e3b274e164ed3736d99907c14b3f1d81c6192e8a0f1727c7084e96309f01f3853952bac3a47b957bb4671272ba5131326211ca9ad1b84055a1cbcf9f22c0d56d9828ebf593b864315e8a91557062ae89ae104ef5fafe60ba50d5165fdfa2d2d74ce07631de7b4163e895cddc842cf64a184824cb664f89437b65a2d9870c165dbeb0e5e45837bcd41a2722f384e01b31ebd7459d7529d55749579f5aab022c53da68aba7a052de410d180c174b12e049b85a9a4dfc6067032eea8e625c0a8bbbd3586423d21a6e5370afdb994249356b422fe21706aaaa1177b6a1cb9c8f3d3a47d6043f9bebf0d38c4e91eb7a94e897e1fe098ad6a41c47757f262d546e159176a6aba8b154c851f3dee10d536d0d95ecb00dc6d76ab8930b26e602d45504b07f54a49df48e8631aa9c93af3dd04e72b080ee209a347e699e6571ba8c6537e8d995a99ccfdfba16dd1bb39747e0147864056ce6e0d976b0aacd585b62e2ae22617cf42b10b7fd241eb0ed9c4b1532b878565aa11d2917f961ab7b7b96352008dcdc5a96";
    const RSA4096_SHA256_SIGNATURE: &str = "26758dddaac2ff1a3b0be1b32c7bef31347bf4fc43b53743d86d1208e729fafe4e55ea2ed5501df4c40b6b2e61ab022c8b5d6271f2c4cb4cebe5a420a8451420f7de6a7218d7db7aed0d0e38123839c9b6562d3fa32651a40d7df38a7136a165fe81e8e1c96552a826c80fd1c27be5cad004e51da55d1968a8acaa2196960db5dc61a85687f608dac5c520c9bb7ebae109408bf43b28ec049cccfa032e9c9f3fb26c6123586bf1fc72c78f9b202a8fb886e6cd51714ee7cc8c5a01fca4b5c6ba5666a1318b2aa118e7fd8bb0528368023de0fe7e062f7a28d594b1b2362a1c3e706dce42718b5b0926e9c0195b148fb68e632f25fe9530bc1eee885069ef4dd035fe775aa45e988ac0841f8df93c5d3aa4022604c02eac36528248eb1ec3f87d23250b0f8d69afbd76d3a904ccc38097a8ee3c15fdc35c379c98d7d3912414d96fca2783fe4b4449b0524ce3a79bd52c514ee90f0a7fd3bab0fe8d94224021dc17780252d2665fd9b940ace11cae5b535f92fb1734f95ee4c435e2398daf4b51c830cc9a73623056e5b6991f941a7c852e06a5c32fa9f9008e980e1d9446d6ab7ad1c00b66d1eb660338a494f56dce723e87fa581de00c9022f1234f5fedaa44e6c640d1c32d6b3966cbe22860786430c5f818c583e1ee05ae70dc86cb97950edce7220ebae1d4600311bfe301269f94033426423e9184969d1aa247c5001057";

    #[test]
    fn verifies_rsa2048_pkcs1_sha1_and_sha256_known_answers() {
        let modulus = decode_hex(RSA2048_MODULUS);
        let sha1_signature = decode_hex(RSA2048_SHA1_SIGNATURE);
        let sha256_signature = decode_hex(RSA2048_SHA256_SIGNATURE);
        assert_eq!(modulus.len(), RSA2048_BYTES);
        assert!(verify_rsa_pkcs1_sha1(&sha1_signature, &modulus, MESSAGE));
        assert!(verify_rsa_pkcs1_sha256(&sha256_signature, &modulus, MESSAGE));
        assert!(!verify_rsa_pkcs1_sha1(&sha1_signature, &modulus, b"tampered"));
        assert!(!verify_rsa_pkcs1_sha256(&sha256_signature, &modulus, b"tampered"));
    }

    #[test]
    fn verifies_rsa4096_pkcs1_sha1_and_sha256_known_answers() {
        let modulus = decode_hex(RSA4096_MODULUS);
        let sha1_signature = decode_hex(RSA4096_SHA1_SIGNATURE);
        let sha256_signature = decode_hex(RSA4096_SHA256_SIGNATURE);
        assert_eq!(modulus.len(), RSA4096_BYTES);
        assert!(verify_rsa_pkcs1_sha1(&sha1_signature, &modulus, MESSAGE));
        assert!(verify_rsa_pkcs1_sha256(&sha256_signature, &modulus, MESSAGE));
    }

    #[test]
    fn rejects_invalid_rsa_dimensions_and_malformed_signatures() {
        let modulus = decode_hex(RSA2048_MODULUS);
        let signature = decode_hex(RSA2048_SHA1_SIGNATURE);
        assert!(!verify_rsa_pkcs1_sha1(&signature[..signature.len() - 1], &modulus, MESSAGE));
        assert!(!verify_rsa_pkcs1_sha1(&signature, &modulus[..modulus.len() - 1], MESSAGE));
        assert!(!verify_rsa_pkcs1_sha1(&[0xff; 256], &modulus, MESSAGE));

        let mut malformed = signature;
        malformed[0] ^= 0x80;
        assert!(!verify_rsa_pkcs1_sha1(&malformed, &modulus, MESSAGE));
    }

    #[test]
    fn reports_the_legacy_signature_verifier_contract() {
        assert!(abi_self_check());
    }
    #[test]
    fn detailed_verifier_classifies_public_operation_padding_and_digest_failures() {
        let modulus = decode_hex(RSA2048_MODULUS);
        let signature = decode_hex(RSA2048_SHA256_SIGNATURE);

        assert_eq!(
            verify_rsa_pkcs1_sha256_detailed(&signature, &modulus, MESSAGE),
            Ok(())
        );
        assert_eq!(
            verify_rsa_pkcs1_sha256_detailed(&signature, &modulus, b"different message"),
            Err(RsaVerificationError::DigestMismatch)
        );
        assert_eq!(
            verify_rsa_pkcs1_sha256_detailed(&[0u8; RSA2048_BYTES], &modulus, MESSAGE),
            Err(RsaVerificationError::InvalidPkcs1Padding)
        );
        assert_eq!(
            verify_rsa_pkcs1_sha256_detailed(&[0u8; RSA2048_BYTES - 1], &modulus, MESSAGE),
            Err(RsaVerificationError::PublicOperationFailed(
                RsaPublicOperationError::SignatureLengthMismatch
            ))
        );
    }


    #[test]
    fn detailed_verifier_distinguishes_signature_range_and_modulus_failures() {
        let modulus = decode_hex(RSA2048_MODULUS);
        let out_of_range_signature = vec![0xff; RSA2048_BYTES];
        assert_eq!(
            verify_rsa_pkcs1_sha256_detailed(
                &out_of_range_signature,
                &modulus,
                MESSAGE,
            ),
            Err(RsaVerificationError::PublicOperationFailed(
                RsaPublicOperationError::SignatureOutOfRange,
            )),
        );

        let valid_signature = decode_hex(RSA2048_SHA256_SIGNATURE);
        let mut even_modulus = modulus.clone();
        *even_modulus.last_mut().unwrap() &= !1;
        assert_eq!(
            verify_rsa_pkcs1_sha256_detailed(&valid_signature, &even_modulus, MESSAGE),
            Err(RsaVerificationError::PublicOperationFailed(
                RsaPublicOperationError::ModulusNotOdd,
            )),
        );
        assert_eq!(
            verify_rsa_pkcs1_sha256_detailed(&valid_signature, &modulus[..modulus.len() - 1], MESSAGE),
            Err(RsaVerificationError::PublicOperationFailed(
                RsaPublicOperationError::UnsupportedModulusLength,
            )),
        );
    }

}
