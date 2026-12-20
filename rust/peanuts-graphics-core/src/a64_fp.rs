//! AArch64 SIMD/FP register state and bounded scalar arithmetic primitives.
//!
//! The module models the architectural 128-bit V0..V31 bank, checked
//! little-endian lane access, and an explicitly bounded binary32/binary64
//! scalar FADD path. It does not implement general AdvSIMD, FP16, conversions,
//! non-default FPCR modes, or complete floating-point exception handling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VectorRegisterError {
    RegisterOutOfRange,
    UnsupportedElementWidth,
    LaneOutOfRange,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct A64VectorRegisterFile {
    registers: [u128; 32],
}

impl Default for A64VectorRegisterFile {
    fn default() -> Self {
        Self { registers: [0; 32] }
    }
}

impl A64VectorRegisterFile {
    pub fn read_raw(&self, register: usize) -> Result<u128, VectorRegisterError> {
        self.registers.get(register).copied().ok_or(VectorRegisterError::RegisterOutOfRange)
    }

    pub fn write_raw(&mut self, register: usize, value: u128) -> Result<(), VectorRegisterError> {
        let slot = self.registers.get_mut(register).ok_or(VectorRegisterError::RegisterOutOfRange)?;
        *slot = value;
        Ok(())
    }

    /// Read one unsigned lane (8, 16, 32, 64 or 128 bits) from a V register.
    pub fn read_lane(
        &self,
        register: usize,
        element_bits: u32,
        lane: usize,
    ) -> Result<u128, VectorRegisterError> {
        let width = lane_width(element_bits)?;
        let shift = lane.checked_mul(element_bits as usize)
            .and_then(|shift| shift.checked_add(element_bits as usize).map(|end| (shift, end)))
            .filter(|(_, end)| *end <= 128)
            .map(|(shift, _)| shift)
            .ok_or(VectorRegisterError::LaneOutOfRange)?;
        Ok((self.read_raw(register)? >> shift) & width)
    }

    /// Replace one lane without changing the other lanes.
    pub fn write_lane(
        &mut self,
        register: usize,
        element_bits: u32,
        lane: usize,
        value: u128,
    ) -> Result<(), VectorRegisterError> {
        let mask = lane_width(element_bits)?;
        let shift = lane.checked_mul(element_bits as usize)
            .and_then(|shift| shift.checked_add(element_bits as usize).map(|end| (shift, end)))
            .filter(|(_, end)| *end <= 128)
            .map(|(shift, _)| shift)
            .ok_or(VectorRegisterError::LaneOutOfRange)?;
        let slot = self.registers.get_mut(register).ok_or(VectorRegisterError::RegisterOutOfRange)?;
        let shifted_mask = mask << shift;
        *slot = (*slot & !shifted_mask) | ((value & mask) << shift);
        Ok(())
    }

    /// AArch64 scalar SIMD writes clear the unused upper 64 bits of Vd.
    pub fn write_scalar_u64(
        &mut self,
        register: usize,
        value: u64,
    ) -> Result<(), VectorRegisterError> {
        self.write_raw(register, u128::from(value))
    }

    pub fn clear(&mut self) {
        self.registers.fill(0);
    }
}

fn lane_width(element_bits: u32) -> Result<u128, VectorRegisterError> {
    match element_bits {
        8 | 16 | 32 | 64 => Ok((1u128 << element_bits) - 1),
        128 => Ok(u128::MAX),
        _ => Err(VectorRegisterError::UnsupportedElementWidth),
    }
}


/// Errors for the deliberately bounded scalar floating-point arithmetic path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarAddError {
    UnsupportedElementWidth,
    UnsupportedFpcr,
    NonFiniteOperand,
}

