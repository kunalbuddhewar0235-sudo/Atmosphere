//! AArch64 SIMD/FP register state and bounded scalar arithmetic primitives.
//!
//! The module models the architectural 128-bit V0..V31 bank, checked
//! little-endian lane access, and bounded binary32/binary64 scalar arithmetic,
//! integer conversions, comparisons and min/max paths. It does not implement
//! general AdvSIMD, FP16, non-default FPCR modes, or complete FP exceptions.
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


/// Errors for the bounded scalar multiplication path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarMulError {
    UnsupportedElementWidth,
    UnsupportedFpcr,
    NonFiniteOperand,
}

/// Multiply finite IEEE-754 binary32 or binary64 operands using an exact
/// integer significand product and explicit round-to-nearest, ties-to-even.
///
/// Only FPCR == 0 is supported. NaN/Infinity and all non-default control
/// modes fail closed. The helper accumulates IXC, UFC and OFC status bits;
/// it performs no host floating-point arithmetic.
pub(crate) fn scalar_mul(
    lhs: u64,
    rhs: u64,
    element_bits: u32,
    fpcr: u32,
) -> Result<(u64, u32), ScalarMulError> {
    if fpcr != 0 {
        return Err(ScalarMulError::UnsupportedFpcr);
    }

    let (fraction_bits, exponent_bits, bias, minimum_exponent, maximum_exponent) =
        match element_bits {
            32 => (23u32, 8u32, 127i32, -126i32, 127i32),
            64 => (52u32, 11u32, 1023i32, -1022i32, 1023i32),
            _ => return Err(ScalarMulError::UnsupportedElementWidth),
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

    let lhs_negative = lhs & sign_mask != 0;
    let rhs_negative = rhs & sign_mask != 0;
    let result_sign = if lhs_negative ^ rhs_negative { sign_mask } else { 0 };

    let lhs_exponent = (lhs >> fraction_bits) & exponent_mask;
    let rhs_exponent = (rhs >> fraction_bits) & exponent_mask;
    let lhs_fraction = lhs & fraction_mask;
    let rhs_fraction = rhs & fraction_mask;
    if lhs_exponent == exponent_mask || rhs_exponent == exponent_mask {
        return Err(ScalarMulError::NonFiniteOperand);
    }

    // Multiplication preserves the XOR of operand signs, including zero.
    if (lhs_exponent == 0 && lhs_fraction == 0)
        || (rhs_exponent == 0 && rhs_fraction == 0)
    {
        return Ok((result_sign, 0));
    }

    let minimum_subnormal_exponent = minimum_exponent - fraction_bits as i32;
    let unpack = |exponent: u64, fraction: u64| -> (u128, i32) {
        if exponent == 0 {
            (u128::from(fraction), minimum_subnormal_exponent)
        } else {
            (
                u128::from((1u64 << fraction_bits) | fraction),
                exponent as i32 - bias - fraction_bits as i32,
            )
        }
    };
    let (lhs_significand, lhs_exponent2) = unpack(lhs_exponent, lhs_fraction);
    let (rhs_significand, rhs_exponent2) = unpack(rhs_exponent, rhs_fraction);

    // A 53-bit by 53-bit product needs at most 106 bits, fitting exactly in u128.
    let exact_product = lhs_significand * rhs_significand;
    let base_exponent = lhs_exponent2 + rhs_exponent2;
    let bit_length = 128 - exact_product.leading_zeros();
    let precision = fraction_bits + 1;
    let mut top_exponent = base_exponent + bit_length as i32 - 1;
    let mut exception_flags = 0u32;

    fn round_right_ties_even(value: u128, shift: u32) -> (u128, bool) {
        if shift == 0 {
            return (value, false);
        }
        // The exact significand product is at most 106 bits. For shifts of
        // 128 or more it is strictly below halfway and rounds to zero.
        if shift >= 128 {
            return (0, value != 0);
        }
        let quotient = value >> shift;
        let remainder_mask = (1u128 << shift) - 1;
        let remainder = value & remainder_mask;
        let halfway = 1u128 << (shift - 1);
        let increment = remainder > halfway
            || (remainder == halfway && (quotient & 1) != 0);
        (quotient + if increment { 1 } else { 0 }, remainder != 0)
    }

    if top_exponent < minimum_exponent {
        // Subnormal results are rounded in units of the least subnormal.
        // Underflow is tiny-before-rounding AND inexact; exact subnormals do
        // not set UFC. A rounded-up result may become the smallest normal,
        // but the unrounded exact result was still tiny.
        let scale = base_exponent - minimum_subnormal_exponent;
        let (rounded_fraction, inexact) = if scale >= 0 {
            let scaled = exact_product.checked_shl(scale as u32)
                .ok_or(ScalarMulError::UnsupportedElementWidth)?;
            (scaled, false)
        } else {
            round_right_ties_even(exact_product, scale.unsigned_abs())
        };
        if rounded_fraction > (1u128 << fraction_bits) {
            return Err(ScalarMulError::UnsupportedElementWidth);
        }
        if inexact {
            exception_flags |= 1 << 4; // FPSR.IXC
            exception_flags |= 1 << 3; // FPSR.UFC: tiny and inexact
        }
        return Ok((result_sign | rounded_fraction as u64, exception_flags));
    }

    // Normalize to destination precision and round discarded bits to nearest-even.
    let mut significand = if bit_length > precision {
        let shift = bit_length - precision;
        let (rounded, inexact) = round_right_ties_even(exact_product, shift);
        if inexact {
            exception_flags |= 1 << 4; // FPSR.IXC
        }
        rounded
    } else {
        exact_product << (precision - bit_length)
    };

    if significand == (1u128 << precision) {
        significand >>= 1;
        top_exponent += 1;
    }

    if top_exponent > maximum_exponent {
        // Default round-to-nearest overflow produces signed infinity and sets
        // both cumulative overflow and inexact flags.
        return Ok((
            result_sign | (exponent_mask << fraction_bits),
            exception_flags | (1 << 2) | (1 << 4), // FPSR.OFC | FPSR.IXC
        ));
    }

    let exponent_field = (top_exponent + bias) as u64;
    let fraction = (significand as u64) & fraction_mask;
    Ok((
        result_sign | (exponent_field << fraction_bits) | fraction,
        exception_flags,
    ))
}


/// Errors for the bounded scalar division path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarDivError {
    UnsupportedElementWidth,
    UnsupportedFpcr,
    NonFiniteOperand,
    InvalidOperation,
}

/// Round (numerator / denominator) * 2^scale to an integer using
/// round-to-nearest, ties-to-even. The inputs are a normalized ratio in
/// [1, 2), so negative scales below -1 are strictly below one half.
fn round_normalized_ratio(
    numerator: u128,
    denominator: u128,
    scale: i32,
) -> (u128, bool) {
    debug_assert!(denominator != 0);
    debug_assert!(numerator >= denominator && numerator < denominator * 2);

    if scale <= -2 {
        return (0, true);
    }
    if scale == -1 {
        // The value is in [0.5, 1). Exactly 0.5 ties to even zero;
        // every larger value rounds to one.
        return (if numerator > denominator { 1 } else { 0 }, true);
    }

    let mut quotient = numerator / denominator;
    let mut remainder = numerator % denominator;
    for _ in 0..scale as u32 {
        quotient <<= 1;
        remainder <<= 1;
        if remainder >= denominator {
            remainder -= denominator;
            quotient |= 1;
        }
    }

    let inexact = remainder != 0;
    let twice_remainder = remainder * 2;
    let round_up = twice_remainder > denominator
        || (twice_remainder == denominator && (quotient & 1) != 0);
    if round_up {
        quotient += 1;
    }
    (quotient, inexact)
}

/// Divide finite IEEE-754 binary32 or binary64 operands using normalized
/// integer significands and exact long division. No host floating-point
/// arithmetic is used.
///
/// Only FPCR == 0 is supported. Divide-by-zero for a nonzero numerator
/// produces signed infinity and FPSR.DZC. 0/0, NaN/Infinity and other
/// unsupported cases fail closed. Tiny inexact results set UFC and IXC;
/// exact subnormal results do not set UFC.
pub(crate) fn scalar_div(
    lhs: u64,
    rhs: u64,
    element_bits: u32,
    fpcr: u32,
) -> Result<(u64, u32), ScalarDivError> {
    if fpcr != 0 {
        return Err(ScalarDivError::UnsupportedFpcr);
    }

    let (fraction_bits, exponent_bits, bias, minimum_exponent, maximum_exponent) =
        match element_bits {
            32 => (23u32, 8u32, 127i32, -126i32, 127i32),
            64 => (52u32, 11u32, 1023i32, -1022i32, 1023i32),
            _ => return Err(ScalarDivError::UnsupportedElementWidth),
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
    let result_sign = if (lhs ^ rhs) & sign_mask != 0 { sign_mask } else { 0 };

    let lhs_exponent = (lhs >> fraction_bits) & exponent_mask;
    let rhs_exponent = (rhs >> fraction_bits) & exponent_mask;
    let lhs_fraction = lhs & fraction_mask;
    let rhs_fraction = rhs & fraction_mask;
    if lhs_exponent == exponent_mask || rhs_exponent == exponent_mask {
        return Err(ScalarDivError::NonFiniteOperand);
    }

    let lhs_is_zero = lhs_exponent == 0 && lhs_fraction == 0;
    let rhs_is_zero = rhs_exponent == 0 && rhs_fraction == 0;
    if rhs_is_zero {
        if lhs_is_zero {
            return Err(ScalarDivError::InvalidOperation);
        }
        // A finite nonzero value divided by signed zero returns signed
        // infinity and raises only the cumulative divide-by-zero flag.
        return Ok((
            result_sign | (exponent_mask << fraction_bits),
            1 << 1, // FPSR.DZC
        ));
    }
    if lhs_is_zero {
        return Ok((result_sign, 0));
    }

    let minimum_subnormal_exponent = minimum_exponent - fraction_bits as i32;
    let unpack = |exponent: u64, fraction: u64| -> (u128, i32) {
        if exponent == 0 {
            (u128::from(fraction), minimum_subnormal_exponent)
        } else {
            (
                u128::from((1u64 << fraction_bits) | fraction),
                exponent as i32 - bias - fraction_bits as i32,
            )
        }
    };
    let (lhs_significand, lhs_exponent2) = unpack(lhs_exponent, lhs_fraction);
    let (rhs_significand, rhs_exponent2) = unpack(rhs_exponent, rhs_fraction);

    // Normalize the exact significand ratio into [1, 2). The bounded
    // 53-bit inputs ensure all normalization shifts fit comfortably in u128.
    let lhs_bits = (128 - lhs_significand.leading_zeros()) as i32;
    let rhs_bits = (128 - rhs_significand.leading_zeros()) as i32;
    let mut ratio_exponent = lhs_bits - rhs_bits;
    if ratio_exponent >= 0 {
        if lhs_significand < (rhs_significand << ratio_exponent as u32) {
            ratio_exponent -= 1;
        }
    } else if (lhs_significand << ratio_exponent.unsigned_abs()) < rhs_significand {
        ratio_exponent -= 1;
    }

    let (normalized_numerator, normalized_denominator) = if ratio_exponent >= 0 {
        (
            lhs_significand,
            rhs_significand << ratio_exponent as u32,
        )
    } else {
        (
            lhs_significand << ratio_exponent.unsigned_abs(),
            rhs_significand,
        )
    };
    debug_assert!(normalized_numerator >= normalized_denominator);
    debug_assert!(normalized_numerator < normalized_denominator * 2);

    let mut result_exponent = lhs_exponent2 - rhs_exponent2 + ratio_exponent;
    let mut exception_flags = 0u32;

    if result_exponent < minimum_exponent {
        // Round directly in units of the least subnormal to avoid double
        // rounding. The normalized ratio is in [1, 2), so scale is bounded
        // above by fraction_bits - 1; very negative scales round to zero.
        let scale = result_exponent - minimum_subnormal_exponent;
        let (fraction, inexact) = round_normalized_ratio(
            normalized_numerator,
            normalized_denominator,
            scale,
        );
        if fraction > (1u128 << fraction_bits) {
            return Err(ScalarDivError::UnsupportedElementWidth);
        }
        if inexact {
            exception_flags |= (1 << 3) | (1 << 4); // FPSR.UFC | FPSR.IXC
        }
        return Ok((result_sign | fraction as u64, exception_flags));
    }

    // The normalized quotient has an implicit leading one. Generate exactly
    // fraction_bits bits, then round once using the remaining exact remainder.
    let (mut significand, inexact) = round_normalized_ratio(
        normalized_numerator,
        normalized_denominator,
        fraction_bits as i32,
    );
    if inexact {
        exception_flags |= 1 << 4; // FPSR.IXC
    }

    if significand == (1u128 << (fraction_bits + 1)) {
        significand >>= 1;
        result_exponent += 1;
    }

    if result_exponent > maximum_exponent {
        return Ok((
            result_sign | (exponent_mask << fraction_bits),
            exception_flags | (1 << 2) | (1 << 4), // FPSR.OFC | FPSR.IXC
        ));
    }

    let exponent_field = (result_exponent + bias) as u64;
    let fraction = (significand as u64) & fraction_mask;
    Ok((
        result_sign | (exponent_field << fraction_bits) | fraction,
        exception_flags,
    ))
}



/// Errors for the bounded scalar fused multiply-add path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarFmaError {
    UnsupportedElementWidth,
    UnsupportedFpcr,
    NonFiniteOperand,
}

/// Fixed-width unsigned accumulator for exact fused arithmetic. The lowest
/// represented exponent is -2148 (the product of two binary64 minimum
/// subnormals); 66 limbs cover the largest finite binary64 product plus
/// addend without losing any bits.
const FMA_WIDE_LIMBS: usize = 66;
const FMA_LOWEST_EXPONENT: i32 = -2148;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FmaWide([u64; FMA_WIDE_LIMBS]);

impl FmaWide {
    fn zero() -> Self {
        Self([0; FMA_WIDE_LIMBS])
    }

    fn from_shifted_u128(value: u128, shift: usize) -> Self {
        let mut result = Self::zero();
        if value == 0 {
            return result;
        }
        let word = shift / 64;
        let bit = shift % 64;
        let low = value as u64;
        let high = (value >> 64) as u64;

        result.0[word] |= low << bit;
        if bit != 0 {
            result.0[word + 1] |= low >> (64 - bit);
        }
        if high != 0 {
            result.0[word + 1] |= high << bit;
            if bit != 0 {
                result.0[word + 2] |= high >> (64 - bit);
            }
        }
        result
    }

    fn is_zero(&self) -> bool {
        self.0.iter().all(|word| *word == 0)
    }

    fn compare(&self, other: &Self) -> core::cmp::Ordering {
        for index in (0..FMA_WIDE_LIMBS).rev() {
            match self.0[index].cmp(&other.0[index]) {
                core::cmp::Ordering::Equal => {}
                ordering => return ordering,
            }
        }
        core::cmp::Ordering::Equal
    }

    fn add(&self, other: &Self) -> Self {
        let mut result = Self::zero();
        let mut carry = 0u64;
        for index in 0..FMA_WIDE_LIMBS {
            let (first, first_carry) = self.0[index].overflowing_add(other.0[index]);
            let (second, second_carry) = first.overflowing_add(carry);
            result.0[index] = second;
            carry = u64::from(first_carry || second_carry);
        }
        result
    }

    /// Subtract `other`; the caller must guarantee self >= other.
    fn subtract(&self, other: &Self) -> Self {
        let mut result = Self::zero();
        let mut borrow = 0u64;
        for index in 0..FMA_WIDE_LIMBS {
            let (first, first_borrow) = self.0[index].overflowing_sub(other.0[index]);
            let (second, second_borrow) = first.overflowing_sub(borrow);
            result.0[index] = second;
            borrow = u64::from(first_borrow || second_borrow);
        }
        result
    }

    fn highest_bit(&self) -> Option<usize> {
        for index in (0..FMA_WIDE_LIMBS).rev() {
            let word = self.0[index];
            if word != 0 {
                return Some(index * 64 + (63 - word.leading_zeros() as usize));
            }
        }
        None
    }

