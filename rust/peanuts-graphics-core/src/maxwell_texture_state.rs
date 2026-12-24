//! Ordered capture of Maxwell B197 texture and sampler descriptor pools.
//!
//! This records pool bases and inclusive maximum indices from the guest method
//! stream. It intentionally does not guess descriptor indices, dimensions, or
//! backing ranges: the shader's sampled-texture operands and exact TIC/TSC bytes
//! must be resolved by the resource pipeline before a VkImage is created.

use crate::maxwell_render_state::RawMethodValue;

pub const APPLY_UNHANDLED: i32 = 0;
pub const APPLY_RECOGNIZED: i32 = 1;
pub const APPLY_INVALID_METHOD: i32 = -1;
pub const APPLY_INVALID_ADDRESS: i32 = -2;

const SELECT_MAXWELL_TEXTURE_HEADERS: u16 = 0x0f10;
const SET_TEX_SAMPLER_POOL_A: u16 = 0x155c;
const SET_TEX_SAMPLER_POOL_B: u16 = 0x1560;
const SET_TEX_SAMPLER_POOL_C: u16 = 0x1564;
const SET_TEX_HEADER_POOL_A: u16 = 0x1574;
const SET_TEX_HEADER_POOL_B: u16 = 0x1578;
const SET_TEX_HEADER_POOL_C: u16 = 0x157c;
const MAX_GUEST_GPU_VA: u64 = (1u64 << 40) - 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellDescriptorPoolState {
    pub address: u64,
    pub upper_valid: u32,
    pub lower_valid: u32,
    /// B197's MAXIMUM_INDEX field is inclusive, not a descriptor count.
    pub maximum_index: RawMethodValue,
}

impl MaxwellDescriptorPoolState {
    pub const fn address_valid(&self) -> bool {
        self.upper_valid != 0 && self.lower_valid != 0 && self.address != 0
    }