/// Add two finite IEEE-754 binary32 or binary64 operands using integer
/// significands. Only the architectural default FPCR mode is enabled here:
/// round-to-nearest, ties-to-even, with FZ/DN and exception enables clear.
///
/// The return value is (result_bits, FPSR cumulative exception bits). Inexact
/// and overflow are modeled; NaN/Infinity and non-default FPCR modes fail
/// closed until their complete exception semantics are integrated.
pub(crate) fn scalar_add(
    lhs: u64,
    rhs: u64,
    element_bits: u32,
    fpcr: u32,
) -> Result<(u64, u32), ScalarAddError> {
    if fpcr != 0 {
        return Err(ScalarAddError::UnsupportedFpcr);
    }

    let (fraction_bits, exponent_bits, bias, minimum_exponent, maximum_exponent) =
        match element_bits {
            32 => (23u32, 8u32, 127i32, -126i32, 127i32),
            64 => (52u32, 11u32, 1023i32, -1022i32, 1023i32),
            _ => return Err(ScalarAddError::UnsupportedElementWidth),
        };
    let total_bits = element_bits as u64;
    let sign_mask = 1u64 << (total_bits - 1);
    let fraction_mask = (1u64 << fraction_bits) - 1;
    let exponent_mask = (1u64 << exponent_bits) - 1;
    let operand_mask = if total_bits == 64 {
        u64::MAX
    } else {
        (1u64 << total_bits) - 1
    };
    let lhs = lhs & operand_mask;
    let rhs = rhs & operand_mask;

    #[derive(Clone, Copy)]
    struct Operand {
        raw: u64,
        negative: bool,
        significand: u128,
        exponent2: i32,
        is_zero: bool,
    }

    fn unpack(
        raw: u64,
        sign_mask: u64,
        fraction_mask: u64,
        exponent_mask: u64,
        fraction_bits: u32,
        bias: i32,
        minimum_exponent: i32,
    ) -> Result<Operand, ScalarAddError> {
        let negative = raw & sign_mask != 0;
        let exponent = (raw >> fraction_bits) & exponent_mask;
        let fraction = raw & fraction_mask;
        if exponent == exponent_mask {
            return Err(ScalarAddError::NonFiniteOperand);
        }
        if exponent == 0 {
            Ok(Operand {
                raw,
                negative,
                significand: u128::from(fraction),
                exponent2: minimum_exponent - fraction_bits as i32,
                is_zero: fraction == 0,
            })
        } else {
            Ok(Operand {
                raw,
                negative,
                significand: u128::from((1u64 << fraction_bits) | fraction),
                exponent2: exponent as i32 - bias - fraction_bits as i32,
                is_zero: false,
            })
        }
    }

    let a = unpack(lhs, sign_mask, fraction_mask, exponent_mask, fraction_bits, bias, minimum_exponent)?;
    let b = unpack(rhs, sign_mask, fraction_mask, exponent_mask, fraction_bits, bias, minimum_exponent)?;

    // Exact zero identities and the architecturally defined signed-zero rule
    // for round-to-nearest, ties-to-even.
    if a.is_zero && b.is_zero {
        let negative = a.negative && b.negative;
        return Ok((if negative { sign_mask } else { 0 }, 0));
    }
    if a.is_zero {
        return Ok((b.raw, 0));
    }
    if b.is_zero {
        return Ok((a.raw, 0));
    }

    let exponent_delta = (a.exponent2 - b.exponent2).unsigned_abs();
    if exponent_delta > 74 {
        // At this separation the smaller operand is strictly less than half
        // an ulp of the larger operand even at binary64 precision. The
        // nearest-even result is the larger operand and the operation is
        // inexact. It cannot overflow at this distance.
        let larger = if a.exponent2 > b.exponent2 { a } else { b };
        return Ok((larger.raw, 1 << 4)); // FPSR.IXC
    }

    let base_exponent = a.exponent2.min(b.exponent2);
    let aligned_a = a.significand << (a.exponent2 - base_exponent) as u32;
    let aligned_b = b.significand << (b.exponent2 - base_exponent) as u32;

    let (magnitude, negative) = if a.negative == b.negative {
        (aligned_a.checked_add(aligned_b).ok_or(ScalarAddError::UnsupportedElementWidth)?, a.negative)
    } else if aligned_a > aligned_b {
        (aligned_a - aligned_b, a.negative)
    } else if aligned_b > aligned_a {
        (aligned_b - aligned_a, b.negative)
    } else {
        (0, false)
    };

    if magnitude == 0 {
        return Ok((0, 0)); // Exact cancellation is +0 in nearest-even mode.
    }

    let precision = fraction_bits + 1;
    let bit_length = 128 - magnitude.leading_zeros();
    let mut top_exponent = base_exponent + bit_length as i32 - 1;
    let mut fpsr_flags = 0u32;
    let sign = if negative { sign_mask } else { 0 };

    if top_exponent < minimum_exponent {
        // Inputs are binary32/binary64 values, so an exact sum in the
        // subnormal range remains an integer multiple of the minimum
        // subnormal quantum. No rounding or underflow flag is needed.
        let subnormal_exponent = minimum_exponent - fraction_bits as i32;
        let shift = base_exponent - subnormal_exponent;
        if shift < 0 || shift >= 128 {
            return Err(ScalarAddError::UnsupportedElementWidth);
        }
        let fraction = magnitude << shift as u32;
        if fraction > fraction_mask as u128 {
            return Err(ScalarAddError::UnsupportedElementWidth);
        }
        return Ok((sign | fraction as u64, 0));
    }

    let shift = bit_length.saturating_sub(precision);
    let mut significand: u128;
    if shift == 0 {
        significand = magnitude << (precision - bit_length);
    } else {
        significand = magnitude >> shift;
        let remainder_mask = (1u128 << shift) - 1;
        let remainder = magnitude & remainder_mask;
        let halfway = 1u128 << (shift - 1);
        let round_up = remainder > halfway
            || (remainder == halfway && (significand & 1) != 0);
        if remainder != 0 {
            fpsr_flags |= 1 << 4; // FPSR.IXC
        }
        if round_up {
            significand += 1;
        }
        if significand == (1u128 << precision) {
            significand >>= 1;
            top_exponent += 1;
        }
    }

    if top_exponent > maximum_exponent {
        // Default round-to-nearest overflow produces signed infinity and
        // raises both cumulative overflow and inexact flags.
        return Ok((
            sign | (exponent_mask << fraction_bits),
            fpsr_flags | (1 << 2) | (1 << 4), // FPSR.OFC | FPSR.IXC
        ));
    }

    let exponent_field = (top_exponent + bias) as u64;
    let fraction = (significand as u64) & fraction_mask;
    Ok((sign | (exponent_field << fraction_bits) | fraction, fpsr_flags))
}