    fn bit(&self, index: usize) -> bool {
        let word = index / 64;
        word < FMA_WIDE_LIMBS && ((self.0[word] >> (index % 64)) & 1) != 0
    }

    /// Return true when any represented bit below `end_exclusive` is set.
    fn any_bits_below(&self, end_exclusive: usize) -> bool {
        let full_words = (end_exclusive / 64).min(FMA_WIDE_LIMBS);
        if self.0[..full_words].iter().any(|word| *word != 0) {
            return true;
        }
        let remaining = end_exclusive % 64;
        if remaining != 0 && full_words < FMA_WIDE_LIMBS {
            let mask = (1u64 << remaining) - 1;
            return (self.0[full_words] & mask) != 0;
        }
        false
    }

    /// Extract up to 64 bits beginning at an arbitrary bit offset.
    fn extract_u64(&self, start: usize, count: u32) -> u64 {
        debug_assert!(count <= 64);
        let mut result = 0u64;
        for bit_index in 0..count as usize {
            if self.bit(start + bit_index) {
                result |= 1u64 << bit_index;
            }
        }
        result
    }

    /// Round self / 2^shift to an integer using nearest, ties-to-even.
    /// The requested result width is bounded by the target FP precision.
    fn round_shifted(&self, shift: usize, result_bits: u32) -> (u64, bool) {
        let mut quotient = self.extract_u64(shift, result_bits);
        if shift == 0 {
            return (quotient, false);
        }
        let guard = self.bit(shift - 1);
        let sticky = shift > 1 && self.any_bits_below(shift - 1);
        let inexact = guard || sticky;
        if guard && (sticky || (quotient & 1) != 0) {
            quotient += 1;
        }
        (quotient, inexact)
    }
}

/// Shared exact arithmetic for scalar FMADD and FMSUB. When
/// `negate_product` is false this computes `(lhs * rhs) + addend`; when true
/// it computes `addend - (lhs * rhs)`. The exact product and addend are
/// aligned in a fixed-width integer accumulator and rounded only once.
///
/// Only FPCR == 0 (round-to-nearest, ties-to-even; FZ/DN/traps disabled) is
/// supported. NaN/Infinity and non-default FPCR modes fail closed. The
/// runtime path uses integer arithmetic only; it does not call host FMA.
pub(crate) fn scalar_fma(
    lhs: u64,
    rhs: u64,
    addend: u64,
    element_bits: u32,
    fpcr: u32,
) -> Result<(u64, u32), ScalarFmaError> {
    scalar_fma_with_signs(lhs, rhs, addend, element_bits, fpcr, false, false)
}

/// Compute `addend - (lhs * rhs)` as one fused operation for finite
/// binary32/binary64 operands. A64 FMSUB negates one multiplicand before
/// adding the third operand; it does not negate the addend.
pub(crate) fn scalar_fmsub(
    lhs: u64,
    rhs: u64,
    addend: u64,
    element_bits: u32,
    fpcr: u32,
) -> Result<(u64, u32), ScalarFmaError> {
    scalar_fma_with_signs(lhs, rhs, addend, element_bits, fpcr, true, false)
}

/// Compute `-(lhs * rhs) - addend` as one fused operation. A64 FNMADD
/// negates both one multiplicand and the addend before the fused addition.
pub(crate) fn scalar_fnmadd(
    lhs: u64,
    rhs: u64,
    addend: u64,
    element_bits: u32,
    fpcr: u32,
) -> Result<(u64, u32), ScalarFmaError> {
    scalar_fma_with_signs(lhs, rhs, addend, element_bits, fpcr, true, true)
}

/// Compute the fused scalar product minus addend by negating only the addend.
/// This matches the A64 FNMSUB operation and rounds the exact result once.
pub(crate) fn scalar_fnmsub(
    lhs: u64,
    rhs: u64,
    addend: u64,
    element_bits: u32,
    fpcr: u32,
) -> Result<(u64, u32), ScalarFmaError> {
    let sign_mask = match element_bits {
        32 => 1u64 << 31,
        64 => 1u64 << 63,
        _ => return Err(ScalarFmaError::UnsupportedElementWidth),
    };
    scalar_fma(lhs, rhs, addend ^ sign_mask, element_bits, fpcr)
}


/// Errors for the bounded scalar square-root implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarSqrtError {
    UnsupportedElementWidth,
    UnsupportedFpcr,
    NonFiniteOperand,
    NegativeOperand,
    ArithmeticRange,
}

/// Integer square root, rounded down. Newton iteration starts from a power
/// of two above the root and converges monotonically without FP instructions.
fn integer_sqrt_u128(value: u128) -> u128 {
    if value < 2 {
        return value;
    }
    let bit_length = 128 - value.leading_zeros();
    let mut estimate = 1u128 << ((bit_length + 1) / 2);
    loop {
        let next = (estimate + value / estimate) / 2;
        if next >= estimate {
            return estimate;
        }
        estimate = next;
    }
}

/// Compute the correctly rounded square root of a finite nonnegative
/// binary32/binary64 operand using integer arithmetic only.
///
/// Since the square root of the smallest positive binary32/binary64
/// subnormal is still a normal result, the result path needs only normal
/// exponent encoding. A scaled integer radicand yields the target significand;
/// its exact remainder determines nearest-even rounding and FPSR.IXC.
pub(crate) fn scalar_sqrt(
    operand: u64,
    element_bits: u32,
    fpcr: u32,
) -> Result<(u64, u32), ScalarSqrtError> {
    if fpcr != 0 {
        return Err(ScalarSqrtError::UnsupportedFpcr);
    }
    let (fraction_bits, exponent_bits, bias, minimum_exponent, maximum_exponent) =
        match element_bits {
            32 => (23u32, 8u32, 127i32, -126i32, 127i32),
            64 => (52u32, 11u32, 1023i32, -1022i32, 1023i32),
            _ => return Err(ScalarSqrtError::UnsupportedElementWidth),
        };
    let sign_mask = 1u64 << (element_bits - 1);
    let fraction_mask = (1u64 << fraction_bits) - 1;
    let exponent_mask = (1u64 << exponent_bits) - 1;
    let operand_mask = if element_bits == 64 { u64::MAX } else { (1u64 << element_bits) - 1 };
    let operand = operand & operand_mask;
    let negative = operand & sign_mask != 0;
    let magnitude_bits = operand & !sign_mask;
    let exponent_field = (magnitude_bits >> fraction_bits) & exponent_mask;
    let fraction = magnitude_bits & fraction_mask;

    if exponent_field == exponent_mask {
        return Err(ScalarSqrtError::NonFiniteOperand);
    }
    if magnitude_bits == 0 {
        // IEEE-754 preserves the sign of zero through square root.
        return Ok((operand, 0));
    }
    if negative {
        // Negative finite nonzero inputs require the complete invalid-operation
        // result/exception policy, which this bounded path does not model.
        return Err(ScalarSqrtError::NegativeOperand);
    }

    let minimum_subnormal_exponent = minimum_exponent - fraction_bits as i32;
    let (significand, exponent2) = if exponent_field == 0 {
        (fraction, minimum_subnormal_exponent)
    } else {
        (
            (1u64 << fraction_bits) | fraction,
            exponent_field as i32 - bias - fraction_bits as i32,
        )
    };
    if significand == 0 {
        return Ok((0, 0));
    }

    let highest_significand_bit = (63 - significand.leading_zeros()) as i32;
    let input_exponent = exponent2 + highest_significand_bit;
    let mut result_exponent = input_exponent.div_euclid(2);

    // Scale sqrt(x) so the result has fraction_bits + 1 significant bits:
    // sqrt(significand * 2^exponent2) * 2^(fraction_bits-result_exponent).
    let shift = exponent2 + 2 * (fraction_bits as i32 - result_exponent);
    if !(0..128).contains(&shift) {
        return Err(ScalarSqrtError::ArithmeticRange);
    }
    let wide_significand = u128::from(significand);
    let shift = shift as u32;
    if wide_significand > (u128::MAX >> shift) {
        return Err(ScalarSqrtError::ArithmeticRange);
    }
    let radicand = wide_significand << shift;
    let mut rounded_significand = integer_sqrt_u128(radicand);
    let remainder = radicand - rounded_significand * rounded_significand;
    let inexact = remainder != 0;

    // Compare sqrt(radicand) to floor(sqrt(radicand)) + 1/2:
    // the midpoint square is root^2 + root + 1/4. Since radicand is integral,
    // rounding up is required exactly when remainder > root; ties are impossible.
    if remainder > rounded_significand {
        rounded_significand += 1;
    }

    let precision = fraction_bits + 1;
    if rounded_significand == (1u128 << precision) {
        rounded_significand >>= 1;
        result_exponent += 1;
    }
    if result_exponent < minimum_exponent || result_exponent > maximum_exponent {
        return Err(ScalarSqrtError::ArithmeticRange);
    }

    let result_exponent_field = (result_exponent + bias) as u64;
    let result_fraction = rounded_significand as u64 & fraction_mask;
    let result = (result_exponent_field << fraction_bits) | result_fraction;
    let exception_flags = if inexact { 1 << 4 } else { 0 }; // FPSR.IXC
    Ok((result, exception_flags))
}

