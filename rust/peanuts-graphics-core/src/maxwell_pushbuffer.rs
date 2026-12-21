//! Bounded Maxwell FIFO_DMA pushbuffer packet decoding.
//!
//! This decodes the host-side command packet envelope (INC/NON_INC/IMMD/ONE_INC).
//! It does not decode Maxwell shader ISA instructions or interpret GPU methods.

pub const MAX_PUSHBUFFER_WORDS: usize = 1_048_576;

pub const PACKET_INCREMENTING: u32 = 1;
pub const PACKET_NON_INCREMENTING: u32 = 3;
pub const PACKET_IMMEDIATE: u32 = 4;
pub const PACKET_INCREMENT_ONCE: u32 = 5;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellMethodWrite {
    pub subchannel: u8,
    pub method: u16,
    pub value: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum DecodeError {
    NullInput = -1,
    InputLimitExceeded = -2,
    WriteLimitExceeded = -3,
    ZeroPayloadCount = -4,
    UnsupportedHeaderOpcode = -5,
    TruncatedPayload = -6,
    MethodAddressOverflow = -7,
    OutputBufferTooSmall = -8,
    InvalidOutput = -9,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodeFailure {
    pub error: DecodeError,
    /// Number of complete packet headers encountered, including the failing one.
    pub packets: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecodeReport {
    pub packets: usize,
    pub writes: usize,
}

fn walk(
    words: &[u32],
    max_writes: usize,
    mut emit: impl FnMut(MaxwellMethodWrite),
) -> Result<DecodeReport, DecodeFailure> {
    let mut cursor = 0usize;
    let mut packets = 0usize;
    let mut writes = 0usize;

    while cursor < words.len() {
        let header = words[cursor];
        cursor += 1;

        let opcode = header >> 29;
        let subchannel = ((header >> 13) & 0x7) as u8;
        let count = (header >> 16) & 0x1fff;
        let method = (header & 0x1fff) << 2;
        packets += 1;

        if opcode == PACKET_IMMEDIATE {
            if writes >= max_writes {
                return Err(DecodeFailure { error: DecodeError::WriteLimitExceeded, packets });
            }
            emit(MaxwellMethodWrite {
                subchannel,
                method: method as u16,
                value: count,
            });
            writes += 1;
            continue;
        }

        if opcode != PACKET_INCREMENTING
            && opcode != PACKET_NON_INCREMENTING
            && opcode != PACKET_INCREMENT_ONCE
        {
            return Err(DecodeFailure {
                error: DecodeError::UnsupportedHeaderOpcode,
                packets,
            });
        }

        if count == 0 {
            return Err(DecodeFailure { error: DecodeError::ZeroPayloadCount, packets });
        }
        let payload_count = count as usize;
        if payload_count > words.len() - cursor {
            return Err(DecodeFailure { error: DecodeError::TruncatedPayload, packets });
        }
        if writes > max_writes || payload_count > max_writes - writes {
            return Err(DecodeFailure { error: DecodeError::WriteLimitExceeded, packets });
        }

        for index in 0..payload_count {
            let method_address = match opcode {
                PACKET_INCREMENTING => method + (index as u32 * 4),
                PACKET_INCREMENT_ONCE if index != 0 => method + 4,
                _ => method,
            };
            if method_address > 0x7fff || method_address & 3 != 0 {
                return Err(DecodeFailure {
                    error: DecodeError::MethodAddressOverflow,
                    packets,
                });
            }
            emit(MaxwellMethodWrite {
                subchannel,
                method: method_address as u16,
                value: words[cursor + index],
            });
            writes += 1;
        }
        cursor += payload_count;
    }

    Ok(DecodeReport { packets, writes })
}

/// Decode into caller-owned storage without allocating.
///
/// A validation/counting pass runs first, so malformed trailing input and
/// undersized output buffers never expose a valid-looking partial prefix.
pub fn decode_pushbuffer_into(
    words: &[u32],
    max_writes: usize,
    output: &mut [MaxwellMethodWrite],
) -> Result<DecodeReport, DecodeFailure> {
    if words.len() > MAX_PUSHBUFFER_WORDS {
        return Err(DecodeFailure {
            error: DecodeError::InputLimitExceeded,
            packets: 0,
        });
    }

    let measured = walk(words, max_writes, |_| {})?;
    if output.len() < measured.writes {
        return Err(DecodeFailure {
            error: DecodeError::OutputBufferTooSmall,
            packets: measured.packets,
        });
    }

    let mut output_index = 0usize;
    let emitted = walk(words, max_writes, |write| {
        output[output_index] = write;
        output_index += 1;
    })?;

    debug_assert_eq!(emitted, measured);
    Ok(emitted)
}

/// Stable C ABI used by the existing Android Vulkan adapter.
///
/// The caller owns both input and output buffers for the duration of this call.
/// The required write count is reported on an output-capacity error.
///
/// # Safety
/// Non-null input/output pointers and both count pointers must reference valid,
/// correctly aligned ranges for the duration of the call. Input and output
/// storage, and the two count outputs, must not overlap one another.
#[no_mangle]
pub unsafe extern "C" fn peanuts_maxwell_decode_pushbuffer(
    words: *const u32,
    word_count: usize,
    max_writes: usize,
    output: *mut MaxwellMethodWrite,
    output_capacity: usize,
    out_write_count: *mut usize,
    out_packet_count: *mut usize,
) -> i32 {
    if out_write_count.is_null() || out_packet_count.is_null() {
        return DecodeError::InvalidOutput as i32;
    }
    unsafe {
        *out_write_count = 0;
        *out_packet_count = 0;
    }

    if word_count != 0 && words.is_null() {
        return DecodeError::NullInput as i32;
    }
    if word_count > MAX_PUSHBUFFER_WORDS {
        return DecodeError::InputLimitExceeded as i32;
    }

    let input = if word_count == 0 {
        &[]
    } else {
        // SAFETY: the ABI caller promises a readable word_count-element input;
        // the hard input bound above limits the slice to 4 MiB.
        unsafe { core::slice::from_raw_parts(words, word_count) }
    };

    let measured = match walk(input, max_writes, |_| {}) {
        Ok(report) => report,
        Err(failure) => {
            unsafe { *out_packet_count = failure.packets; }
            return failure.error as i32;
        }
    };
    unsafe {
        *out_write_count = measured.writes;
        *out_packet_count = measured.packets;
    }

    if output_capacity < measured.writes {
        return DecodeError::OutputBufferTooSmall as i32;
    }
    if measured.writes != 0 && output.is_null() {
        unsafe { *out_write_count = 0; }
        return DecodeError::InvalidOutput as i32;
    }

    let output_slice: &mut [MaxwellMethodWrite] = if measured.writes == 0 {
        &mut []
    } else {
        // SAFETY: the ABI caller promises writable storage; the slice is
        // limited to the measured write count, not the advertised capacity.
        unsafe { core::slice::from_raw_parts_mut(output, measured.writes) }
    };
    match decode_pushbuffer_into(input, max_writes, output_slice) {
        Ok(report) => {
            unsafe {
                *out_write_count = report.writes;
                *out_packet_count = report.packets;
            }
            0
        }
        Err(failure) => {
            unsafe {
                *out_write_count = 0;
                *out_packet_count = failure.packets;
            }
            failure.error as i32
        }
    }
}

/// Included in the graphics-core startup ABI self-check.
pub fn abi_self_check() -> bool {
    let header = (PACKET_IMMEDIATE << 29) | (0x123 << 16) | (3 << 13) | (0x400 >> 2);
    let mut output = [MaxwellMethodWrite::default(); 1];
    matches!(
        decode_pushbuffer_into(&[header], 4, &mut output),
        Ok(DecodeReport { packets: 1, writes: 1 })
    ) && output[0]
        == MaxwellMethodWrite { subchannel: 3, method: 0x400, value: 0x123 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(opcode: u32, count: u32, subchannel: u32, method: u32) -> u32 {
        (opcode << 29) | (count << 16) | (subchannel << 13) | (method >> 2)
    }

    #[test]
    fn decodes_incrementing_non_incrementing_one_increment_and_immediate_packets() {
        let words = [
            header(PACKET_INCREMENTING, 2, 0, 0x100), 0x11, 0x22,
            header(PACKET_NON_INCREMENTING, 1, 1, 0x200), 0x33,
            header(PACKET_INCREMENT_ONCE, 2, 2, 0x300), 0x44, 0x55,
            header(PACKET_IMMEDIATE, 0x123, 3, 0x400),
        ];
        let mut output = [MaxwellMethodWrite::default(); 6];
        let report = decode_pushbuffer_into(&words, 6, &mut output).unwrap();
        assert_eq!(report, DecodeReport { packets: 4, writes: 6 });
        assert_eq!(output, [
            MaxwellMethodWrite { subchannel: 0, method: 0x100, value: 0x11 },
            MaxwellMethodWrite { subchannel: 0, method: 0x104, value: 0x22 },
            MaxwellMethodWrite { subchannel: 1, method: 0x200, value: 0x33 },
            MaxwellMethodWrite { subchannel: 2, method: 0x300, value: 0x44 },
            MaxwellMethodWrite { subchannel: 2, method: 0x304, value: 0x55 },
            MaxwellMethodWrite { subchannel: 3, method: 0x400, value: 0x123 },
        ]);
    }

    #[test]
    fn empty_input_succeeds_without_an_output_buffer() {
        assert_eq!(
            decode_pushbuffer_into(&[], 0, &mut []),
            Ok(DecodeReport { packets: 0, writes: 0 })
        );
    }

    #[test]
    fn malformed_trailing_packet_never_emits_a_valid_prefix() {
        let words = [
            header(PACKET_IMMEDIATE, 7, 0, 0x100),
            header(PACKET_INCREMENTING, 2, 0, 0x200),
            0x11,
        ];
        let sentinel = MaxwellMethodWrite { subchannel: 7, method: 8, value: 9 };
        let mut output = [sentinel; 2];
        let failure = decode_pushbuffer_into(&words, 8, &mut output).unwrap_err();
        assert_eq!(failure.error, DecodeError::TruncatedPayload);
        assert_eq!(failure.packets, 2);
        assert_eq!(output, [sentinel; 2]);
    }

    #[test]
    fn rejects_zero_count_and_unsupported_header_opcodes() {
        let zero = [header(PACKET_INCREMENTING, 0, 0, 0x100)];
        assert_eq!(
            decode_pushbuffer_into(&zero, 8, &mut [MaxwellMethodWrite::default(); 1])
                .unwrap_err().error,
            DecodeError::ZeroPayloadCount
        );
        let unknown = [header(0, 1, 0, 0x100)];
        assert_eq!(
            decode_pushbuffer_into(&unknown, 8, &mut [MaxwellMethodWrite::default(); 1])
                .unwrap_err().error,
            DecodeError::UnsupportedHeaderOpcode
        );
    }

    #[test]
    fn rejects_truncated_payload_and_write_limit_excess() {
        let truncated = [header(PACKET_NON_INCREMENTING, 2, 0, 0x100), 0x11];
        assert_eq!(
            decode_pushbuffer_into(&truncated, 8, &mut [MaxwellMethodWrite::default(); 2])
                .unwrap_err().error,
            DecodeError::TruncatedPayload
        );
        let over_limit = [header(PACKET_INCREMENTING, 2, 0, 0x100), 1, 2];
        assert_eq!(
            decode_pushbuffer_into(&over_limit, 1, &mut [MaxwellMethodWrite::default(); 2])
                .unwrap_err().error,
            DecodeError::WriteLimitExceeded
        );
    }

    #[test]
    fn rejects_method_address_overflow_in_incrementing_and_one_increment_packets() {
        for opcode in [PACKET_INCREMENTING, PACKET_INCREMENT_ONCE] {
            let words = [header(opcode, 2, 0, 0x7ffc), 0x11, 0x22];
            assert_eq!(
                decode_pushbuffer_into(&words, 8, &mut [MaxwellMethodWrite::default(); 2])
                    .unwrap_err().error,
                DecodeError::MethodAddressOverflow
            );
        }
    }

    #[test]
    fn rejects_oversized_input_before_decoding() {
        let words = [0u32; 1];
        let mut writes = 0usize;
        let mut packets = 0usize;
        let failure = unsafe {
            peanuts_maxwell_decode_pushbuffer(
                words.as_ptr(),
                MAX_PUSHBUFFER_WORDS + 1,
                8,
                core::ptr::null_mut(),
                0,
                &mut writes,
                &mut packets,
            )
        };
        assert_eq!(failure, DecodeError::InputLimitExceeded as i32);
        assert_eq!(writes, 0);
        assert_eq!(packets, 0);
    }

    #[test]
    fn output_capacity_error_never_modifies_output() {
        let words = [header(PACKET_INCREMENTING, 2, 0, 0x100), 0x11, 0x22];
        let sentinel = MaxwellMethodWrite { subchannel: 4, method: 8, value: 7 };
        let mut output = [sentinel; 1];
        let failure = decode_pushbuffer_into(&words, 8, &mut output).unwrap_err();
        assert_eq!(failure.error, DecodeError::OutputBufferTooSmall);
        assert_eq!(failure.packets, 1);
        assert_eq!(output, [sentinel]);
    }

    #[test]
    fn ffi_rejects_null_input_and_reports_packet_count() {
        let mut writes = 0usize;
        let mut packets = 0usize;
        let status = unsafe {
            peanuts_maxwell_decode_pushbuffer(
                core::ptr::null(),
                1,
                8,
                core::ptr::null_mut(),
                0,
                &mut writes,
                &mut packets,
            )
        };
        assert_eq!(status, DecodeError::NullInput as i32);
        assert_eq!(writes, 0);
        assert_eq!(packets, 0);
    }

    #[test]
    fn ffi_successfully_decodes_into_caller_owned_c_layout_buffer() {
        let words = [
            header(PACKET_INCREMENTING, 2, 5, 0x120),
            0xfeed_beef,
            0x1234_5678,
        ];
        let mut output = [MaxwellMethodWrite::default(); 2];
        let mut writes = 0usize;
        let mut packets = 0usize;
        let status = unsafe {
            peanuts_maxwell_decode_pushbuffer(
                words.as_ptr(),
                words.len(),
                2,
                output.as_mut_ptr(),
                output.len(),
                &mut writes,
                &mut packets,
            )
        };

        assert_eq!(status, 0);
        assert_eq!(writes, 2);
        assert_eq!(packets, 1);
        assert_eq!(output, [
            MaxwellMethodWrite { subchannel: 5, method: 0x120, value: 0xfeed_beef },
            MaxwellMethodWrite { subchannel: 5, method: 0x124, value: 0x1234_5678 },
        ]);
    }

    #[test]
    fn ffi_requires_output_capacity_and_returns_required_size() {
        let words = [header(PACKET_IMMEDIATE, 9, 0, 0x100)];
        let mut writes = 0usize;
        let mut packets = 0usize;
        let status = unsafe {
            peanuts_maxwell_decode_pushbuffer(
                words.as_ptr(),
                words.len(),
                8,
                core::ptr::null_mut(),
                0,
                &mut writes,
                &mut packets,
            )
        };
        assert_eq!(status, DecodeError::OutputBufferTooSmall as i32);
        assert_eq!(writes, 1);
        assert_eq!(packets, 1);
    }

    #[test]
    fn c_abi_write_layout_is_eight_bytes_with_stable_field_offsets() {
        assert_eq!(core::mem::size_of::<MaxwellMethodWrite>(), 8);
        assert_eq!(core::mem::offset_of!(MaxwellMethodWrite, subchannel), 0);
        assert_eq!(core::mem::offset_of!(MaxwellMethodWrite, method), 2);
        assert_eq!(core::mem::offset_of!(MaxwellMethodWrite, value), 4);
        assert!(abi_self_check());
    }
}