/// Subtract two finite IEEE-754 binary32 or binary64 operands.
///
/// For the supported default FPCR mode, subtraction is exactly addition of
/// the second operand with its sign bit inverted. Reusing the integer
/// significand path keeps rounding and cumulative FPSR behavior identical.
/// The sign inversion is width-bounded, so unrelated upper bits are ignored
/// by the same operand mask used by `scalar_add`.
pub(crate) fn scalar_sub(
    lhs: u64,
    rhs: u64,
    element_bits: u32,
    fpcr: u32,
) -> Result<(u64, u32), ScalarAddError> {
    if fpcr != 0 {
        return Err(ScalarAddError::UnsupportedFpcr);
    }
    let sign_mask = match element_bits {
        32 => 1u64 << 31,
        64 => 1u64 << 63,
        _ => return Err(ScalarAddError::UnsupportedElementWidth),
    };
    scalar_add(lhs, rhs ^ sign_mask, element_bits, fpcr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_each_supported_lane_width() {
        let mut file = A64VectorRegisterFile::default();
        file.write_lane(0, 8, 15, 0xAB).unwrap();
        file.write_lane(1, 16, 3, 0xCDEF).unwrap();
        file.write_lane(2, 32, 1, 0x1234_5678).unwrap();
        file.write_lane(3, 64, 0, 0xFEDC_BA98_7654_3210).unwrap();
        file.write_lane(4, 128, 0, u128::MAX).unwrap();
        assert_eq!(file.read_lane(0, 8, 15).unwrap(), 0xAB);
        assert_eq!(file.read_lane(1, 16, 3).unwrap(), 0xCDEF);
        assert_eq!(file.read_lane(2, 32, 1).unwrap(), 0x1234_5678);
        assert_eq!(file.read_lane(3, 64, 0).unwrap(), 0xFEDC_BA98_7654_3210);
        assert_eq!(file.read_lane(4, 128, 0).unwrap(), u128::MAX);
    }

    #[test]
    fn lane_write_preserves_neighboring_lanes() {
        let mut file = A64VectorRegisterFile::default();
        file.write_raw(0, u128::MAX).unwrap();
        file.write_lane(0, 32, 2, 0).unwrap();
        assert_eq!(file.read_lane(0, 32, 1).unwrap(), u128::from(u32::MAX));
        assert_eq!(file.read_lane(0, 32, 2).unwrap(), 0);
        assert_eq!(file.read_lane(0, 32, 3).unwrap(), u128::from(u32::MAX));
    }

    #[test]
    fn scalar_write_clears_upper_half_and_clear_zeros_all_registers() {
        let mut file = A64VectorRegisterFile::default();
        file.write_raw(1, u128::MAX).unwrap();
        file.write_scalar_u64(1, 0x0123_4567_89AB_CDEF).unwrap();
        assert_eq!(file.read_raw(1).unwrap(), 0x0123_4567_89AB_CDEF);
        file.clear();
        assert_eq!(file.read_raw(1).unwrap(), 0);
    }

    #[test]
    fn rejects_lane_end_overflow_without_panicking_or_mutating() {
        let mut file = A64VectorRegisterFile::default();
        let lane = usize::MAX / 8;
        assert_eq!(file.write_lane(0, 8, lane, 1), Err(VectorRegisterError::LaneOutOfRange));
        assert_eq!(file.read_raw(0).unwrap(), 0);
    }

    #[test]
    fn scalar_add_rounds_exactly_for_single_and_double_precision() {
        let (single, single_flags) = scalar_add(
            f32::to_bits(1.5) as u64,
            f32::to_bits(2.25) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(single as u32, f32::to_bits(3.75));
        assert_eq!(single_flags, 0);

        let (double, double_flags) = scalar_add(
            f64::to_bits(1.5),
            f64::to_bits(2.25),
            64,
            0,
        ).unwrap();
        assert_eq!(double, f64::to_bits(3.75));
        assert_eq!(double_flags, 0);
    }

    #[test]
    fn scalar_add_ties_to_even_and_sets_sticky_inexact() {
        let (result, flags) = scalar_add(
            f32::to_bits(1.0) as u64,
            f32::to_bits(2.0f32.powi(-24)) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(result as u32, f32::to_bits(1.0));
        assert_eq!(flags, 1 << 4);
    }

    #[test]
    fn scalar_add_overflow_returns_infinity_and_sets_overflow_and_inexact() {
        let maximum = f32::MAX.to_bits() as u64;
        let (result, flags) = scalar_add(maximum, maximum, 32, 0).unwrap();
        assert_eq!(result as u32, f32::INFINITY.to_bits());
        assert_eq!(flags, (1 << 2) | (1 << 4));
    }

    #[test]
    fn scalar_add_preserves_exact_subnormals_and_signed_zero_rules() {
        let (subnormal, subnormal_flags) = scalar_add(1, 1, 32, 0).unwrap();
        assert_eq!(subnormal as u32, 2);
        assert_eq!(subnormal_flags, 0);

        let (negative_zero, _) = scalar_add(0x8000_0000, 0x8000_0000, 32, 0).unwrap();
        assert_eq!(negative_zero as u32, 0x8000_0000);
        let (cancellation_zero, _) = scalar_add(
            f32::to_bits(1.0) as u64,
            f32::to_bits(-1.0) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(cancellation_zero as u32, 0);
    }

    #[test]
    fn scalar_add_handles_opposite_signs_and_large_exponent_gaps() {
        let (difference, flags) = scalar_add(
            f32::to_bits(-5.5) as u64,
            f32::to_bits(2.25) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(difference as u32, f32::to_bits(-3.25));
        assert_eq!(flags, 0);

        let (rounded, flags) = scalar_add(
            f64::to_bits(1.0),
            1,
            64,
            0,
        ).unwrap();
        assert_eq!(rounded, f64::to_bits(1.0));
        assert_eq!(flags, 1 << 4);
    }

    #[test]
    fn scalar_add_rounds_halfway_cases_to_even_for_both_parities() {
        let (even, even_flags) = scalar_add(
            f32::to_bits(1.0) as u64,
            f32::to_bits(2.0f32.powi(-24)) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(even as u32, 0x3F80_0000);
        assert_eq!(even_flags, 1 << 4);

        let (odd, odd_flags) = scalar_add(
            f32::to_bits(1.0) as u64,
            f32::to_bits(3.0f32 * 2.0f32.powi(-24)) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(odd as u32, 0x3F80_0002);
        assert_eq!(odd_flags, 1 << 4);
    }

    #[test]
    fn scalar_add_rejects_nonfinite_operands_and_unsupported_fpcr_without_results() {
        assert_eq!(
            scalar_add(f32::INFINITY.to_bits() as u64, 0, 32, 0),
            Err(ScalarAddError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_add(f32::to_bits(1.0) as u64, f32::to_bits(2.0) as u64, 32, 1 << 22),
            Err(ScalarAddError::UnsupportedFpcr)
        );
    }


    #[test]
    fn scalar_subtracts_finite_single_and_double_precision_values() {
        let (single, single_flags) = scalar_sub(
            f32::to_bits(5.5) as u64,
            f32::to_bits(2.25) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(single as u32, f32::to_bits(3.25));
        assert_eq!(single_flags, 0);

        let (negative, negative_flags) = scalar_sub(
            f32::to_bits(2.25) as u64,
            f32::to_bits(5.5) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(negative as u32, f32::to_bits(-3.25));
        assert_eq!(negative_flags, 0);

        let (double, double_flags) = scalar_sub(
            f64::to_bits(9.5),
            f64::to_bits(2.25),
            64,
            0,
        ).unwrap();
        assert_eq!(double, f64::to_bits(7.25));
        assert_eq!(double_flags, 0);
    }

    #[test]
    fn scalar_subtraction_rounds_halfway_cases_to_even_and_sets_inexact() {
        let (even, even_flags) = scalar_sub(
            f32::to_bits(1.0) as u64,
            f32::to_bits(2.0f32.powi(-25)) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(even as u32, 0x3F80_0000);
        assert_eq!(even_flags, 1 << 4);

        let (odd, odd_flags) = scalar_sub(
            f32::to_bits(1.0) as u64,
            f32::to_bits(3.0f32 * 2.0f32.powi(-25)) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(odd as u32, 0x3F7F_FFFE);
        assert_eq!(odd_flags, 1 << 4);
    }

    #[test]
    fn scalar_subtraction_handles_signed_zero_cancellation_and_overflow() {
        let (negative_zero, _) = scalar_sub(0x8000_0000, 0, 32, 0).unwrap();
        assert_eq!(negative_zero as u32, 0x8000_0000);
        let (positive_zero, _) = scalar_sub(0, 0x8000_0000, 32, 0).unwrap();
        assert_eq!(positive_zero as u32, 0);
        let (cancellation, _) = scalar_sub(
            f32::to_bits(3.0) as u64,
            f32::to_bits(3.0) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(cancellation as u32, 0);

        let negative_maximum = f32::to_bits(-f32::MAX) as u64;
        let maximum = f32::to_bits(f32::MAX) as u64;
        let (overflow, flags) = scalar_sub(negative_maximum, maximum, 32, 0).unwrap();
        assert_eq!(overflow as u32, f32::NEG_INFINITY.to_bits());
        assert_eq!(flags, (1 << 2) | (1 << 4));
    }

    #[test]
    fn scalar_subtraction_rejects_nonfinite_operands_and_unsupported_modes() {
        assert_eq!(
            scalar_sub(f32::to_bits(1.0) as u64, f32::INFINITY.to_bits() as u64, 32, 0),
            Err(ScalarAddError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_sub(f64::to_bits(1.0), f64::to_bits(2.0), 64, 1 << 22),
            Err(ScalarAddError::UnsupportedFpcr)
        );
        assert_eq!(
            scalar_sub(1, 1, 16, 0),
            Err(ScalarAddError::UnsupportedElementWidth)
        );
    }

    #[test]
    fn rejects_invalid_register_width_and_lane_without_mutation() {
        let mut file = A64VectorRegisterFile::default();
        assert_eq!(file.write_lane(32, 8, 0, 1), Err(VectorRegisterError::RegisterOutOfRange));
        assert_eq!(file.write_lane(0, 24, 0, 1), Err(VectorRegisterError::UnsupportedElementWidth));
        assert_eq!(file.write_lane(0, 128, 1, 1), Err(VectorRegisterError::LaneOutOfRange));
        assert_eq!(file.read_raw(0).unwrap(), 0);
    }
}