fn scalar_fma_with_signs(
    lhs: u64,
    rhs: u64,
    addend: u64,
    element_bits: u32,
    fpcr: u32,
    negate_product: bool,
    negate_addend: bool,
) -> Result<(u64, u32), ScalarFmaError> {
    if fpcr != 0 {
        return Err(ScalarFmaError::UnsupportedFpcr);
    }
    let (fraction_bits, exponent_bits, bias, minimum_exponent, maximum_exponent) =
        match element_bits {
            32 => (23u32, 8u32, 127i32, -126i32, 127i32),
            64 => (52u32, 11u32, 1023i32, -1022i32, 1023i32),
            _ => return Err(ScalarFmaError::UnsupportedElementWidth),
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
    let addend = addend & operand_mask;

    let lhs_exponent = (lhs >> fraction_bits) & exponent_mask;
    let rhs_exponent = (rhs >> fraction_bits) & exponent_mask;
    let addend_exponent = (addend >> fraction_bits) & exponent_mask;
    let lhs_fraction = lhs & fraction_mask;
    let rhs_fraction = rhs & fraction_mask;
    let addend_fraction = addend & fraction_mask;
    if lhs_exponent == exponent_mask
        || rhs_exponent == exponent_mask
        || addend_exponent == exponent_mask
    {
        return Err(ScalarFmaError::NonFiniteOperand);
    }

    let minimum_subnormal_exponent = minimum_exponent - fraction_bits as i32;
    let unpack = |exponent: u64, fraction: u64| -> (u128, i32) {
        if exponent == 0 {
            (u128::from(fraction), minimum_subnormal_exponent)
        } else {
            (
                u128::from((1u64 << fraction_bits) | fraction),
                exponent as i32 - bias - fraction_bits as i32,
            )
        }
    };
    let (lhs_significand, lhs_exponent2) = unpack(lhs_exponent, lhs_fraction);
    let (rhs_significand, rhs_exponent2) = unpack(rhs_exponent, rhs_fraction);
    let (addend_significand, addend_exponent2) = unpack(addend_exponent, addend_fraction);
    let product_sign_negative = (((lhs ^ rhs) & sign_mask) != 0) ^ negate_product;
    let addend_sign_negative = ((addend & sign_mask) != 0) ^ negate_addend;
    let product_is_zero = lhs_significand == 0 || rhs_significand == 0;
    let addend_is_zero = addend_significand == 0;

    let exact_product = lhs_significand * rhs_significand;
    let product_exponent2 = lhs_exponent2 + rhs_exponent2;
    let product = if exact_product == 0 {
        FmaWide::zero()
    } else {
        FmaWide::from_shifted_u128(
            exact_product,
            (product_exponent2 - FMA_LOWEST_EXPONENT) as usize,
        )
    };
    let addend_wide = if addend_significand == 0 {
        FmaWide::zero()
    } else {
        FmaWide::from_shifted_u128(
            addend_significand,
            (addend_exponent2 - FMA_LOWEST_EXPONENT) as usize,
        )
    };

    let (magnitude, result_negative) = if product_sign_negative == addend_sign_negative {
        (product.add(&addend_wide), product_sign_negative)
    } else {
        match product.compare(&addend_wide) {
            core::cmp::Ordering::Greater => {
                (product.subtract(&addend_wide), product_sign_negative)
            }
            core::cmp::Ordering::Less => {
                (addend_wide.subtract(&product), addend_sign_negative)
            }
            core::cmp::Ordering::Equal => {
                // Exact cancellation produces +0 under round-to-nearest.
                // If both terms are signed zero with the same sign, retain it.
                let negative_zero = product_is_zero
                    && addend_is_zero
                    && product_sign_negative
                    && addend_sign_negative;
                return Ok((if negative_zero { sign_mask } else { 0 }, 0));
            }
        }
    };

    let Some(highest_bit) = magnitude.highest_bit() else {
        let negative_zero = product_is_zero
            && addend_is_zero
            && product_sign_negative
            && addend_sign_negative;
        return Ok((if negative_zero { sign_mask } else { 0 }, 0));
    };
    let bit_length = highest_bit + 1;
    let mut result_exponent = FMA_LOWEST_EXPONENT + highest_bit as i32;
    let precision = fraction_bits + 1;
    let sign = if result_negative { sign_mask } else { 0 };
    let mut exception_flags = 0u32;

    if result_exponent < minimum_exponent {
        // Round directly to units of the least subnormal. This avoids
        // double-rounding at the normal/subnormal boundary.
        let shift = (minimum_subnormal_exponent - FMA_LOWEST_EXPONENT) as usize;
        let (fraction, inexact) = magnitude.round_shifted(shift, fraction_bits + 1);
        if inexact {
            exception_flags |= (1 << 3) | (1 << 4); // FPSR.UFC | FPSR.IXC
        }
        return Ok((sign | fraction, exception_flags));
    }

    let shift = bit_length - precision as usize;
    let (mut significand, inexact) = magnitude.round_shifted(shift, precision);
    if inexact {
        exception_flags |= 1 << 4; // FPSR.IXC
    }
    if significand == (1u64 << precision) {
        significand >>= 1;
        result_exponent += 1;
    }
    if result_exponent > maximum_exponent {
        return Ok((
            sign | (exponent_mask << fraction_bits),
            exception_flags | (1 << 2) | (1 << 4), // FPSR.OFC | FPSR.IXC
        ));
    }
    let exponent_field = (result_exponent + bias) as u64;
    let fraction = significand & fraction_mask;
    Ok((
        sign | (exponent_field << fraction_bits) | fraction,
        exception_flags,
    ))
}



/// Expand the architectural 8-bit A64 floating-point immediate into an exact
/// binary32 or binary64 scalar bit pattern. The implementation is integer-only.
pub(crate) fn scalar_fmov_immediate(
    immediate: u8,
    element_bits: u32,
) -> Option<u64> {
    let (exponent_bits, fraction_bits) = match element_bits {
        32 => (8u32, 23u32),
        64 => (11u32, 52u32),
        _ => return None,
    };
    let sign = u64::from(immediate >> 7);
    let b6 = u64::from((immediate >> 6) & 1);
    let exponent_high = (1 - b6) << (exponent_bits - 1);
    let replicated = if b6 == 0 {
        0
    } else {
        ((1u64 << (exponent_bits - 3)) - 1) << 2
    };
    let exponent_low = u64::from((immediate >> 4) & 0x3);
    let exponent = exponent_high | replicated | exponent_low;
    let fraction = u64::from(immediate & 0x0f) << (fraction_bits - 4);
    Some(
        (sign << (exponent_bits + fraction_bits))
            | (exponent << fraction_bits)
            | fraction,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarMinMaxError {
    UnsupportedElementWidth,
    UnsupportedFpcr,
    NonFiniteOperand,
}

/// Scalar FMAX/FMIN over finite values and signed infinities, using encoded
/// ordering only. NaNs and non-default FPCR modes fail closed until their
/// full propagation and exception semantics are implemented.
pub(crate) fn scalar_min_max(
    lhs: u64,
    rhs: u64,
    element_bits: u32,
    fpcr: u32,
    maximum: bool,
) -> Result<u64, ScalarMinMaxError> {
    if fpcr != 0 {
        return Err(ScalarMinMaxError::UnsupportedFpcr);
    }
    let (fraction_bits, exponent_bits) = match element_bits {
        32 => (23u32, 8u32),
        64 => (52u32, 11u32),
        _ => return Err(ScalarMinMaxError::UnsupportedElementWidth),
    };
    let sign_mask = 1u64 << (element_bits - 1);
    let fraction_mask = (1u64 << fraction_bits) - 1;
    let exponent_mask = (1u64 << exponent_bits) - 1;
    let operand_mask = if element_bits == 64 {
        u64::MAX
    } else {
        (1u64 << element_bits) - 1
    };
    let lhs = lhs & operand_mask;
    let rhs = rhs & operand_mask;
    let lhs_exponent = (lhs >> fraction_bits) & exponent_mask;
    let rhs_exponent = (rhs >> fraction_bits) & exponent_mask;
    let lhs_fraction = lhs & fraction_mask;
    let rhs_fraction = rhs & fraction_mask;
    if (lhs_exponent == exponent_mask && lhs_fraction != 0)
        || (rhs_exponent == exponent_mask && rhs_fraction != 0)
    {
        return Err(ScalarMinMaxError::NonFiniteOperand);
    }

    let lhs_magnitude = lhs & !sign_mask;
    let rhs_magnitude = rhs & !sign_mask;
    let lhs_negative = lhs & sign_mask != 0;
    let rhs_negative = rhs & sign_mask != 0;

    if lhs_magnitude == 0 && rhs_magnitude == 0 {
        // With default FPCR.AH=0, maximum chooses +0 and minimum chooses -0.
        return Ok(if maximum {
            lhs & rhs
        } else {
            lhs | rhs
        });
    }

    let ordering = if lhs_negative != rhs_negative {
        if lhs_negative {
            core::cmp::Ordering::Less
        } else {
            core::cmp::Ordering::Greater
        }
    } else {
        let magnitude_ordering = lhs_magnitude.cmp(&rhs_magnitude);
        if lhs_negative {
            magnitude_ordering.reverse()
        } else {
            magnitude_ordering
        }
    };

    Ok(match (maximum, ordering) {
        (true, core::cmp::Ordering::Less) | (false, core::cmp::Ordering::Greater) => rhs,
        _ => lhs,
    })
}

/// Scalar FMAXNM/FMINNM: if exactly one operand is NaN, select the numeric
/// operand and raise IOC only when the NaN is signaling. Both-NaN propagation
/// remains fail-closed until its payload/default-NaN rules are modeled.
pub(crate) fn scalar_min_max_number(
    lhs: u64,
    rhs: u64,
    element_bits: u32,
    fpcr: u32,
    maximum: bool,
) -> Result<(u64, u32), ScalarMinMaxError> {
    if fpcr != 0 {
        return Err(ScalarMinMaxError::UnsupportedFpcr);
    }
    let (fraction_bits, exponent_bits) = match element_bits {
        32 => (23u32, 8u32),
        64 => (52u32, 11u32),
        _ => return Err(ScalarMinMaxError::UnsupportedElementWidth),
    };
    let operand_mask = if element_bits == 64 {
        u64::MAX
    } else {
        (1u64 << element_bits) - 1
    };
    let lhs = lhs & operand_mask;
    let rhs = rhs & operand_mask;
    let exponent_mask = (1u64 << exponent_bits) - 1;
    let fraction_mask = (1u64 << fraction_bits) - 1;
    let lhs_exponent = (lhs >> fraction_bits) & exponent_mask;
    let rhs_exponent = (rhs >> fraction_bits) & exponent_mask;
    let lhs_fraction = lhs & fraction_mask;
    let rhs_fraction = rhs & fraction_mask;
    let lhs_nan = lhs_exponent == exponent_mask && lhs_fraction != 0;
    let rhs_nan = rhs_exponent == exponent_mask && rhs_fraction != 0;

    if lhs_nan && rhs_nan {
        return Err(ScalarMinMaxError::NonFiniteOperand);
    }
    if lhs_nan || rhs_nan {
        let nan_fraction = if lhs_nan { lhs_fraction } else { rhs_fraction };
        let quiet_bit = 1u64 << (fraction_bits - 1);
        let signaling = nan_fraction & quiet_bit == 0;
        return Ok((
            if lhs_nan { rhs } else { lhs },
            if signaling { 1 } else { 0 }, // FPSR.IOC
        ));
    }

    scalar_min_max(lhs, rhs, element_bits, fpcr, maximum)
        .map(|result| (result, 0))
}

/// Errors for bounded scalar signed/unsigned integer-to-floating conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarIntToFpError {
    UnsupportedIntegerWidth,
    UnsupportedElementWidth,
    UnsupportedFpcr,
}

/// Convert a 32-bit or 64-bit integer to IEEE-754 binary32/binary64.
///
/// Runtime conversion is integer-only and supports all four FPCR.RMode values.
/// Flush, default-NaN and exception-trap control bits remain fail-closed. The returned status contains FPSR.IXC
/// when discarded integer precision makes the result inexact.
pub(crate) fn scalar_int_to_fp(
    value: u64,
    integer_bits: u32,
    signed: bool,
    element_bits: u32,
    fpcr: u32,
) -> Result<(u64, u32), ScalarIntToFpError> {
    // FPCR.RMode[23:22] is supported; all other control bits remain fail-closed.
    if fpcr & !(3 << 22) != 0 {
        return Err(ScalarIntToFpError::UnsupportedFpcr);
    }
    let rounding_mode = (fpcr >> 22) & 3;

    let (fraction_bits, exponent_bias) = match element_bits {
        32 => (23u32, 127u32),
        64 => (52u32, 1023u32),
        _ => return Err(ScalarIntToFpError::UnsupportedElementWidth),
    };

    let (magnitude, negative) = match (integer_bits, signed) {
        (32, true) => {
            let integer = value as u32 as i32;
            (u64::from(integer.unsigned_abs()), integer < 0)
        }
        (64, true) => {
            let integer = value as i64;
            (integer.unsigned_abs(), integer < 0)
        }
        (32, false) => (u64::from(value as u32), false),
        (64, false) => (value, false),
        _ => return Err(ScalarIntToFpError::UnsupportedIntegerWidth),
    };

    if magnitude == 0 {
        return Ok((0, 0));
    }

    let precision = fraction_bits + 1;
    let bit_length = 64 - magnitude.leading_zeros();
    let mut exponent = bit_length - 1;
    let mut significand;
    let mut fpsr_flags = 0u32;

    if bit_length <= precision {
        significand = magnitude << (precision - bit_length);
    } else {
        let shift = bit_length - precision;
        // For 64-bit source integers and binary32/binary64 destinations,
        // shift is at most 40, so these masks and shifts are well-defined.
        let retained = magnitude >> shift;
        let discarded_mask = (1u64 << shift) - 1;
        let discarded = magnitude & discarded_mask;
        if discarded != 0 {
            fpsr_flags |= 1 << 4; // FPSR.IXC
        }

        let halfway = 1u64 << (shift - 1);
        let inexact = discarded != 0;
        let round_up = match rounding_mode {
            0 => discarded > halfway || (discarded == halfway && (retained & 1) != 0),
            1 => !negative && inexact, // toward +infinity
            2 => negative && inexact,  // toward -infinity
            3 => false,                // toward zero
            _ => unreachable!(),
        };
        significand = retained + u64::from(round_up);

        if significand == (1u64 << precision) {
            significand >>= 1;
            exponent += 1;
        }
    }

    let sign = if negative { 1u64 << (element_bits - 1) } else { 0 };
    let exponent_field = u64::from(exponent + exponent_bias);
    let fraction_mask = (1u64 << fraction_bits) - 1;
    let result = sign | (exponent_field << fraction_bits) | (significand & fraction_mask);
    Ok((result, fpsr_flags))
}

/// Errors for the bounded scalar floating-point-to-integer conversion path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarFpToIntError {
    UnsupportedElementWidth,
    UnsupportedIntegerWidth,
    UnsupportedFpcr,
    NonFiniteOperand,
    OutOfRange,
}

/// Fixed rounding modes used by scalar floating-point-to-integer instructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarFpToIntRounding {
    TowardZero,
    TowardPositiveInfinity,
    TowardNegativeInfinity,
    NearestTiesEven,
    NearestTiesAway,
}

/// Convert a finite binary32/binary64 scalar to a 32-bit or 64-bit integer
/// using the instruction's fixed round-toward-zero behavior.
pub(crate) fn scalar_fp_to_int(
    value: u64,
    element_bits: u32,
    integer_bits: u32,
    signed: bool,
    fpcr: u32,
) -> Result<(u64, u32), ScalarFpToIntError> {
    scalar_fp_to_int_with_rounding(
        value,
        element_bits,
        integer_bits,
        signed,
        ScalarFpToIntRounding::TowardZero,
        fpcr,
    )
}

/// Convert a finite binary32/binary64 scalar using an instruction-defined
/// integer rounding mode. FPCR.RMode is accepted but ignored because FCVT*
/// instructions select their rounding mode in the opcode. Other FPCR controls
/// remain fail-closed until flush, default-NaN and trap semantics are modeled.
///
/// In-range fractional values accumulate FPSR.IXC. Non-finite and out-of-range
/// operands fail closed transactionally; architectural saturation/IOC for
/// those cases is intentionally not approximated here.
pub(crate) fn scalar_fp_to_int_with_rounding(
    value: u64,
    element_bits: u32,
    integer_bits: u32,
    signed: bool,
    rounding: ScalarFpToIntRounding,
    fpcr: u32,
) -> Result<(u64, u32), ScalarFpToIntError> {
    if fpcr & !(3 << 22) != 0 {
        return Err(ScalarFpToIntError::UnsupportedFpcr);
    }

    let (fraction_bits, exponent_bits, exponent_bias, minimum_exponent) =
        match element_bits {
            32 => (23u32, 8u32, 127i32, -126i32),
            64 => (52u32, 11u32, 1023i32, -1022i32),
            _ => return Err(ScalarFpToIntError::UnsupportedElementWidth),
        };
    if integer_bits != 32 && integer_bits != 64 {
        return Err(ScalarFpToIntError::UnsupportedIntegerWidth);
    }

    let operand_mask = if element_bits == 32 {
        u64::from(u32::MAX)
    } else {
        u64::MAX
    };
    let raw = value & operand_mask;
    let negative = raw & (1u64 << (element_bits - 1)) != 0;
    let exponent_mask = (1u64 << exponent_bits) - 1;
    let fraction_mask = (1u64 << fraction_bits) - 1;
    let exponent = (raw >> fraction_bits) & exponent_mask;
    let fraction = raw & fraction_mask;

    if exponent == exponent_mask {
        return Err(ScalarFpToIntError::NonFiniteOperand);
    }

    let (significand, exponent2) = if exponent == 0 {
        (fraction, minimum_exponent - fraction_bits as i32)
    } else {
        (
            (1u64 << fraction_bits) | fraction,
            exponent as i32 - exponent_bias - fraction_bits as i32,
        )
    };

    // Both positive and negative zero convert exactly to integer zero.
    if significand == 0 {
        return Ok((0, 0));
    }

    let (integer_magnitude, inexact, round_up) = if exponent2 >= 0 {
        let shift = exponent2 as u32;
        let bit_length = 64 - significand.leading_zeros();
        if shift >= 64 || bit_length + shift > 64 {
            return Err(ScalarFpToIntError::OutOfRange);
        }
        (significand << shift, false, false)
    } else {
        let shift = exponent2.unsigned_abs();
        let (magnitude, remainder, halfway) = if shift > 64 {
            // A binary32/binary64 significand is at most 53 bits, so a
            // fractional value with this shift is strictly below one half.
            (0, significand, None)
        } else if shift == 64 {
            (0, significand, Some(1u64 << 63))
        } else {
            let discarded_mask = (1u64 << shift) - 1;
            (
                significand >> shift,
                significand & discarded_mask,
                Some(1u64 << (shift - 1)),
            )
        };
        let inexact = remainder != 0;
        let round_up = match (rounding, halfway) {
            (ScalarFpToIntRounding::TowardZero, _) => false,
            (ScalarFpToIntRounding::TowardPositiveInfinity, _) => !negative && inexact,
            (ScalarFpToIntRounding::TowardNegativeInfinity, _) => negative && inexact,
            (ScalarFpToIntRounding::NearestTiesEven, Some(half)) => {
                remainder > half || (remainder == half && (magnitude & 1) != 0)
            }
            (ScalarFpToIntRounding::NearestTiesEven, None) => false,
            (ScalarFpToIntRounding::NearestTiesAway, Some(half)) => remainder >= half,
            (ScalarFpToIntRounding::NearestTiesAway, None) => false,
        };
        (magnitude, inexact, round_up)
    };

    let magnitude = if round_up {
        integer_magnitude.checked_add(1).ok_or(ScalarFpToIntError::OutOfRange)?
    } else {
        integer_magnitude
    };

    let destination_mask = if integer_bits == 64 {
        u64::MAX
    } else {
        u64::from(u32::MAX)
    };
    let result = if signed {
        let negative_limit = 1u64 << (integer_bits - 1);
        let positive_limit = negative_limit - 1;
        if negative {
            if magnitude > negative_limit {
                return Err(ScalarFpToIntError::OutOfRange);
            }
            0u64.wrapping_sub(magnitude) & destination_mask
        } else {
            if magnitude > positive_limit {
                return Err(ScalarFpToIntError::OutOfRange);
            }
            magnitude
        }
    } else {
        if (negative && magnitude != 0) || magnitude > destination_mask {
            return Err(ScalarFpToIntError::OutOfRange);
        }
        magnitude
    };

    Ok((result, if inexact { 1 << 4 } else { 0 }))
}

/// Round a scalar IEEE-754 value to an integral floating-point value.
///
/// The rounding mode is selected by the instruction or, for FRINTI/FRINTX,
/// decoded from FPCR.RMode by the caller. All runtime work is integer-only.
/// FRINTX requests FPSR.IXC reporting; the other FRINT variants suppress IXC.
/// Infinities pass through unchanged. NaNs and non-default FPCR controls
/// outside RMode fail closed until their full propagation/trap behavior exists.
pub(crate) fn scalar_round_to_integral(
    value: u64,
    element_bits: u32,
    rounding: ScalarFpToIntRounding,
    fpcr: u32,
    signal_inexact: bool,
) -> Result<(u64, u32), ScalarFpToIntError> {
    if fpcr & !(3 << 22) != 0 {
        return Err(ScalarFpToIntError::UnsupportedFpcr);
    }

    let (fraction_bits, exponent_bits, bias) = match element_bits {
        32 => (23u32, 8u32, 127i32),
        64 => (52u32, 11u32, 1023i32),
        _ => return Err(ScalarFpToIntError::UnsupportedElementWidth),
    };
    let operand_mask = if element_bits == 32 {
        u64::from(u32::MAX)
    } else {
        u64::MAX
    };
    let raw = value & operand_mask;
    let sign_mask = 1u64 << (element_bits - 1);
    let negative = raw & sign_mask != 0;
    let exponent_mask = (1u64 << exponent_bits) - 1;
    let fraction_mask = (1u64 << fraction_bits) - 1;
    let exponent = (raw >> fraction_bits) & exponent_mask;
    let fraction = raw & fraction_mask;

    if exponent == exponent_mask {
        if fraction == 0 {
            return Ok((raw, 0)); // Infinities are already integral.
        }
        return Err(ScalarFpToIntError::NonFiniteOperand);
    }

    // Once the unbiased exponent reaches the fraction width, every
    // representable value is already an integer. Preserve its exact bits.
    if exponent != 0 && exponent as i32 - bias >= fraction_bits as i32 {
        return Ok((raw, 0));
    }

    // Values that still have a fractional field are strictly inside the
    // signed 64-bit range, so the existing bounded conversion core is exact
    // for the integer magnitude after the selected rounding operation.
    let (integer, exception_flags) = scalar_fp_to_int_with_rounding(
        raw,
        element_bits,
        64,
        true,
        rounding,
        fpcr,
    )?;
    let (mut result, _) = scalar_int_to_fp(integer, 64, true, element_bits, 0)
        .map_err(|_| ScalarFpToIntError::UnsupportedFpcr)?;

    // IEEE round-to-integral preserves the sign when a negative fractional
    // input rounds to zero, yielding -0 rather than +0.
    if integer == 0 && negative {
        result |= sign_mask;
    }
    Ok((
        result,
        if signal_inexact { exception_flags } else { 0 },
    ))
}

