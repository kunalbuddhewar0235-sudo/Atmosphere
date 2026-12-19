//! AArch64 Advanced SIMD register-file primitives.
//!
//! This phase models the architectural 128-bit V0..V31 bank and bounded
//! little-endian lane access. Instruction decoding and FP exception semantics
//! are intentionally separate follow-up work; this module does not claim SIMD
//! instruction execution support.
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
    fn rejects_invalid_register_width_and_lane_without_mutation() {
        let mut file = A64VectorRegisterFile::default();
        assert_eq!(file.write_lane(32, 8, 0, 1), Err(VectorRegisterError::RegisterOutOfRange));
        assert_eq!(file.write_lane(0, 24, 0, 1), Err(VectorRegisterError::UnsupportedElementWidth));
        assert_eq!(file.write_lane(0, 128, 1, 1), Err(VectorRegisterError::LaneOutOfRange));
        assert_eq!(file.read_raw(0).unwrap(), 0);
    }
}
