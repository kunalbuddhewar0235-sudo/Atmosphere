//! Small, allocation-free SHA-1 implementation for legacy Switch ES signatures.
//! SHA-1 is used only to validate legacy file-format signatures; it is not
//! used for new security protocols or content hashing.

const BLOCK_SIZE: usize = 64;

fn compress(state: &mut [u32; 5], block: &[u8; BLOCK_SIZE]) {
    let mut words = [0u32; 80];
    for index in 0..16 {
        let offset = index * 4;
        words[index] = u32::from_be_bytes([
            block[offset],
            block[offset + 1],
            block[offset + 2],
            block[offset + 3],
        ]);
    }
    for index in 16..80 {
        words[index] = (words[index - 3]
            ^ words[index - 8]
            ^ words[index - 14]
            ^ words[index - 16])
            .rotate_left(1);
    }

    let [mut a, mut b, mut c, mut d, mut e] = *state;
    for (index, word) in words.iter().copied().enumerate() {
        let (function, constant) = match index {
            0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
            20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
            _ => (b ^ c ^ d, 0xca62_c1d6),
        };
        let next = a
            .rotate_left(5)
            .wrapping_add(function)
            .wrapping_add(e)
            .wrapping_add(constant)
            .wrapping_add(word);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = next;
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
}

/// Hash a byte slice using SHA-1.
pub fn digest(bytes: &[u8]) -> [u8; 20] {
    let mut state = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];

    let mut chunks = bytes.chunks_exact(BLOCK_SIZE);
    for chunk in &mut chunks {
        let block: &[u8; BLOCK_SIZE] = chunk.try_into().expect("exact SHA-1 block");
        compress(&mut state, block);
    }

    let remainder = chunks.remainder();
    let bit_length = (bytes.len() as u64).wrapping_mul(8);
    let mut final_blocks = [[0u8; BLOCK_SIZE]; 2];
    final_blocks[0][..remainder.len()].copy_from_slice(remainder);
    final_blocks[0][remainder.len()] = 0x80;

    let final_count = if remainder.len() + 1 + 8 <= BLOCK_SIZE {
        final_blocks[0][BLOCK_SIZE - 8..].copy_from_slice(&bit_length.to_be_bytes());
        1
    } else {
        final_blocks[1][BLOCK_SIZE - 8..].copy_from_slice(&bit_length.to_be_bytes());
        2
    };

    for block in final_blocks.iter().take(final_count) {
        compress(&mut state, block);
    }

    let mut output = [0u8; 20];
    for (index, word) in state.iter().enumerate() {
        output[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_matches_empty_and_abc_known_answers() {
        assert_eq!(
            digest(b""),
            [
                0xda, 0x39, 0xa3, 0xee, 0x5e, 0x6b, 0x4b, 0x0d, 0x32, 0x55,
                0xbf, 0xef, 0x95, 0x60, 0x18, 0x90, 0xaf, 0xd8, 0x07, 0x09,
            ]
        );
        assert_eq!(
            digest(b"abc"),
            [
                0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e,
                0x25, 0x71, 0x78, 0x50, 0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d,
            ]
        );
    }

    #[test]
    fn sha1_handles_padding_boundaries_and_multiple_blocks() {
        let cases: &[(usize, [u8; 20])] = &[
            (55, [0xc1, 0xc8, 0xbb, 0xdc, 0x22, 0x79, 0x6e, 0x28, 0xc0, 0xe1, 0x51, 0x63, 0xd2, 0x08, 0x99, 0xb6, 0x56, 0x21, 0xd6, 0x5a]),
            (56, [0xc2, 0xdb, 0x33, 0x0f, 0x60, 0x83, 0x85, 0x4c, 0x99, 0xd4, 0xb5, 0xbf, 0xb6, 0xe8, 0xf2, 0x9f, 0x20, 0x1b, 0xe6, 0x99]),
            (64, [0x00, 0x98, 0xba, 0x82, 0x4b, 0x5c, 0x16, 0x42, 0x7b, 0xd7, 0xa1, 0x12, 0x2a, 0x5a, 0x44, 0x2a, 0x25, 0xec, 0x64, 0x4d]),
            (1000, [0x29, 0x1e, 0x9a, 0x6c, 0x66, 0x99, 0x49, 0x49, 0xb5, 0x7b, 0xa5, 0xe6, 0x50, 0x36, 0x1e, 0x98, 0xfc, 0x36, 0xb1, 0xba]),
        ];
        for (length, expected) in cases {
            let input = vec![b'a'; *length];
            assert_eq!(&digest(&input), expected);
        }
    }
}