/// Errors for scalar binary32/binary64 precision conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarPrecisionConvertError {
    UnsupportedElementWidth,
    UnsupportedFpcr,
    NonFiniteOperand,
}

/// Convert a scalar between IEEE-754 binary32 and binary64 using integer
/// significands only. Binary32-to-binary64 widening is exact. Binary64-to-
/// binary32 narrowing honors FPCR.RMode and accumulates IXC, UFC and OFC.
///
/// NaNs and FPCR controls other than RMode fail closed until NaN payload,
/// default-NaN, flush-to-zero and synchronous trap semantics are modeled.
pub(crate) fn scalar_convert_precision(
    value: u64,
    source_bits: u32,
    destination_bits: u32,
    fpcr: u32,
) -> Result<(u64, u32), ScalarPrecisionConvertError> {
    if fpcr & !(3 << 22) != 0 {
        return Err(ScalarPrecisionConvertError::UnsupportedFpcr);
    }
    if !matches!((source_bits, destination_bits), (32, 64) | (64, 32)) {
        return Err(ScalarPrecisionConvertError::UnsupportedElementWidth);
    }

    if source_bits == 32 {
        let raw = value & u64::from(u32::MAX);
        let sign = (raw >> 31) << 63;
        let exponent = (raw >> 23) & 0xff;
        let fraction = raw & 0x7f_ffff;
        if exponent == 0xff {
            if fraction != 0 {
                return Err(ScalarPrecisionConvertError::NonFiniteOperand);
            }
            return Ok((sign | (0x7ffu64 << 52), 0));
        }
        if exponent == 0 && fraction == 0 {
            return Ok((sign, 0));
        }

        let (significand, top_exponent) = if exponent == 0 {
            let bit_length = 64 - fraction.leading_zeros();
            (fraction << (53 - bit_length), bit_length as i32 - 1 - 149)
        } else {
            (
                ((1u64 << 23) | fraction) << (52 - 23),
                exponent as i32 - 127,
            )
        };
        let exponent_field = (top_exponent + 1023) as u64;
        let fraction_field = significand & ((1u64 << 52) - 1);
        return Ok((sign | (exponent_field << 52) | fraction_field, 0));
    }

    // Binary64 -> binary32.
    let raw = value;
    let sign_bit = raw >> 63 != 0;
    let sign = if sign_bit { 1u32 << 31 } else { 0 };
    let exponent = (raw >> 52) & 0x7ff;
    let fraction = raw & ((1u64 << 52) - 1);
    if exponent == 0x7ff {
        if fraction != 0 {
            return Err(ScalarPrecisionConvertError::NonFiniteOperand);
        }
        return Ok((u64::from(sign | 0x7f80_0000), 0));
    }
    if exponent == 0 && fraction == 0 {
        return Ok((u64::from(sign), 0));
    }

    let (significand, exponent2) = if exponent == 0 {
        (u128::from(fraction), -1022 - 52)
    } else {
        (
            u128::from((1u64 << 52) | fraction),
            exponent as i32 - 1023 - 52,
        )
    };
    let bit_length = 128 - significand.leading_zeros();
    let mut top_exponent = exponent2 + bit_length as i32 - 1;
    let rounding_mode = (fpcr >> 22) & 3;

    fn should_round_up(
        negative: bool,
        rounding_mode: u32,
        remainder: u128,
        halfway: Option<u128>,
        retained_lsb: bool,
    ) -> bool {
        let inexact = remainder != 0;
        match rounding_mode {
            0 => match halfway {
                Some(half) => remainder > half || (remainder == half && retained_lsb),
                None => false,
            },
            1 => !negative && inexact,
            2 => negative && inexact,
            3 => false,
            _ => unreachable!(),
        }
    }

    fn overflow_to_binary32(sign: u32, negative: bool, rounding_mode: u32) -> u64 {
        let infinity = match rounding_mode {
            0 => true,
            1 => !negative,
            2 => negative,
            3 => false,
            _ => unreachable!(),
        };
        if infinity {
            u64::from(sign | 0x7f80_0000)
        } else {
            u64::from(sign | 0x7f7f_ffff)
        }
    }

    if top_exponent > 127 {
        return Ok((
            overflow_to_binary32(sign, sign_bit, rounding_mode),
            (1 << 2) | (1 << 4), // FPSR.OFC | FPSR.IXC
        ));
    }

    if top_exponent >= -126 {
        // Normalize to binary32's 24-bit precision.
        let shift = bit_length.saturating_sub(24);
        let (mut retained, remainder, halfway) = if shift == 0 {
            (significand << (24 - bit_length), 0u128, None)
        } else {
            let retained = significand >> shift;
            let mask = (1u128 << shift) - 1;
            (
                retained,
                significand & mask,
                Some(1u128 << (shift - 1)),
            )
        };
        let inexact = remainder != 0;
        if should_round_up(
            sign_bit,
            rounding_mode,
            remainder,
            halfway,
            retained & 1 != 0,
        ) {
            retained += 1;
        }
        if retained == (1u128 << 24) {
            retained >>= 1;
            top_exponent += 1;
        }
        if top_exponent > 127 {
            return Ok((
                overflow_to_binary32(sign, sign_bit, rounding_mode),
                (1 << 2) | (1 << 4), // FPSR.OFC | FPSR.IXC
            ));
        }
        let exponent_field = (top_exponent + 127) as u32;
        let fraction_field = (retained as u32) & 0x7f_ffff;
        return Ok((
            u64::from(sign | (exponent_field << 23) | fraction_field),
            if inexact { 1 << 4 } else { 0 }, // FPSR.IXC
        ));
    }

    // Tiny results are rounded in units of the binary32 least subnormal (2^-149).
    let scale = exponent2 + 149;
    let (retained, remainder, halfway) = if scale >= 0 {
        let shift = scale as u32;
        if shift >= 128 {
            return Err(ScalarPrecisionConvertError::UnsupportedElementWidth);
        }
        (significand << shift, 0u128, None)
    } else {
        let shift = scale.unsigned_abs();
        if shift > 128 {
            (0, significand, None)
        } else if shift == 128 {
            (0, significand, Some(1u128 << 127))
        } else {
            let mask = (1u128 << shift) - 1;
            (
                significand >> shift,
                significand & mask,
                Some(1u128 << (shift - 1)),
            )
        }
    };
    let inexact = remainder != 0;
    let round_up = should_round_up(
        sign_bit,
        rounding_mode,
        remainder,
        halfway,
        retained & 1 != 0,
    );
    let rounded = retained + u128::from(round_up);
    if rounded > (1u128 << 23) {
        return Err(ScalarPrecisionConvertError::UnsupportedElementWidth);
    }
    let result = if rounded == (1u128 << 23) {
        sign | (1 << 23) // Rounded to the smallest normal.
    } else {
        sign | rounded as u32
    };
    let flags = if inexact {
        (1 << 3) | (1 << 4) // FPSR.UFC | FPSR.IXC
    } else {
        0
    };
    Ok((u64::from(result), flags))
}

/// Errors for the bounded scalar floating-point comparison path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarCompareError {
    UnsupportedElementWidth,
    UnsupportedFpcr,
}

/// Compare two IEEE-754 binary32/binary64 values for the quiet FCMP form.
///
/// Signaling NaNs set FPSR.IOC; quiet NaNs produce an unordered comparison
/// without setting IOC. Infinities remain ordered values. Runtime
/// classification is performed entirely from encoded fields.
#[cfg(test)]
pub(crate) fn scalar_compare(
    lhs: u64,
    rhs: u64,
    element_bits: u32,
    fpcr: u32,
) -> Result<u32, ScalarCompareError> {
    scalar_compare_with_signaling(lhs, rhs, element_bits, fpcr, false)
        .map(|(nzcv, _)| nzcv)
}