    pub fn descriptor_gpu_va(&self, index: u32, descriptor_bytes: u32) -> Option<u64> {
        if !self.address_valid()
            || self.maximum_index.valid == 0
            || index > self.maximum_index.raw
            || descriptor_bytes == 0
        {
            return None;
        }
        let offset = u64::from(index).checked_mul(u64::from(descriptor_bytes))?;
        let address = self.address.checked_add(offset)?;
        let end = address.checked_add(u64::from(descriptor_bytes))?;
        if address > MAX_GUEST_GPU_VA || end.saturating_sub(1) > MAX_GUEST_GPU_VA {
            return None;
        }
        Some(address)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellTextureSubchannelState {
    pub texture_header_pool: MaxwellDescriptorPoolState,
    pub texture_sampler_pool: MaxwellDescriptorPoolState,
    /// Raw SELECT_MAXWELL_TEXTURE_HEADERS mode. Kept uninterpreted until its
    /// selector semantics and indexed/legacy header interactions are verified.
    pub select_texture_headers: RawMethodValue,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellTextureStateCapture {
    pub subchannels: [MaxwellTextureSubchannelState; 8],
    pub write_count: u64,
}

fn capture_pool_address(
    pool: &mut MaxwellDescriptorPoolState,
    upper: bool,
    value: u32,
) -> i32 {
    if upper {
        if value > 0xff {
            return APPLY_INVALID_ADDRESS;
        }
        pool.address = (pool.address & 0xffff_ffff) | (u64::from(value) << 32);
        pool.upper_valid = 1;
    } else {
        pool.address = (pool.address & 0xffff_ffff_0000_0000) | u64::from(value);
        pool.lower_valid = 1;
    }
    if pool.address > MAX_GUEST_GPU_VA {
        return APPLY_INVALID_ADDRESS;
    }
    APPLY_RECOGNIZED
}

/// Apply one B197 texture-pool method to an isolated command-state candidate.
pub(crate) fn apply_one(
    state: &mut MaxwellTextureStateCapture,
    subchannel: u8,
    method: u16,
    value: u32,
) -> i32 {
    if subchannel >= 8 || method > 0x7ffc || method & 3 != 0 {
        return APPLY_INVALID_METHOD;
    }
    let sub = &mut state.subchannels[usize::from(subchannel)];
    let status = match method {
        SELECT_MAXWELL_TEXTURE_HEADERS => {
            sub.select_texture_headers = RawMethodValue { raw: value, valid: 1 };
            APPLY_RECOGNIZED
        }
        SET_TEX_SAMPLER_POOL_A => capture_pool_address(&mut sub.texture_sampler_pool, true, value),
        SET_TEX_SAMPLER_POOL_B => capture_pool_address(&mut sub.texture_sampler_pool, false, value),
        SET_TEX_SAMPLER_POOL_C => {
            sub.texture_sampler_pool.maximum_index = RawMethodValue {
                raw: value & 0x000f_ffff,
                valid: 1,
            };
            APPLY_RECOGNIZED
        }
        SET_TEX_HEADER_POOL_A => capture_pool_address(&mut sub.texture_header_pool, true, value),
        SET_TEX_HEADER_POOL_B => capture_pool_address(&mut sub.texture_header_pool, false, value),
        SET_TEX_HEADER_POOL_C => {
            sub.texture_header_pool.maximum_index = RawMethodValue {
                raw: value & 0x003f_ffff,
                valid: 1,
            };
            APPLY_RECOGNIZED
        }
        _ => return APPLY_UNHANDLED,
    };
    if status == APPLY_RECOGNIZED {
        state.write_count = match state.write_count.checked_add(1) {
            Some(count) => count,
            None => return APPLY_INVALID_METHOD,
        };
    }
    status
}

pub const fn abi_self_check() -> bool {
    core::mem::size_of::<MaxwellDescriptorPoolState>() == 24
        && core::mem::size_of::<MaxwellTextureSubchannelState>() == 56
        && core::mem::size_of::<MaxwellTextureStateCapture>() == 456
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_tic_tsc_pools_in_order_and_resolves_bounded_entries() {
        let mut s = MaxwellTextureStateCapture::default();
        assert_eq!(apply_one(&mut s, 0, SET_TEX_HEADER_POOL_A, 0x12), APPLY_RECOGNIZED);
        assert_eq!(apply_one(&mut s, 0, SET_TEX_HEADER_POOL_B, 0x3456_7000), APPLY_RECOGNIZED);
        assert_eq!(apply_one(&mut s, 0, SET_TEX_HEADER_POOL_C, 3), APPLY_RECOGNIZED);
        assert_eq!(apply_one(&mut s, 0, SET_TEX_SAMPLER_POOL_A, 0x13), APPLY_RECOGNIZED);
        assert_eq!(apply_one(&mut s, 0, SET_TEX_SAMPLER_POOL_B, 0x1000_0000), APPLY_RECOGNIZED);
        assert_eq!(apply_one(&mut s, 0, SET_TEX_SAMPLER_POOL_C, 7), APPLY_RECOGNIZED);
        let sub = s.subchannels[0];
        assert_eq!(sub.texture_header_pool.address, 0x12_3456_7000);
        assert_eq!(sub.texture_header_pool.descriptor_gpu_va(3, 32), Some(0x12_3456_7060));
        assert_eq!(sub.texture_header_pool.descriptor_gpu_va(4, 32), None);
        assert_eq!(sub.texture_sampler_pool.descriptor_gpu_va(7, 32), Some(0x13_1000_00e0));
        assert_eq!(s.write_count, 6);
    }

    #[test]
    fn rejects_invalid_upper_address_and_keeps_raw_selector() {
        let mut s = MaxwellTextureStateCapture::default();
        assert_eq!(apply_one(&mut s, 0, SET_TEX_HEADER_POOL_A, 0x100), APPLY_INVALID_ADDRESS);
        assert_eq!(s.subchannels[0].texture_header_pool.upper_valid, 0);
        assert_eq!(apply_one(&mut s, 0, SELECT_MAXWELL_TEXTURE_HEADERS, 0x1234), APPLY_RECOGNIZED);
        assert_eq!(s.subchannels[0].select_texture_headers.raw, 0x1234);
    }

    #[test]
    fn subchannels_are_isolated_and_descriptor_addresses_are_overflow_checked() {
        let mut s = MaxwellTextureStateCapture::default();
        apply_one(&mut s, 1, SET_TEX_HEADER_POOL_A, 0xff);
        apply_one(&mut s, 1, SET_TEX_HEADER_POOL_B, 0xffff_ffc0);
        apply_one(&mut s, 1, SET_TEX_HEADER_POOL_C, 0x3f_ffff);
        assert_eq!(s.subchannels[0].texture_header_pool.address, 0);
        assert_eq!(s.subchannels[1].texture_header_pool.descriptor_gpu_va(2, 32), None);
    }
}