/// Shared FCMP/FCMPE comparison implementation.
///
/// signal_all_nans is true for FCMPE, which signals Invalid Operation for any
/// NaN. Quiet FCMP signals only for signaling NaNs. The second tuple item
/// contains cumulative-status bits to OR into FPSR (currently only IOC).
pub(crate) fn scalar_compare_with_signaling(
    lhs: u64,
    rhs: u64,
    element_bits: u32,
    fpcr: u32,
    signal_all_nans: bool,
) -> Result<(u32, u32), ScalarCompareError> {
    // Only default rounding, no flush-to-zero, and no enabled FP exception
    // traps are modeled. Other FPCR configurations remain fail-closed.
    if fpcr != 0 {
        return Err(ScalarCompareError::UnsupportedFpcr);
    }
    let (fraction_bits, exponent_bits) = match element_bits {
        32 => (23u32, 8u32),
        64 => (52u32, 11u32),
        _ => return Err(ScalarCompareError::UnsupportedElementWidth),
    };
    let sign_mask = 1u64 << (element_bits - 1);
    let exponent_mask = (1u64 << exponent_bits) - 1;
    let fraction_mask = (1u64 << fraction_bits) - 1;
    let quiet_nan_bit = 1u64 << (fraction_bits - 1);
    let operand_mask = if element_bits == 64 {
        u64::MAX
    } else {
        (1u64 << element_bits) - 1
    };
    let lhs = lhs & operand_mask;
    let rhs = rhs & operand_mask;
    let lhs_exponent = (lhs >> fraction_bits) & exponent_mask;
    let rhs_exponent = (rhs >> fraction_bits) & exponent_mask;
    let lhs_fraction = lhs & fraction_mask;
    let rhs_fraction = rhs & fraction_mask;
    let lhs_nan = lhs_exponent == exponent_mask && lhs_fraction != 0;
    let rhs_nan = rhs_exponent == exponent_mask && rhs_fraction != 0;

    if lhs_nan || rhs_nan {
        let lhs_signaling_nan = lhs_nan && (lhs_fraction & quiet_nan_bit == 0);
        let rhs_signaling_nan = rhs_nan && (rhs_fraction & quiet_nan_bit == 0);
        let invalid_operation = signal_all_nans || lhs_signaling_nan || rhs_signaling_nan;
        // Unordered: N=0, Z=0, C=1, V=1; FPSR.IOC is cumulative bit zero.
        return Ok((0b0011, if invalid_operation { 1 } else { 0 }));
    }

    // Exponent-all-ones with a zero fraction is infinity, not a NaN.
    // The sign/magnitude ordering below naturally handles both infinities.
    let lhs_magnitude = lhs & !sign_mask;
    let rhs_magnitude = rhs & !sign_mask;
    let lhs_negative = lhs & sign_mask != 0;
    let rhs_negative = rhs & sign_mask != 0;

    let ordering = if lhs_magnitude == 0 && rhs_magnitude == 0 {
        core::cmp::Ordering::Equal
    } else if lhs_negative != rhs_negative {
        if lhs_negative {
            core::cmp::Ordering::Less
        } else {
            core::cmp::Ordering::Greater
        }
    } else {
        let magnitude_ordering = lhs_magnitude.cmp(&rhs_magnitude);
        if lhs_negative {
            magnitude_ordering.reverse()
        } else {
            magnitude_ordering
        }
    };

    let nzcv = match ordering {
        core::cmp::Ordering::Less => 0b1000,
        core::cmp::Ordering::Equal => 0b0110,
        core::cmp::Ordering::Greater => 0b0010,
    };
    Ok((nzcv, 0))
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
    fn scalar_mul_multiplies_single_and_double_exactly() {
        let (single, single_flags) = scalar_mul(
            f32::to_bits(1.5) as u64,
            f32::to_bits(2.25) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(single as u32, 0x4058_0000); // 3.375
        assert_eq!(single_flags, 0);

        let (double, double_flags) = scalar_mul(
            f64::to_bits(1.5),
            f64::to_bits(2.25),
            64,
            0,
        ).unwrap();
        assert_eq!(double, 0x400B_0000_0000_0000); // 3.375
        assert_eq!(double_flags, 0);

        let (negative, negative_flags) = scalar_mul(
            f32::to_bits(-5.5) as u64,
            f32::to_bits(2.25) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(negative as u32, 0xC146_0000); // -12.375
        assert_eq!(negative_flags, 0);
    }

    #[test]
    fn scalar_mul_rounds_ties_to_even_and_sets_inexact() {
        let (result, flags) = scalar_mul(
            f32::to_bits(1.5) as u64,
            0x3F80_0001, // 1 + 1 ulp at 1.0
            32,
            0,
        ).unwrap();
        assert_eq!(result as u32, 0x3FC0_0002);
        assert_eq!(flags, 1 << 4);

        let (even_retained, even_flags) = scalar_mul(
            f32::to_bits(1.5) as u64,
            0x3F80_0003,
            32,
            0,
        ).unwrap();
        assert_eq!(even_retained as u32, 0x3FC0_0004);
        assert_eq!(even_flags, 1 << 4);
    }

    #[test]
    fn scalar_mul_handles_exact_subnormals_and_tiny_inexact_products() {
        let (exact, exact_flags) = scalar_mul(1, 0x4000_0000, 32, 0).unwrap(); // min-subnormal * 2
        assert_eq!(exact as u32, 2);
        assert_eq!(exact_flags, 0);

        let (halfway, halfway_flags) = scalar_mul(1, 0x3F00_0000, 32, 0).unwrap(); // min-subnormal * 0.5
        assert_eq!(halfway as u32, 0); // tie rounds to even zero
        assert_eq!(halfway_flags, (1 << 3) | (1 << 4));

        let (rounded_up, rounded_up_flags) = scalar_mul(1, 0x3FC0_0000, 32, 0).unwrap(); // min-subnormal * 1.5
        assert_eq!(rounded_up as u32, 2);
        assert_eq!(rounded_up_flags, (1 << 3) | (1 << 4));

        let (double_underflow, double_flags) =
            scalar_mul(1, 0x3FE0_0000_0000_0000, 64, 0).unwrap();
        assert_eq!(double_underflow, 0);
        assert_eq!(double_flags, (1 << 3) | (1 << 4));
    }

    #[test]
    fn scalar_mul_preserves_zero_sign_and_reports_overflow() {
        let (negative_zero, flags) = scalar_mul(0x8000_0000, f32::to_bits(3.0) as u64, 32, 0).unwrap();
        assert_eq!(negative_zero as u32, 0x8000_0000);
        assert_eq!(flags, 0);

        let (positive_zero, flags) = scalar_mul(0x8000_0000, 0x8000_0000, 32, 0).unwrap();
        assert_eq!(positive_zero as u32, 0);
        assert_eq!(flags, 0);

        let (overflow, flags) = scalar_mul(f32::MAX.to_bits() as u64, 0x4000_0000, 32, 0).unwrap();
        assert_eq!(overflow as u32, f32::INFINITY.to_bits());
        assert_eq!(flags, (1 << 2) | (1 << 4));
    }

    #[test]
    fn scalar_mul_rejects_nonfinite_operands_and_nondefault_fpcr() {
        assert_eq!(
            scalar_mul(f32::INFINITY.to_bits() as u64, 0, 32, 0),
            Err(ScalarMulError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_mul(f64::to_bits(1.0), f64::to_bits(2.0), 64, 1 << 22),
            Err(ScalarMulError::UnsupportedFpcr)
        );
        assert_eq!(
            scalar_mul(1, 1, 16, 0),
            Err(ScalarMulError::UnsupportedElementWidth)
        );
    }


    #[test]
    fn scalar_div_computes_exact_single_and_double_quotients() {
        let (single, single_flags) = scalar_div(
            f32::to_bits(6.0) as u64,
            f32::to_bits(2.0) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(single as u32, f32::to_bits(3.0));
        assert_eq!(single_flags, 0);

        let (double, double_flags) = scalar_div(
            f64::to_bits(2.25),
            f64::to_bits(1.5),
            64,
            0,
        ).unwrap();
        assert_eq!(double, f64::to_bits(1.5));
        assert_eq!(double_flags, 0);

        let (negative, negative_flags) = scalar_div(
            f32::to_bits(-7.5) as u64,
            f32::to_bits(2.5) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(negative as u32, f32::to_bits(-3.0));
        assert_eq!(negative_flags, 0);
    }

    #[test]
    fn scalar_div_rounds_inexact_single_and_double_quotients() {
        let (single, single_flags) =
            scalar_div(f32::to_bits(1.0) as u64, f32::to_bits(3.0) as u64, 32, 0).unwrap();
        assert_eq!(single as u32, 0x3EAA_AAAB);
        assert_eq!(single_flags, 1 << 4);

        let (double, double_flags) =
            scalar_div(f64::to_bits(1.0), f64::to_bits(3.0), 64, 0).unwrap();
        assert_eq!(double, 0x3FD5_5555_5555_5555);
        assert_eq!(double_flags, 1 << 4);
    }

    #[test]
    fn scalar_div_handles_exact_and_inexact_subnormal_results() {
        let (exact_single, exact_single_flags) =
            scalar_div(0x0080_0000, 0x4000_0000, 32, 0).unwrap(); // min normal / 2
        assert_eq!(exact_single as u32, 0x0040_0000);
        assert_eq!(exact_single_flags, 0);

        let (halfway_single, halfway_single_flags) =
            scalar_div(1, 0x4000_0000, 32, 0).unwrap(); // min subnormal / 2
        assert_eq!(halfway_single as u32, 0); // exact half-way, ties to even zero
        assert_eq!(halfway_single_flags, (1 << 3) | (1 << 4));

        let (rounded_single, rounded_single_flags) =
            scalar_div(3, 0x4000_0000, 32, 0).unwrap(); // 3 min-subnormals / 2
        assert_eq!(rounded_single as u32, 2);
        assert_eq!(rounded_single_flags, (1 << 3) | (1 << 4));

        let (exact_double, exact_double_flags) =
            scalar_div(0x0010_0000_0000_0000, 0x4000_0000_0000_0000, 64, 0).unwrap();
        assert_eq!(exact_double, 0x0008_0000_0000_0000);
        assert_eq!(exact_double_flags, 0);

        let (halfway_double, halfway_double_flags) =
            scalar_div(1, 0x4000_0000_0000_0000, 64, 0).unwrap();
        assert_eq!(halfway_double, 0);
        assert_eq!(halfway_double_flags, (1 << 3) | (1 << 4));
    }

    #[test]
    fn scalar_div_handles_signed_zero_divide_by_zero_and_overflow() {
        let (negative_zero, flags) =
            scalar_div(0x8000_0000, f32::to_bits(3.0) as u64, 32, 0).unwrap();
        assert_eq!(negative_zero as u32, 0x8000_0000);
        assert_eq!(flags, 0);

        let (signed_infinity, flags) =
            scalar_div(f32::to_bits(-3.0) as u64, 0, 32, 0).unwrap();
        assert_eq!(signed_infinity as u32, f32::NEG_INFINITY.to_bits());
        assert_eq!(flags, 1 << 1); // FPSR.DZC

        let (positive_infinity, flags) =
            scalar_div(f64::to_bits(-3.0), 0x8000_0000_0000_0000, 64, 0).unwrap();
        assert_eq!(positive_infinity, f64::INFINITY.to_bits());
        assert_eq!(flags, 1 << 1);

        let (overflow, flags) =
            scalar_div(f32::MAX.to_bits() as u64, 1, 32, 0).unwrap();
        assert_eq!(overflow as u32, f32::INFINITY.to_bits());
        assert_eq!(flags, (1 << 2) | (1 << 4));
    }

    #[test]
    fn scalar_div_rejects_invalid_operands_and_unsupported_modes() {
        assert_eq!(
            scalar_div(0, 0, 32, 0),
            Err(ScalarDivError::InvalidOperation)
        );
        assert_eq!(
            scalar_div(f32::INFINITY.to_bits() as u64, 0x3F80_0000, 32, 0),
            Err(ScalarDivError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_div(f64::to_bits(1.0), f64::to_bits(2.0), 64, 1 << 22),
            Err(ScalarDivError::UnsupportedFpcr)
        );
        assert_eq!(
            scalar_div(1, 1, 16, 0),
            Err(ScalarDivError::UnsupportedElementWidth)
        );
    }


    #[test]
    fn scalar_div_randomized_finite_single_results_match_ieee_reference() {
        let mut seed = 0xA64F_D1A1_5EED_1234u64;
        let mut checked = 0usize;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let lhs = seed as u32;
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let rhs = seed as u32;
            if (lhs & 0x7F80_0000) == 0x7F80_0000
                || (rhs & 0x7F80_0000) == 0x7F80_0000
                || (rhs & 0x7FFF_FFFF) == 0
            {
                continue;
            }
            let expected = (f32::from_bits(lhs) / f32::from_bits(rhs)).to_bits();
            let (actual, _) = scalar_div(u64::from(lhs), u64::from(rhs), 32, 0).unwrap();
            assert_eq!(actual as u32, expected, "single lhs={lhs:#010x} rhs={rhs:#010x}");
            checked += 1;
        }
        assert!(checked > 3_000, "deterministic sample should cover enough finite inputs");
    }

    #[test]
    fn scalar_div_randomized_finite_double_results_match_ieee_reference() {
        let mut seed = 0xD0B1_EA5E_9876_5432u64;
        let mut checked = 0usize;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let lhs = seed;
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let rhs = seed;
            if (lhs & 0x7FF0_0000_0000_0000) == 0x7FF0_0000_0000_0000
                || (rhs & 0x7FF0_0000_0000_0000) == 0x7FF0_0000_0000_0000
                || (rhs & 0x7FFF_FFFF_FFFF_FFFF) == 0
            {
                continue;
            }
            let expected = (f64::from_bits(lhs) / f64::from_bits(rhs)).to_bits();
            let (actual, _) = scalar_div(lhs, rhs, 64, 0).unwrap();
            assert_eq!(actual, expected, "double lhs={lhs:#018x} rhs={rhs:#018x}");
            checked += 1;
        }
        assert!(checked > 3_000, "deterministic sample should cover enough finite inputs");
    }




    #[test]
    fn scalar_fnmsub_computes_architectural_single_and_double_results() {
        let (single, single_flags) = scalar_fnmsub(
            f32::to_bits(2.0) as u64, f32::to_bits(3.0) as u64,
            f32::to_bits(10.0) as u64, 32, 0,
        ).unwrap();
        assert_eq!(single as u32, f32::to_bits(-4.0));
        assert_eq!(single_flags, 0);

        let (double, double_flags) = scalar_fnmsub(
            f64::to_bits(-1.25), f64::to_bits(4.0), f64::to_bits(0.5), 64, 0,
        ).unwrap();
        assert_eq!(double, f64::to_bits(-5.5));
        assert_eq!(double_flags, 0);
    }




    #[test]
    fn scalar_fmax_fmin_handle_finite_values_infinities_and_signed_zero() {
        assert_eq!(
            scalar_min_max(f32::to_bits(-3.0) as u64, f32::to_bits(5.0) as u64, 32, 0, true).unwrap() as u32,
            f32::to_bits(5.0)
        );
        assert_eq!(
            scalar_min_max(f32::to_bits(-3.0) as u64, f32::to_bits(5.0) as u64, 32, 0, false).unwrap() as u32,
            f32::to_bits(-3.0)
        );
        assert_eq!(
            scalar_min_max(f64::NEG_INFINITY.to_bits(), f64::to_bits(2.0), 64, 0, false).unwrap(),
            f64::NEG_INFINITY.to_bits()
        );
        assert_eq!(
            scalar_min_max(f64::INFINITY.to_bits(), f64::to_bits(2.0), 64, 0, true).unwrap(),
            f64::INFINITY.to_bits()
        );
        assert_eq!(scalar_min_max(0x8000_0000, 0, 32, 0, true).unwrap(), 0);
        assert_eq!(scalar_min_max(0x8000_0000, 0, 32, 0, false).unwrap(), 0x8000_0000);
        assert_eq!(
            scalar_min_max(0x8000_0000_0000_0000, 0, 64, 0, true).unwrap(),
            0
        );
        assert_eq!(
            scalar_min_max(0x8000_0000_0000_0000, 0, 64, 0, false).unwrap(),
            0x8000_0000_0000_0000
        );
    }

    #[test]
    fn scalar_fmax_fmin_reject_nan_and_nondefault_fpcr() {
        assert_eq!(
            scalar_min_max(f32::NAN.to_bits() as u64, 0, 32, 0, true),
            Err(ScalarMinMaxError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_min_max(f64::to_bits(1.0), f64::INFINITY.to_bits() | 1, 64, 0, false),
            Err(ScalarMinMaxError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_min_max(1, 2, 32, 1 << 22, true),
            Err(ScalarMinMaxError::UnsupportedFpcr)
        );
        assert_eq!(
            scalar_min_max(1, 2, 16, 0, false),
            Err(ScalarMinMaxError::UnsupportedElementWidth)
        );
    }

    #[test]
    fn scalar_fmax_fmin_randomized_finite_results_match_ieee_reference() {
        let mut seed = 0xF1A5_5A11_5EED_1234u64;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let lhs = seed as u32 & 0x7FFF_FFFF;
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let rhs = seed as u32 & 0x7FFF_FFFF;
            if lhs & 0x7F80_0000 == 0x7F80_0000 || rhs & 0x7F80_0000 == 0x7F80_0000 {
                continue;
            }
            let left = f32::from_bits(lhs);
            let right = f32::from_bits(rhs);
            let expected_max = if left.partial_cmp(&right).unwrap().is_lt() { rhs } else { lhs };
            let expected_min = if left.partial_cmp(&right).unwrap().is_gt() { rhs } else { lhs };
            assert_eq!(scalar_min_max(u64::from(lhs), u64::from(rhs), 32, 0, true).unwrap() as u32, expected_max);
            assert_eq!(scalar_min_max(u64::from(lhs), u64::from(rhs), 32, 0, false).unwrap() as u32, expected_min);
        }
    }

    #[test]
    fn scalar_fmov_immediate_expands_known_single_and_double_patterns() {
        assert_eq!(scalar_fmov_immediate(0x70, 32), Some(f32::to_bits(1.0) as u64));
        assert_eq!(scalar_fmov_immediate(0xF0, 32), Some(f32::to_bits(-1.0) as u64));
        assert_eq!(scalar_fmov_immediate(0x00, 32), Some(f32::to_bits(2.0) as u64));
        assert_eq!(scalar_fmov_immediate(0x80, 32), Some(f32::to_bits(-2.0) as u64));
        assert_eq!(scalar_fmov_immediate(0x78, 32), Some(f32::to_bits(1.5) as u64));

        assert_eq!(scalar_fmov_immediate(0x70, 64), Some(f64::to_bits(1.0)));
        assert_eq!(scalar_fmov_immediate(0xF0, 64), Some(f64::to_bits(-1.0)));
        assert_eq!(scalar_fmov_immediate(0x00, 64), Some(f64::to_bits(2.0)));
        assert_eq!(scalar_fmov_immediate(0x80, 64), Some(f64::to_bits(-2.0)));
        assert_eq!(scalar_fmov_immediate(0x78, 64), Some(f64::to_bits(1.5)));
        assert_eq!(scalar_fmov_immediate(0x70, 16), None);
    }

    #[test]
    fn scalar_fmov_immediate_all_encodings_match_exact_numeric_reference() {
        for immediate in 0u16..=255 {
            let imm = immediate as u8;
            let sign = if imm & 0x80 == 0 { 1.0f64 } else { -1.0f64 };
            let b6 = u32::from((imm >> 6) & 1);
            let exponent = ((1 - b6) << 7) | (if b6 == 0 { 0 } else { 0x7c }) | u32::from((imm >> 4) & 3);
            let unbiased = exponent as i32 - 127;
            let fraction = f64::from(imm & 0x0f) / 16.0;
            let expected_single = (sign * (1.0 + fraction) * 2.0f64.powi(unbiased)) as f32;

            assert_eq!(
                scalar_fmov_immediate(imm, 32),
                Some(u64::from(expected_single.to_bits())),
                "single imm8={imm:#04x}"
            );

            let b6_64 = b6 as u16;
            let exponent64 = ((1 - b6_64) << 10)
                | (if b6 == 0 { 0 } else { 0x3FC })
                | (u16::from((imm >> 4) & 3));
            let unbiased64 = i32::from(exponent64) - 1023;
            let expected_double64 = sign * (1.0 + fraction) * 2.0f64.powi(unbiased64);
            assert_eq!(
                scalar_fmov_immediate(imm, 64),
                Some(expected_double64.to_bits()),
                "double imm8={imm:#04x}"
            );
        }
    }

    #[test]
    fn scalar_compare_handles_ordering_and_signed_zero_in_single_and_double() {
        let (single_less, single_equal, single_greater) = (
            scalar_compare(f32::to_bits(-2.0) as u64, f32::to_bits(-1.0) as u64, 32, 0).unwrap(),
            scalar_compare(0x8000_0000, 0, 32, 0).unwrap(),
            scalar_compare(f32::to_bits(2.0) as u64, f32::to_bits(1.0) as u64, 32, 0).unwrap(),
        );
        assert_eq!(single_less, 0b1000);
        assert_eq!(single_equal, 0b0110);
        assert_eq!(single_greater, 0b0010);

        assert_eq!(
            scalar_compare(f64::to_bits(-4.0), f64::to_bits(-8.0), 64, 0).unwrap(),
            0b0010
        );
        assert_eq!(
            scalar_compare(f64::to_bits(1.0), f64::to_bits(-0.0), 64, 0).unwrap(),
            0b0010
        );
        assert_eq!(
            scalar_compare(f64::to_bits(-0.0), f64::to_bits(0.0), 64, 0).unwrap(),
            0b0110
        );
    }

    #[test]
    fn scalar_compare_orders_subnormal_and_normal_boundaries() {
        assert_eq!(scalar_compare(1, 2, 32, 0).unwrap(), 0b1000);
        assert_eq!(scalar_compare(0x007F_FFFF, 0x0080_0000, 32, 0).unwrap(), 0b1000);
        assert_eq!(
            scalar_compare(0x8000_0001, 0x8000_0002, 32, 0).unwrap(),
            0b0010
        );
        assert_eq!(
            scalar_compare(1, 0x0010_0000_0000_0000, 64, 0).unwrap(),
            0b1000
        );
    }

    #[test]
    fn scalar_integer_to_fp_converts_signed_and_unsigned_32_and_64_bit_values() {
        let (signed_single, signed_single_flags) =
            scalar_int_to_fp(0xFFFF_FFFEu64, 32, true, 32, 0).unwrap();
        assert_eq!(signed_single as u32, f32::to_bits(-2.0));
        assert_eq!(signed_single_flags, 0);

        let (unsigned_single, unsigned_single_flags) =
            scalar_int_to_fp(u64::from(u32::MAX), 32, false, 32, 0).unwrap();
        assert_eq!(unsigned_single as u32, f32::to_bits(u32::MAX as f32));
        assert_eq!(unsigned_single_flags, 1 << 4);

        let (signed_double, signed_double_flags) =
            scalar_int_to_fp(i64::MIN as u64, 64, true, 64, 0).unwrap();
        assert_eq!(signed_double, f64::to_bits(i64::MIN as f64));
        assert_eq!(signed_double_flags, 0);

        let (unsigned_double, unsigned_double_flags) =
            scalar_int_to_fp(u64::MAX, 64, false, 64, 0).unwrap();
        assert_eq!(unsigned_double, f64::to_bits(u64::MAX as f64));
        assert_eq!(unsigned_double_flags, 1 << 4);

        let (negative_single, negative_single_flags) =
            scalar_int_to_fp(u64::MAX, 64, true, 32, 0).unwrap();
        assert_eq!(negative_single as u32, f32::to_bits(-1.0));
        assert_eq!(negative_single_flags, 0);

        let (zero, zero_flags) = scalar_int_to_fp(0, 64, true, 64, 0).unwrap();
        assert_eq!(zero, 0);
        assert_eq!(zero_flags, 0);
    }

    #[test]
    fn scalar_integer_to_fp_rounds_nearest_ties_to_even_and_sets_inexact() {
        let (exact, exact_flags) = scalar_int_to_fp(16_777_216, 32, false, 32, 0).unwrap();
        assert_eq!(exact as u32, f32::to_bits(16_777_216.0));
        assert_eq!(exact_flags, 0);

        // Halfway between 16,777,216 (even significand) and 16,777,218.
        let (tie_even, tie_even_flags) = scalar_int_to_fp(16_777_217, 32, false, 32, 0).unwrap();
        assert_eq!(tie_even as u32, f32::to_bits(16_777_216.0));
        assert_eq!(tie_even_flags, 1 << 4);

        // Halfway between 16,777,218 (odd significand) and 16,777,220.
        let (tie_odd, tie_odd_flags) = scalar_int_to_fp(16_777_219, 32, false, 32, 0).unwrap();
        assert_eq!(tie_odd as u32, f32::to_bits(16_777_220.0));
        assert_eq!(tie_odd_flags, 1 << 4);

        let (negative_tie, negative_tie_flags) =
            scalar_int_to_fp((-16_777_217i32) as u32 as u64, 32, true, 32, 0).unwrap();
        assert_eq!(negative_tie as u32, f32::to_bits(-16_777_216.0));
        assert_eq!(negative_tie_flags, 1 << 4);

        let (double_tie, double_tie_flags) =
            scalar_int_to_fp((1u64 << 53) + 1, 64, false, 64, 0).unwrap();
        assert_eq!(double_tie, f64::to_bits(9_007_199_254_740_992.0));
        assert_eq!(double_tie_flags, 1 << 4);
    }

    #[test]
    fn scalar_integer_to_fp_rejects_unsupported_widths_and_fpcr_without_result() {
        assert_eq!(
            scalar_int_to_fp(1, 16, false, 32, 0),
            Err(ScalarIntToFpError::UnsupportedIntegerWidth)
        );
        assert_eq!(
            scalar_int_to_fp(1, 32, false, 16, 0),
            Err(ScalarIntToFpError::UnsupportedElementWidth)
        );
        assert_eq!(
            scalar_int_to_fp(1, 64, true, 64, 1 << 24),
            Err(ScalarIntToFpError::UnsupportedFpcr)
        );
    }

    #[test]
    fn scalar_integer_to_fp_obeys_all_fpcr_rounding_modes() {
        // 16,777,217 is exactly halfway between adjacent binary32 values.
        let input = 16_777_217u64;
        let (nearest, nearest_flags) = scalar_int_to_fp(input, 32, false, 32, 0).unwrap();
        let (up, up_flags) = scalar_int_to_fp(input, 32, false, 32, 1 << 22).unwrap();
        let (down, down_flags) = scalar_int_to_fp(input, 32, false, 32, 2 << 22).unwrap();
        let (zero, zero_flags) = scalar_int_to_fp(input, 32, false, 32, 3 << 22).unwrap();
        assert_eq!(nearest as u32, f32::to_bits(16_777_216.0));
        assert_eq!(up as u32, f32::to_bits(16_777_218.0));
        assert_eq!(down as u32, f32::to_bits(16_777_216.0));
        assert_eq!(zero as u32, f32::to_bits(16_777_216.0));
        assert_eq!([nearest_flags, up_flags, down_flags, zero_flags], [16; 4]);

        let negative = (-16_777_217i32) as u32 as u64;
        let (negative_up, _) = scalar_int_to_fp(negative, 32, true, 32, 1 << 22).unwrap();
        let (negative_down, _) = scalar_int_to_fp(negative, 32, true, 32, 2 << 22).unwrap();
        let (negative_zero, _) = scalar_int_to_fp(negative, 32, true, 32, 3 << 22).unwrap();
        assert_eq!(negative_up as u32, f32::to_bits(-16_777_216.0));
        assert_eq!(negative_down as u32, f32::to_bits(-16_777_218.0));
        assert_eq!(negative_zero as u32, f32::to_bits(-16_777_216.0));
    }

    #[test]
    fn scalar_integer_to_fp_randomized_signed_and_unsigned_results_match_ieee_reference() {
        let mut seed = 0x5C7F_2026_91AB_CDEFu64;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let signed = seed as i64;
            let (single, _) = scalar_int_to_fp(seed, 64, true, 32, 0).unwrap();
            let (double, _) = scalar_int_to_fp(seed, 64, true, 64, 0).unwrap();
            assert_eq!(single as u32, (signed as f32).to_bits(), "signed single input={signed}");
            assert_eq!(double, (signed as f64).to_bits(), "signed double input={signed}");

            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let (unsigned_single, _) = scalar_int_to_fp(seed, 64, false, 32, 0).unwrap();
            let (unsigned_double, _) = scalar_int_to_fp(seed, 64, false, 64, 0).unwrap();
            assert_eq!(unsigned_single as u32, (seed as f32).to_bits(), "unsigned single input={seed}");
            assert_eq!(unsigned_double, (seed as f64).to_bits(), "unsigned double input={seed}");
        }
    }

    #[test]
    fn scalar_fp_to_int_converts_signed_and_unsigned_binary32_and_binary64() {
        assert_eq!(scalar_fp_to_int(f32::to_bits(123.0) as u64, 32, 32, true, 0), Ok((123, 0)));
        assert_eq!(scalar_fp_to_int(f32::to_bits(-3.75) as u64, 32, 32, true, 0), Ok(((-3i32) as u32 as u64, 1 << 4)));
        assert_eq!(scalar_fp_to_int(f64::to_bits(-9.0), 64, 64, true, 0), Ok(((-9i64) as u64, 0)));
        assert_eq!(scalar_fp_to_int(f64::to_bits(123.75), 64, 64, false, 0), Ok((123, 1 << 4)));
        assert_eq!(scalar_fp_to_int(f64::to_bits(-0.5), 64, 64, false, 0), Ok((0, 1 << 4)));
        assert_eq!(scalar_fp_to_int(f32::to_bits(-0.0) as u64, 32, 32, true, 0), Ok((0, 0)));
    }

    #[test]
    fn scalar_fp_to_int_handles_signed_boundaries_and_rejects_invalid_ranges() {
        assert_eq!(
            scalar_fp_to_int(f64::to_bits(-2_147_483_648.0), 64, 32, true, 0),
            Ok((0x8000_0000, 0))
        );
        assert_eq!(
            scalar_fp_to_int(f64::to_bits(2_147_483_648.0), 64, 32, true, 0),
            Err(ScalarFpToIntError::OutOfRange)
        );
        assert_eq!(
            scalar_fp_to_int(f64::to_bits(-2_147_483_649.0), 64, 32, true, 0),
            Err(ScalarFpToIntError::OutOfRange)
        );
        assert_eq!(
            scalar_fp_to_int(f64::to_bits(18_446_744_073_709_551_616.0), 64, 64, false, 0),
            Err(ScalarFpToIntError::OutOfRange)
        );
        assert_eq!(
            scalar_fp_to_int(f64::to_bits(-1.0), 64, 64, false, 0),
            Err(ScalarFpToIntError::OutOfRange)
        );
    }

    #[test]
    fn scalar_fp_to_int_rounds_nearest_ties_to_even_for_both_signs() {
        let nearest = ScalarFpToIntRounding::NearestTiesEven;
        assert_eq!(
            scalar_fp_to_int_with_rounding(f32::to_bits(2.5) as u64, 32, 32, true, nearest, 0),
            Ok((2, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f32::to_bits(3.5) as u64, 32, 32, true, nearest, 0),
            Ok((4, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f32::to_bits(-2.5) as u64, 32, 32, true, nearest, 0),
            Ok(((-2i32) as u32 as u64, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f32::to_bits(-3.5) as u64, 32, 32, true, nearest, 0),
            Ok(((-4i32) as u32 as u64, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f64::to_bits(124.5), 64, 64, false, nearest, 3 << 22),
            Ok((124, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f64::to_bits(125.5), 64, 64, false, nearest, 3 << 22),
            Ok((126, 1 << 4))
        );
    }

    #[test]
    fn scalar_fp_to_int_rounds_nearest_ties_away_for_both_signs() {
        let away = ScalarFpToIntRounding::NearestTiesAway;
        assert_eq!(
            scalar_fp_to_int_with_rounding(f32::to_bits(2.5) as u64, 32, 32, true, away, 0),
            Ok((3, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f32::to_bits(3.5) as u64, 32, 32, true, away, 0),
            Ok((4, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f32::to_bits(-2.5) as u64, 32, 32, true, away, 0),
            Ok(((-3i32) as u32 as u64, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f32::to_bits(-3.5) as u64, 32, 32, true, away, 0),
            Ok(((-4i32) as u32 as u64, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f64::to_bits(124.5), 64, 64, false, away, 3 << 22),
            Ok((125, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f64::to_bits(123.5), 64, 64, false, away, 3 << 22),
            Ok((124, 1 << 4))
        );
    }

    #[test]
    fn scalar_fp_to_int_rounds_toward_positive_and_negative_infinity() {
        let toward_positive = ScalarFpToIntRounding::TowardPositiveInfinity;
        let toward_negative = ScalarFpToIntRounding::TowardNegativeInfinity;
        assert_eq!(
            scalar_fp_to_int_with_rounding(f64::to_bits(2.25), 64, 64, true, toward_positive, 3 << 22),
            Ok((3, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f64::to_bits(-2.25), 64, 64, true, toward_positive, 0),
            Ok(((-2i64) as u64, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f64::to_bits(2.25), 64, 64, true, toward_negative, 0),
            Ok((2, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f64::to_bits(-2.25), 64, 64, true, toward_negative, 3 << 22),
            Ok(((-3i64) as u64, 1 << 4))
        );
        assert_eq!(
            scalar_fp_to_int_with_rounding(f32::to_bits(3.0) as u64, 32, 32, false, toward_positive, 0),
            Ok((3, 0))
        );
    }

    #[test]
    fn scalar_round_to_integral_supports_fixed_and_fpcr_rounding_modes() {
        let nearest_even = ScalarFpToIntRounding::NearestTiesEven;
        let nearest_away = ScalarFpToIntRounding::NearestTiesAway;
        let toward_positive = ScalarFpToIntRounding::TowardPositiveInfinity;
        let toward_negative = ScalarFpToIntRounding::TowardNegativeInfinity;
        let toward_zero = ScalarFpToIntRounding::TowardZero;

        assert_eq!(
            scalar_round_to_integral(f32::to_bits(2.5) as u64, 32, nearest_even, 0, false),
            Ok((u64::from(f32::to_bits(2.0)), 0))
        );
        assert_eq!(
            scalar_round_to_integral(f64::to_bits(-2.5), 64, nearest_away, 0, false),
            Ok((f64::to_bits(-3.0), 0))
        );
        assert_eq!(
            scalar_round_to_integral(f32::to_bits(-2.25) as u64, 32, toward_positive, 0, false),
            Ok((u64::from(f32::to_bits(-2.0)), 0))
        );
        assert_eq!(
            scalar_round_to_integral(f64::to_bits(-2.25), 64, toward_negative, 0, false),
            Ok((f64::to_bits(-3.0), 0))
        );
        assert_eq!(
            scalar_round_to_integral(f32::to_bits(-2.25) as u64, 32, toward_zero, 0, true),
            Ok((u64::from(f32::to_bits(-2.0)), 1 << 4))
        );
        assert_eq!(
            scalar_round_to_integral(f64::to_bits(2.25), 64, toward_positive, 1 << 22, false),
            Ok((f64::to_bits(3.0), 0))
        );
        assert_eq!(
            scalar_round_to_integral(f64::to_bits(-2.25), 64, toward_negative, 2 << 22, true),
            Ok((f64::to_bits(-3.0), 1 << 4))
        );
    }

    #[test]
    fn scalar_round_to_integral_preserves_signed_zero_and_infinity_and_fails_closed_on_nan() {
        assert_eq!(
            scalar_round_to_integral(f32::to_bits(-0.0) as u64, 32, ScalarFpToIntRounding::NearestTiesEven, 0, true),
            Ok((u64::from(f32::to_bits(-0.0)), 0))
        );
        assert_eq!(
            scalar_round_to_integral(f64::NEG_INFINITY.to_bits(), 64, ScalarFpToIntRounding::NearestTiesEven, 0, true),
            Ok((f64::NEG_INFINITY.to_bits(), 0))
        );
        assert_eq!(
            scalar_round_to_integral(f64::NAN.to_bits(), 64, ScalarFpToIntRounding::NearestTiesEven, 0, true),
            Err(ScalarFpToIntError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_round_to_integral(f32::to_bits(1.25) as u64, 32, ScalarFpToIntRounding::NearestTiesEven, 1 << 24, true),
            Err(ScalarFpToIntError::UnsupportedFpcr)
        );
        // Large finite magnitudes are already integral at the destination precision.
        let large = f64::to_bits(9_007_199_254_740_992.0);
        assert_eq!(
            scalar_round_to_integral(large, 64, ScalarFpToIntRounding::NearestTiesEven, 0, true),
            Ok((large, 0))
        );
    }

    #[test]
    fn scalar_fp_to_int_rejects_nonfinite_and_unsupported_controls() {
        assert_eq!(
            scalar_fp_to_int(f32::INFINITY.to_bits() as u64, 32, 32, true, 0),
            Err(ScalarFpToIntError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_fp_to_int(f64::NAN.to_bits(), 64, 64, false, 0),
            Err(ScalarFpToIntError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_fp_to_int(f32::to_bits(1.0) as u64, 32, 32, true, 1 << 24),
            Err(ScalarFpToIntError::UnsupportedFpcr)
        );
        // FCVTZ uses its own toward-zero rounding mode; FPCR.RMode is ignored.
        assert_eq!(
            scalar_fp_to_int(f32::to_bits(3.75) as u64, 32, 32, true, 3 << 22),
            Ok((3, 1 << 4))
        );
    }

    #[test]
    fn scalar_precision_convert_widens_binary32_exactly() {
        let values = [
            0x0000_0000u32,
            0x8000_0000,
            0x0000_0001,
            0x007F_FFFF,
            0x0080_0000,
            0x3F80_0000,
            0xBF80_0000,
            0x7F7F_FFFF,
            0x7F80_0000,
            0xFF80_0000,
        ];
        for value in values {
            let (actual, flags) = scalar_convert_precision(u64::from(value), 32, 64, 0).unwrap();
            assert_eq!(actual, f64::from(f32::from_bits(value)).to_bits());
            assert_eq!(flags, 0);
        }
    }

    #[test]
    fn scalar_precision_convert_narrows_with_fpcr_rounding_and_exceptions() {
        let tie = f64::to_bits(1.0 + 2f64.powi(-24));
        let (nearest, nearest_flags) = scalar_convert_precision(tie, 64, 32, 0).unwrap();
        assert_eq!(nearest as u32, f32::to_bits(1.0));
        assert_eq!(nearest_flags, 1 << 4);
        let (up, up_flags) = scalar_convert_precision(tie, 64, 32, 1 << 22).unwrap();
        assert_eq!(up as u32, f32::to_bits(1.0 + 2f32.powi(-23)));
        assert_eq!(up_flags, 1 << 4);

        let negative_tie = f64::to_bits(-(1.0 + 2f64.powi(-24)));
        let (down, _) = scalar_convert_precision(negative_tie, 64, 32, 2 << 22).unwrap();
        assert_eq!(down as u32, f32::to_bits(-(1.0 + 2f32.powi(-23))));

        let (overflow_zero, overflow_flags) =
            scalar_convert_precision(f64::MAX.to_bits(), 64, 32, 3 << 22).unwrap();
        assert_eq!(overflow_zero as u32, f32::MAX.to_bits());
        assert_eq!(overflow_flags, (1 << 2) | (1 << 4));

        let halfway_subnormal = f64::to_bits(2f64.powi(-150));
        let (underflow_nearest, underflow_nearest_flags) =
            scalar_convert_precision(halfway_subnormal, 64, 32, 0).unwrap();
        assert_eq!(underflow_nearest as u32, 0);
        assert_eq!(underflow_nearest_flags, (1 << 3) | (1 << 4));
        let (underflow_up, underflow_up_flags) =
            scalar_convert_precision(halfway_subnormal, 64, 32, 1 << 22).unwrap();
        assert_eq!(underflow_up as u32, 1);
        assert_eq!(underflow_up_flags, (1 << 3) | (1 << 4));
    }

    #[test]
    fn scalar_precision_convert_randomized_finite_round_to_nearest_matches_ieee() {
        let mut seed = 0xFC71_3000_2A95_BEEF_u64;
        let mut checked = 0usize;
        for _ in 0..8192 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let value = seed;
            if value & 0x7FF0_0000_0000_0000 == 0x7FF0_0000_0000_0000 {
                continue;
            }
            let (actual, _) = scalar_convert_precision(value, 64, 32, 0).unwrap();
            let expected = (f64::from_bits(value) as f32).to_bits();
            assert_eq!(actual as u32, expected, "input={value:#018x}");
            checked += 1;
        }
        assert!(checked > 8_000);
    }

    #[test]
    fn scalar_precision_convert_rejects_nan_and_unsupported_fpcr_transactionally() {
        assert_eq!(
            scalar_convert_precision(f64::NAN.to_bits(), 64, 32, 0),
            Err(ScalarPrecisionConvertError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_convert_precision(f32::NAN.to_bits() as u64, 32, 64, 0),
            Err(ScalarPrecisionConvertError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_convert_precision(f64::to_bits(1.25), 64, 32, 1 << 24),
            Err(ScalarPrecisionConvertError::UnsupportedFpcr)
        );
        assert_eq!(
            scalar_convert_precision(1, 32, 16, 0),
            Err(ScalarPrecisionConvertError::UnsupportedElementWidth)
        );
    }

    #[test]
    fn scalar_compare_orders_infinities_and_applies_quiet_or_signaling_nan_rules() {
        let positive_infinity = f32::INFINITY.to_bits() as u64;
        let negative_infinity = f32::NEG_INFINITY.to_bits() as u64;
        assert_eq!(
            scalar_compare(positive_infinity, f32::MAX.to_bits() as u64, 32, 0),
            Ok(0b0010)
        );
        assert_eq!(
            scalar_compare(negative_infinity, f32::MIN.to_bits() as u64, 32, 0),
            Ok(0b1000)
        );
        assert_eq!(
            scalar_compare(negative_infinity, positive_infinity, 32, 0),
            Ok(0b1000)
        );
        assert_eq!(
            scalar_compare(positive_infinity, positive_infinity, 32, 0),
            Ok(0b0110)
        );

        let single_quiet_nan = 0x7FC0_1234u64;
        let single_signaling_nan = 0x7F80_1234u64;
        let single_one = f32::to_bits(1.0) as u64;
        assert_eq!(
            scalar_compare_with_signaling(single_quiet_nan, single_one, 32, 0, false),
            Ok((0b0011, 0))
        );
        assert_eq!(
            scalar_compare_with_signaling(single_signaling_nan, single_one, 32, 0, false),
            Ok((0b0011, 1))
        );
        assert_eq!(
            scalar_compare_with_signaling(single_quiet_nan, single_one, 32, 0, true),
            Ok((0b0011, 1))
        );
        assert_eq!(
            scalar_compare_with_signaling(single_one, single_quiet_nan, 32, 0, false),
            Ok((0b0011, 0))
        );

        let double_quiet_nan = 0x7FF8_0000_0000_1234u64;
        let double_signaling_nan = 0x7FF0_0000_0000_1234u64;
        let double_one = f64::to_bits(1.0);
        assert_eq!(
            scalar_compare_with_signaling(double_quiet_nan, double_one, 64, 0, false),
            Ok((0b0011, 0))
        );
        assert_eq!(
            scalar_compare_with_signaling(double_signaling_nan, double_one, 64, 0, false),
            Ok((0b0011, 1))
        );
        assert_eq!(
            scalar_compare_with_signaling(double_quiet_nan, double_one, 64, 0, true),
            Ok((0b0011, 1))
        );
    }

    #[test]
    fn scalar_compare_rejects_unsupported_fpcr_modes_and_element_widths() {
        assert_eq!(
            scalar_compare(1, 2, 32, 1 << 22),
            Err(ScalarCompareError::UnsupportedFpcr)
        );
        assert_eq!(
            scalar_compare_with_signaling(1, 2, 64, 1, true),
            Err(ScalarCompareError::UnsupportedFpcr)
        );
        assert_eq!(
            scalar_compare(1, 2, 16, 0),
            Err(ScalarCompareError::UnsupportedElementWidth)
        );
    }

    #[test]
    fn scalar_compare_randomized_finite_single_results_match_ieee_reference() {
        let mut seed = 0xFC4F_5A11_5EED_1234u64;
        let mut checked = 0usize;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let lhs = seed as u32;
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let rhs = seed as u32;
            if lhs & 0x7F80_0000 == 0x7F80_0000 || rhs & 0x7F80_0000 == 0x7F80_0000 {
                continue;
            }
            let expected = match f32::from_bits(lhs).partial_cmp(&f32::from_bits(rhs)).unwrap() {
                core::cmp::Ordering::Less => 0b1000,
                core::cmp::Ordering::Equal => 0b0110,
                core::cmp::Ordering::Greater => 0b0010,
            };
            let actual = scalar_compare(u64::from(lhs), u64::from(rhs), 32, 0).unwrap();
            assert_eq!(actual, expected, "single lhs={lhs:#010x} rhs={rhs:#010x}");
            checked += 1;
        }
        assert!(checked > 3_000, "deterministic sample should cover enough finite inputs");
    }

    #[test]
    fn scalar_compare_randomized_finite_double_results_match_ieee_reference() {
        let mut seed = 0xFC4F_5A22_9876_5432u64;
        let mut checked = 0usize;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let lhs = seed;
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let rhs = seed;
            if lhs & 0x7FF0_0000_0000_0000 == 0x7FF0_0000_0000_0000
                || rhs & 0x7FF0_0000_0000_0000 == 0x7FF0_0000_0000_0000
            {
                continue;
            }
            let expected = match f64::from_bits(lhs).partial_cmp(&f64::from_bits(rhs)).unwrap() {
                core::cmp::Ordering::Less => 0b1000,
                core::cmp::Ordering::Equal => 0b0110,
                core::cmp::Ordering::Greater => 0b0010,
            };
            let actual = scalar_compare(lhs, rhs, 64, 0).unwrap();
            assert_eq!(actual, expected, "double lhs={lhs:#018x} rhs={rhs:#018x}");
            checked += 1;
        }
        assert!(checked > 3_000, "deterministic sample should cover enough finite inputs");
    }

    #[test]
    fn scalar_sqrt_computes_exact_single_and_double_results() {
        let (single, single_flags) = scalar_sqrt(f32::to_bits(4.0) as u64, 32, 0).unwrap();
        assert_eq!(single as u32, f32::to_bits(2.0));
        assert_eq!(single_flags, 0);

        let (double, double_flags) = scalar_sqrt(f64::to_bits(9.0), 64, 0).unwrap();
        assert_eq!(double, f64::to_bits(3.0));
        assert_eq!(double_flags, 0);
    }

    #[test]
    fn scalar_sqrt_rounds_inexact_results_and_preserves_signed_zero() {
        let (single, single_flags) = scalar_sqrt(f32::to_bits(2.0) as u64, 32, 0).unwrap();
        assert_eq!(single as u32, f32::sqrt(2.0).to_bits());
        assert_eq!(single_flags, 1 << 4);

        let (double, double_flags) = scalar_sqrt(f64::to_bits(2.0), 64, 0).unwrap();
        assert_eq!(double, f64::sqrt(2.0).to_bits());
        assert_eq!(double_flags, 1 << 4);

        let (positive_zero, positive_flags) = scalar_sqrt(0, 32, 0).unwrap();
        assert_eq!(positive_zero, 0);
        assert_eq!(positive_flags, 0);

        let (negative_zero, negative_flags) = scalar_sqrt(0x8000_0000, 32, 0).unwrap();
        assert_eq!(negative_zero as u32, 0x8000_0000);
        assert_eq!(negative_flags, 0);
    }

    #[test]
    fn scalar_sqrt_handles_smallest_and_largest_subnormal_inputs() {
        for bits in [1u32, 2, 0x007F_FFFF] {
            let expected = f32::sqrt(f32::from_bits(bits)).to_bits();
            let (actual, flags) = scalar_sqrt(u64::from(bits), 32, 0).unwrap();
            assert_eq!(actual as u32, expected, "single input={bits:#010x}");
            let expected_flags = if bits == 2 { 0 } else { 1 << 4 };
            assert_eq!(flags & (1 << 4), expected_flags, "single input={bits:#010x}");
            assert_ne!(actual as u32 & 0x7F80_0000, 0, "sqrt subnormal input has a normal result");
        }
        for bits in [1u64, 2, 0x000F_FFFF_FFFF_FFFF] {
            let expected = f64::sqrt(f64::from_bits(bits)).to_bits();
            let (actual, flags) = scalar_sqrt(bits, 64, 0).unwrap();
            assert_eq!(actual, expected, "double input={bits:#018x}");
            let expected_flags = if bits == 1 { 0 } else { 1 << 4 };
            assert_eq!(flags & (1 << 4), expected_flags, "double input={bits:#018x}");
            assert_ne!(actual & 0x7FF0_0000_0000_0000, 0, "sqrt subnormal input has a normal result");
        }
    }

    #[test]
    fn scalar_sqrt_rejects_negative_nonzero_nonfinite_and_unsupported_modes() {
        assert_eq!(
            scalar_sqrt(f32::to_bits(-1.0) as u64, 32, 0),
            Err(ScalarSqrtError::NegativeOperand)
        );
        assert_eq!(
            scalar_sqrt(f64::INFINITY.to_bits(), 64, 0),
            Err(ScalarSqrtError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_sqrt(f32::NAN.to_bits() as u64, 32, 0),
            Err(ScalarSqrtError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_sqrt(f64::to_bits(2.0), 64, 1 << 22),
            Err(ScalarSqrtError::UnsupportedFpcr)
        );
        assert_eq!(
            scalar_sqrt(1, 16, 0),
            Err(ScalarSqrtError::UnsupportedElementWidth)
        );
    }

    #[test]
    fn scalar_sqrt_randomized_finite_single_results_match_ieee_reference() {
        let mut seed = 0x5A7F_5A11_5EED_1234u64;
        let mut checked = 0usize;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let input = (seed as u32) & 0x7FFF_FFFF;
            if input & 0x7F80_0000 == 0x7F80_0000 {
                continue;
            }
            let expected = f32::from_bits(input).sqrt().to_bits();
            let (actual, _) = scalar_sqrt(u64::from(input), 32, 0).unwrap();
            assert_eq!(actual as u32, expected, "single input={input:#010x}");
            checked += 1;
        }
        assert!(checked > 3_000, "deterministic sample should cover enough finite inputs");
    }

    #[test]
    fn scalar_sqrt_randomized_finite_double_results_match_ieee_reference() {
        let mut seed = 0x5A7F_5A22_9876_5432u64;
        let mut checked = 0usize;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let input = seed & 0x7FFF_FFFF_FFFF_FFFF;
            if input & 0x7FF0_0000_0000_0000 == 0x7FF0_0000_0000_0000 {
                continue;
            }
            let expected = f64::from_bits(input).sqrt().to_bits();
            let (actual, _) = scalar_sqrt(input, 64, 0).unwrap();
            assert_eq!(actual, expected, "double input={input:#018x}");
            checked += 1;
        }
        assert!(checked > 3_000, "deterministic sample should cover enough finite inputs");
    }

    #[test]
    fn scalar_fnmadd_computes_architectural_single_and_double_results() {
        // A64 FNMADD is -(Sn * Sm) - Sa.
        let (single, single_flags) = scalar_fnmadd(
            f32::to_bits(2.0) as u64,
            f32::to_bits(3.0) as u64,
            f32::to_bits(10.0) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(single as u32, f32::to_bits(-16.0));
        assert_eq!(single_flags, 0);

        let (double, double_flags) = scalar_fnmadd(
            f64::to_bits(-1.25),
            f64::to_bits(4.0),
            f64::to_bits(0.5),
            64,
            0,
        ).unwrap();
        assert_eq!(double, f64::to_bits(4.5));
        assert_eq!(double_flags, 0);
    }

    #[test]
    fn scalar_fnmadd_is_fused_and_rounds_only_once() {
        let lhs = 0x3F80_0001u32;
        let rhs = 0x3F7F_FFFFu32;
        let addend = 0xBF80_0000u32; // -1 distinguishes fused and separate results
        let expected = (-f32::from_bits(lhs))
            .mul_add(f32::from_bits(rhs), -f32::from_bits(addend))
            .to_bits();
        let rounded_product = f32::from_bits(lhs) * f32::from_bits(rhs);
        let separate = (-rounded_product - f32::from_bits(addend)).to_bits();
        assert_ne!(expected, separate, "fixture must distinguish fused from separate operations");

        let (actual, flags) = scalar_fnmadd(
            u64::from(lhs), u64::from(rhs), u64::from(addend), 32, 0,
        ).unwrap();
        assert_eq!(actual as u32, expected);
        assert_eq!(flags, 0);
    }

    #[test]
    fn scalar_fnmadd_handles_signed_zero_subnormals_and_fused_overflow_cancellation() {
        // FNMADD negates both signed-zero terms; both positive zeros yield +0.
        let (negative_zero, negative_flags) =
            scalar_fnmadd(0, 0x3F80_0000, 0, 32, 0).unwrap();
        assert_eq!(negative_zero as u32, 0x8000_0000);
        assert_eq!(negative_flags, 0);

        // Both source terms start negative, so FNMADD turns both into +0.
        let (positive_zero_from_negative_terms, flags) =
            scalar_fnmadd(0x8000_0000, 0x3F80_0000, 0x8000_0000, 32, 0).unwrap();
        assert_eq!(positive_zero_from_negative_terms as u32, 0);
        assert_eq!(flags, 0);

        let (tiny, tiny_flags) = scalar_fnmadd(1, 0x3F00_0000, 0, 32, 0).unwrap();
        assert_eq!(tiny as u32, 0x8000_0000);
        assert_eq!(tiny_flags, (1 << 3) | (1 << 4));

        let (exact_subnormal, exact_flags) =
            scalar_fnmadd(1, 0x4000_0000, 0, 32, 0).unwrap();
        assert_eq!(exact_subnormal as u32, 0x8000_0002);
        assert_eq!(exact_flags, 0);

        // A separate product rounds to +infinity, but exact fused evaluation
        // cancels it to the finite result -MAX.
        let (cancelled, cancelled_flags) =
            scalar_fnmadd(f64::MAX.to_bits(), f64::to_bits(2.0), (-f64::MAX).to_bits(), 64, 0).unwrap();
        assert_eq!(cancelled, (-f64::MAX).to_bits());
        assert_eq!(cancelled_flags, 0);

        let (overflow, overflow_flags) =
            scalar_fnmadd(f32::MAX.to_bits() as u64, f32::to_bits(2.0) as u64, 0, 32, 0).unwrap();
        assert_eq!(overflow as u32, f32::NEG_INFINITY.to_bits());
        assert_eq!(overflow_flags, (1 << 2) | (1 << 4));
    }

    #[test]
    fn scalar_fnmadd_rejects_nonfinite_operands_and_unsupported_modes() {
        assert_eq!(
            scalar_fnmadd(f32::INFINITY.to_bits() as u64, 0, 0, 32, 0),
            Err(ScalarFmaError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_fnmadd(0, 0, f64::NAN.to_bits(), 64, 0),
            Err(ScalarFmaError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_fnmadd(1, 1, 1, 32, 1 << 22),
            Err(ScalarFmaError::UnsupportedFpcr)
        );
        assert_eq!(
            scalar_fnmadd(1, 1, 1, 16, 0),
            Err(ScalarFmaError::UnsupportedElementWidth)
        );
    }

    #[test]
    fn scalar_fnmadd_randomized_finite_single_results_match_ieee_reference() {
        let mut seed = 0xF1A0_5A11_5EED_1234u64;
        let mut checked = 0usize;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let lhs = seed as u32;
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let rhs = seed as u32;
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let addend = seed as u32;
            if [lhs, rhs, addend].iter().any(|bits| bits & 0x7F80_0000 == 0x7F80_0000) {
                continue;
            }
            let expected = (-f32::from_bits(lhs))
                .mul_add(f32::from_bits(rhs), -f32::from_bits(addend))
                .to_bits();
            let (actual, _) = scalar_fnmadd(
                u64::from(lhs), u64::from(rhs), u64::from(addend), 32, 0,
            ).unwrap();
            assert_eq!(actual as u32, expected, "single lhs={lhs:#010x} rhs={rhs:#010x} addend={addend:#010x}");
            checked += 1;
        }
        assert!(checked > 3_000, "deterministic sample should cover enough finite inputs");
    }

    #[test]
    fn scalar_fnmadd_randomized_finite_double_results_match_ieee_reference() {
        let mut seed = 0xF1A0_5A22_9876_5432u64;
        let mut checked = 0usize;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let lhs = seed;
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let rhs = seed;
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let addend = seed;
            let finite = |bits: u64| bits & 0x7FF0_0000_0000_0000 != 0x7FF0_0000_0000_0000;
            if !finite(lhs) || !finite(rhs) || !finite(addend) {
                continue;
            }
            let expected = (-f64::from_bits(lhs))
                .mul_add(f64::from_bits(rhs), -f64::from_bits(addend))
                .to_bits();
            let (actual, _) = scalar_fnmadd(lhs, rhs, addend, 64, 0).unwrap();
            assert_eq!(actual, expected, "double lhs={lhs:#018x} rhs={rhs:#018x} addend={addend:#018x}");
            checked += 1;
        }
        assert!(checked > 3_000, "deterministic sample should cover enough finite inputs");
    }

    #[test]
    fn scalar_fmsub_computes_architectural_single_and_double_results() {
        // A64 FMSUB is Sa - (Sn * Sm), equivalently (-Sn * Sm) + Sa.
        let (single, single_flags) = scalar_fmsub(
            f32::to_bits(2.0) as u64,
            f32::to_bits(3.0) as u64,
            f32::to_bits(10.0) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(single as u32, f32::to_bits(4.0));
        assert_eq!(single_flags, 0);

        let (double, double_flags) = scalar_fmsub(
            f64::to_bits(-1.25),
            f64::to_bits(4.0),
            f64::to_bits(0.5),
            64,
            0,
        ).unwrap();
        assert_eq!(double, f64::to_bits(5.5));
        assert_eq!(double_flags, 0);
    }

    #[test]
    fn scalar_fmsub_is_fused_and_rounds_only_once() {
        let lhs = 0x3F80_0001u32; // 1 + 2^-23
        let rhs = 0x3F7F_FFFFu32; // 1 - 2^-24
        let addend = 0x3F80_0000u32; // +1, nearly cancels the negated product
        let expected = (-f32::from_bits(lhs))
            .mul_add(f32::from_bits(rhs), f32::from_bits(addend))
            .to_bits();
        let rounded_product = f32::from_bits(lhs) * f32::from_bits(rhs);
        let separate = (-rounded_product + f32::from_bits(addend)).to_bits();
        assert_ne!(expected, separate, "fixture must distinguish fused from separate operations");

        let (actual, flags) = scalar_fmsub(
            u64::from(lhs),
            u64::from(rhs),
            u64::from(addend),
            32,
            0,
        ).unwrap();
        assert_eq!(actual as u32, expected);
        assert_eq!(flags, 0);
    }

    #[test]
    fn scalar_fmsub_handles_signed_zero_subnormals_and_fused_overflow_cancellation() {
        // Negating the product sign makes +0 + -0 an exact cancellation (+0).
        let (positive_zero, positive_zero_flags) =
            scalar_fmsub(0x8000_0000, 0x3F80_0000, 0x8000_0000, 32, 0).unwrap();
        assert_eq!(positive_zero as u32, 0);
        assert_eq!(positive_zero_flags, 0);

        // The product and addend are both negative zero after FMSUB's sign rule.
        let (negative_zero, negative_zero_flags) =
            scalar_fmsub(0, 0x3F80_0000, 0x8000_0000, 32, 0).unwrap();
        assert_eq!(negative_zero as u32, 0x8000_0000);
        assert_eq!(negative_zero_flags, 0);

        let (tiny, tiny_flags) = scalar_fmsub(1, 0x3F00_0000, 0, 32, 0).unwrap();
        assert_eq!(tiny as u32, 0x8000_0000);
        assert_eq!(tiny_flags, (1 << 3) | (1 << 4));

        let (exact_subnormal, exact_flags) =
            scalar_fmsub(1, 0x4000_0000, 0, 32, 0).unwrap();
        assert_eq!(exact_subnormal as u32, 0x8000_0002);
        assert_eq!(exact_flags, 0);

        // The exact fused result is -MAX; separately rounding the product
        // would overflow to -infinity before the addend could cancel it.
        let (cancelled, cancelled_flags) =
            scalar_fmsub(f64::MAX.to_bits(), f64::to_bits(2.0), f64::MAX.to_bits(), 64, 0).unwrap();
        assert_eq!(cancelled, (-f64::MAX).to_bits());
        assert_eq!(cancelled_flags, 0);

        let (overflow, overflow_flags) =
            scalar_fmsub(f32::MAX.to_bits() as u64, f32::to_bits(2.0) as u64, 0, 32, 0).unwrap();
        assert_eq!(overflow as u32, f32::NEG_INFINITY.to_bits());
        assert_eq!(overflow_flags, (1 << 2) | (1 << 4));
    }

    #[test]
    fn scalar_fmsub_rejects_nonfinite_operands_and_unsupported_modes() {
        assert_eq!(
            scalar_fmsub(f32::INFINITY.to_bits() as u64, 0, 0, 32, 0),
            Err(ScalarFmaError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_fmsub(0, 0, f64::NAN.to_bits(), 64, 0),
            Err(ScalarFmaError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_fmsub(1, 1, 1, 32, 1 << 22),
            Err(ScalarFmaError::UnsupportedFpcr)
        );
        assert_eq!(
            scalar_fmsub(1, 1, 1, 16, 0),
            Err(ScalarFmaError::UnsupportedElementWidth)
        );
    }

    #[test]
    fn scalar_fmsub_randomized_finite_single_results_match_ieee_reference() {
        let mut seed = 0xF5B5_5A11_5EED_1234u64;
        let mut checked = 0usize;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let lhs = seed as u32;
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let rhs = seed as u32;
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let addend = seed as u32;
            if [lhs, rhs, addend].iter().any(|bits| bits & 0x7F80_0000 == 0x7F80_0000) {
                continue;
            }
            let expected = (-f32::from_bits(lhs))
                .mul_add(f32::from_bits(rhs), f32::from_bits(addend))
                .to_bits();
            let (actual, _) =
                scalar_fmsub(u64::from(lhs), u64::from(rhs), u64::from(addend), 32, 0).unwrap();
            assert_eq!(actual as u32, expected, "single lhs={lhs:#010x} rhs={rhs:#010x} addend={addend:#010x}");
            checked += 1;
        }
        assert!(checked > 3_000, "deterministic sample should cover enough finite inputs");
    }

    #[test]
    fn scalar_fmsub_randomized_finite_double_results_match_ieee_reference() {
        let mut seed = 0xF5B5_5A22_9876_5432u64;
        let mut checked = 0usize;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let lhs = seed;
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let rhs = seed;
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let addend = seed;
            let finite = |bits: u64| bits & 0x7FF0_0000_0000_0000 != 0x7FF0_0000_0000_0000;
            if !finite(lhs) || !finite(rhs) || !finite(addend) {
                continue;
            }
            let expected = (-f64::from_bits(lhs))
                .mul_add(f64::from_bits(rhs), f64::from_bits(addend))
                .to_bits();
            let (actual, _) = scalar_fmsub(lhs, rhs, addend, 64, 0).unwrap();
            assert_eq!(actual, expected, "double lhs={lhs:#018x} rhs={rhs:#018x} addend={addend:#018x}");
            checked += 1;
        }
        assert!(checked > 3_000, "deterministic sample should cover enough finite inputs");
    }

    #[test]
    fn scalar_fma_computes_exact_single_and_double_results() {
        let (single, single_flags) = scalar_fma(
            f32::to_bits(1.5) as u64,
            f32::to_bits(2.0) as u64,
            f32::to_bits(0.5) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(single as u32, f32::to_bits(3.5));
        assert_eq!(single_flags, 0);

        let (double, double_flags) = scalar_fma(
            f64::to_bits(-1.25),
            f64::to_bits(4.0),
            f64::to_bits(0.5),
            64,
            0,
        ).unwrap();
        assert_eq!(double, f64::to_bits(-4.5));
        assert_eq!(double_flags, 0);
    }

    #[test]
    fn scalar_fma_is_fused_and_rounds_only_once() {
        let lhs = 0x3F80_0001u32; // 1 + 2^-23
        let rhs = 0x3F7F_FFFFu32; // 1 - 2^-24
        let addend = 0xBF80_0000u32; // -1
        let expected = f32::from_bits(lhs)
            .mul_add(f32::from_bits(rhs), f32::from_bits(addend))
            .to_bits();
        let rounded_product = f32::from_bits(lhs) * f32::from_bits(rhs);
        let separate = (rounded_product + f32::from_bits(addend)).to_bits();
        assert_ne!(expected, separate, "fixture must distinguish fused from separate operations");
        let (actual, flags) = scalar_fma(
            u64::from(lhs),
            u64::from(rhs),
            u64::from(addend),
            32,
            0,
        ).unwrap();
        assert_eq!(actual as u32, expected);
        assert_eq!(flags, 0);
    }

    #[test]
    fn scalar_fma_handles_exact_cancellation_signed_zero_and_subnormal_underflow() {
        let (cancellation, cancellation_flags) = scalar_fma(
            f32::to_bits(2.0) as u64,
            f32::to_bits(3.0) as u64,
            f32::to_bits(-6.0) as u64,
            32,
            0,
        ).unwrap();
        assert_eq!(cancellation as u32, 0);
        assert_eq!(cancellation_flags, 0);

        let (negative_zero, negative_zero_flags) = scalar_fma(
            0x8000_0000,
            f32::to_bits(2.0) as u64,
            0x8000_0000,
            32,
            0,
        ).unwrap();
        assert_eq!(negative_zero as u32, 0x8000_0000);
        assert_eq!(negative_zero_flags, 0);

        let (underflow, underflow_flags) = scalar_fma(
            1,
            0x3F00_0000,
            0,
            32,
            0,
        ).unwrap();
        assert_eq!(underflow as u32, 0);
        assert_eq!(underflow_flags, (1 << 3) | (1 << 4));

        let (exact_subnormal, exact_subnormal_flags) = scalar_fma(
            1,
            f32::to_bits(2.0) as u64,
            0,
            32,
            0,
        ).unwrap();
        assert_eq!(exact_subnormal as u32, 2);
        assert_eq!(exact_subnormal_flags, 0);
    }

    #[test]
    fn scalar_fma_preserves_fused_overflow_and_sticky_status() {
        let (overflow, flags) = scalar_fma(
            f32::MAX.to_bits() as u64,
            f32::to_bits(2.0) as u64,
            0,
            32,
            0,
        ).unwrap();
        assert_eq!(overflow as u32, f32::INFINITY.to_bits());
        assert_eq!(flags, (1 << 2) | (1 << 4));

        // A product that would overflow if rounded separately is
        // cancelled by the finite addend in the exact fused operation.
        let (cancelled, cancelled_flags) = scalar_fma(
            f64::MAX.to_bits(),
            f64::to_bits(2.0),
            f64::to_bits(-f64::MAX),
            64,
            0,
        ).unwrap();
        assert_eq!(cancelled, f64::MAX.to_bits());
        assert_eq!(cancelled_flags, 0);
    }

    #[test]
    fn scalar_fma_rejects_nonfinite_operands_and_nondefault_fpcr() {
        assert_eq!(
            scalar_fma(f32::INFINITY.to_bits() as u64, 0, 0, 32, 0),
            Err(ScalarFmaError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_fma(0, 0, f64::NAN.to_bits(), 64, 0),
            Err(ScalarFmaError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_fma(1, 1, 1, 32, 1 << 22),
            Err(ScalarFmaError::UnsupportedFpcr)
        );
        assert_eq!(
            scalar_fma(1, 1, 1, 16, 0),
            Err(ScalarFmaError::UnsupportedElementWidth)
        );
    }

    #[test]
    fn scalar_fma_randomized_finite_single_results_match_ieee_reference() {
        let mut seed = 0xF00D_FA11_5EED_1234u64;
        let mut checked = 0usize;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let lhs = seed as u32;
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let rhs = seed as u32;
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let addend = seed as u32;
            if [lhs, rhs, addend].iter().any(|bits| bits & 0x7F80_0000 == 0x7F80_0000) {
                continue;
            }
            let expected = f32::from_bits(lhs)
                .mul_add(f32::from_bits(rhs), f32::from_bits(addend))
                .to_bits();
            let (actual, _) = scalar_fma(
                u64::from(lhs),
                u64::from(rhs),
                u64::from(addend),
                32,
                0,
            ).unwrap();
            assert_eq!(actual as u32, expected, "single lhs={lhs:#010x} rhs={rhs:#010x} addend={addend:#010x}");
            checked += 1;
        }
        assert!(checked > 3_000, "deterministic sample should cover enough finite inputs");
    }

    #[test]
    fn scalar_fma_randomized_finite_double_results_match_ieee_reference() {
        let mut seed = 0xF00D_FA22_9876_5432u64;
        let mut checked = 0usize;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let lhs = seed;
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let rhs = seed;
            seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3_037_000_493);
            let addend = seed;
            let finite = |bits: u64| bits & 0x7FF0_0000_0000_0000 != 0x7FF0_0000_0000_0000;
            if !finite(lhs) || !finite(rhs) || !finite(addend) {
                continue;
            }
            let expected = f64::from_bits(lhs)
                .mul_add(f64::from_bits(rhs), f64::from_bits(addend))
                .to_bits();
            let (actual, _) = scalar_fma(lhs, rhs, addend, 64, 0).unwrap();
            assert_eq!(actual, expected, "double lhs={lhs:#018x} rhs={rhs:#018x} addend={addend:#018x}");
            checked += 1;
        }
        assert!(checked > 3_000, "deterministic sample should cover enough finite inputs");
    }

    #[test]
    fn rejects_invalid_register_width_and_lane_without_mutation() {
        let mut file = A64VectorRegisterFile::default();
        assert_eq!(file.write_lane(32, 8, 0, 1), Err(VectorRegisterError::RegisterOutOfRange));
        assert_eq!(file.write_lane(0, 24, 0, 1), Err(VectorRegisterError::UnsupportedElementWidth));
        assert_eq!(file.write_lane(0, 128, 1, 1), Err(VectorRegisterError::LaneOutOfRange));
        assert_eq!(file.read_raw(0).unwrap(), 0);
    }

    #[test]
    fn scalar_min_max_number_uses_number_if_one_operand_is_nan() {
        let quiet_nan = 0x7FC0_1234u64;
        let signaling_nan = 0x7F80_1234u64;
        let number = f32::to_bits(-4.5) as u64;
        assert_eq!(scalar_min_max_number(quiet_nan, number, 32, 0, true), Ok((number, 0)));
        assert_eq!(scalar_min_max_number(number, quiet_nan, 32, 0, false), Ok((number, 0)));
        assert_eq!(scalar_min_max_number(signaling_nan, number, 32, 0, true), Ok((number, 1)));
        assert_eq!(scalar_min_max_number(number, signaling_nan, 32, 0, false), Ok((number, 1)));
        assert_eq!(
            scalar_min_max_number(quiet_nan, signaling_nan, 32, 0, true),
            Err(ScalarMinMaxError::NonFiniteOperand)
        );
        assert_eq!(
            scalar_min_max_number(number, number, 32, 1 << 24, true),
            Err(ScalarMinMaxError::UnsupportedFpcr)
        );
    }

}
