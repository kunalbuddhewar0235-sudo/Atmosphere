//! Pure-Rust Maxwell B197 graphics pipeline state capture for live draws.
//!
//! Captures depth-test/write/func state, TIC/TSC descriptor pool bases,
//! per-stage bound constant-buffer `(address, size)` entries, and the bindless
//! texture constant-buffer slot directly from verified MIT-licensed
//! `NVIDIA/open-gpu-doc/classes/3d/clb197.h` method offsets and bitfields.
//!
//! Kept separate from `maxwell_render_state.rs` and `maxwell_shader_state.rs`
//! so existing C-ABI struct layouts remain completely unchanged.

use crate::maxwell_vulkan_graphics_pipeline::GraphicsPipelineDepthState;
use ash::vk;

pub const MAX_CONSTBUF_STAGE_GROUPS: usize = 5;
pub const MAX_CONSTBUF_SLOTS: usize = 18;
pub const MAX_GUEST_GPU_VA: u64 = (1u64 << 40) - 1;

/// `NVB197_SET_DEPTH_TEST` (bit 0 = ENABLE).
pub const METHOD_SET_DEPTH_TEST: u16 = 0x12cc;
/// `NVB197_SET_DEPTH_WRITE` (bit 0 = ENABLE).
pub const METHOD_SET_DEPTH_WRITE: u16 = 0x12e8;
/// `NVB197_SET_DEPTH_FUNC` (OGL `0x200..=0x207` or D3D `1..=8`).
pub const METHOD_SET_DEPTH_FUNC: u16 = 0x130c;

/// `NVB197_SET_TEX_SAMPLER_POOL_A/B/C`.
pub const METHOD_SET_TEX_SAMPLER_POOL_A: u16 = 0x155c;
pub const METHOD_SET_TEX_SAMPLER_POOL_B: u16 = 0x1560;
pub const METHOD_SET_TEX_SAMPLER_POOL_C: u16 = 0x1564;

/// `NVB197_SET_TEX_HEADER_POOL_A/B/C`.
pub const METHOD_SET_TEX_HEADER_POOL_A: u16 = 0x1574;
pub const METHOD_SET_TEX_HEADER_POOL_B: u16 = 0x1578;
pub const METHOD_SET_TEX_HEADER_POOL_C: u16 = 0x157c;

/// `NVB197_SET_CONSTANT_BUFFER_SELECTOR_A/B/C`.
pub const METHOD_SET_CONSTANT_BUFFER_SELECTOR_A: u16 = 0x2380;
pub const METHOD_SET_CONSTANT_BUFFER_SELECTOR_B: u16 = 0x2384;
pub const METHOD_SET_CONSTANT_BUFFER_SELECTOR_C: u16 = 0x2388;

/// `NVB197_BIND_GROUP_CONSTANT_BUFFER(j)` for `j in 0..5` (`0x2410 + j * 32`).
pub const METHOD_BIND_GROUP_CONSTANT_BUFFER_BASE: u16 = 0x2410;
pub const METHOD_BIND_GROUP_CONSTANT_BUFFER_STRIDE: u16 = 0x20;

/// `NVB197_SET_BINDLESS_TEXTURE` (bits 4:0 = constant-buffer slot).
pub const METHOD_SET_BINDLESS_TEXTURE: u16 = 0x2608;

/// Maxwell B197 constant-buffer bind group index matching `BIND_GROUP(j)`.
pub const B197_STAGE_GROUP_VERTEX: usize = 0;
pub const B197_STAGE_GROUP_FRAGMENT: usize = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellPipelineStateError {
    InvalidDepthFunc(u32),
    InvalidAddressUpper(u32),
    InvalidConstbufSlot(u8),
    IncompleteConstbufSelector,
    InvalidBindlessTextureSlot(u8),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellDescriptorPoolState {
    pub address: u64,
    pub upper_valid: bool,
    pub lower_valid: bool,
    pub max_index: u32,
    pub max_index_valid: bool,
}

impl MaxwellDescriptorPoolState {
    pub const fn valid(&self) -> bool {
        self.upper_valid && self.lower_valid && self.max_index_valid && self.address != 0
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BoundConstantBufferSlot {
    pub address: u64,
    pub size: u32,
    pub valid: bool,
}

/// Complete per-subchannel pure-Rust B197 pipeline/resource binding state
/// snapshotted alongside each `MaxwellDrawEvent`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellSubchannelPipelineState {
    pub depth_test_enable: bool,
    pub depth_write_enable: bool,
    pub depth_func_raw: u32,
    pub depth_func_valid: bool,
    pub depth_state_set: bool,
    pub tic_pool: MaxwellDescriptorPoolState,
    pub tsc_pool: MaxwellDescriptorPoolState,
    pub cbuf_selector_size: u32,
    pub cbuf_selector_size_valid: bool,
    pub cbuf_selector_address: u64,
    pub cbuf_selector_upper_valid: bool,
    pub cbuf_selector_lower_valid: bool,
    pub bound_cbufs: [[BoundConstantBufferSlot; MAX_CONSTBUF_SLOTS]; MAX_CONSTBUF_STAGE_GROUPS],
    pub bindless_texture_cbuf_slot: u8,
    pub bindless_texture_cbuf_valid: bool,
}

impl Default for MaxwellSubchannelPipelineState {
    fn default() -> Self {
        Self {
            depth_test_enable: false,
            depth_write_enable: false,
            depth_func_raw: 0,
            depth_func_valid: false,
            depth_state_set: false,
            tic_pool: MaxwellDescriptorPoolState::default(),
            tsc_pool: MaxwellDescriptorPoolState::default(),
            cbuf_selector_size: 0,
            cbuf_selector_size_valid: false,
            cbuf_selector_address: 0,
            cbuf_selector_upper_valid: false,
            cbuf_selector_lower_valid: false,
            bound_cbufs: [[BoundConstantBufferSlot::default(); MAX_CONSTBUF_SLOTS];
                MAX_CONSTBUF_STAGE_GROUPS],
            bindless_texture_cbuf_slot: 0,
            bindless_texture_cbuf_valid: false,
        }
    }
}

/// Maps Maxwell `NVB197_SET_DEPTH_FUNC_V` (OpenGL or D3D encodings from `clb197.h`).
pub fn map_b197_depth_func(raw: u32) -> Result<vk::CompareOp, MaxwellPipelineStateError> {
    match raw {
        0x0200 | 0x0001 => Ok(vk::CompareOp::NEVER),
        0x0201 | 0x0002 => Ok(vk::CompareOp::LESS),
        0x0202 | 0x0003 => Ok(vk::CompareOp::EQUAL),
        0x0203 | 0x0004 => Ok(vk::CompareOp::LESS_OR_EQUAL),
        0x0204 | 0x0005 => Ok(vk::CompareOp::GREATER),
        0x0205 | 0x0006 => Ok(vk::CompareOp::NOT_EQUAL),
        0x0206 | 0x0007 => Ok(vk::CompareOp::GREATER_OR_EQUAL),
        0x0207 | 0x0008 => Ok(vk::CompareOp::ALWAYS),
        other => Err(MaxwellPipelineStateError::InvalidDepthFunc(other)),
    }
}

impl MaxwellSubchannelPipelineState {
    /// Converts captured B197 depth registers into optional Vulkan depth state.
    /// Returns `Ok(None)` when depth test and write are both disabled or unset.
    pub fn to_vk_depth_state(
        &self,
    ) -> Result<Option<GraphicsPipelineDepthState>, MaxwellPipelineStateError> {
        if !self.depth_state_set || (!self.depth_test_enable && !self.depth_write_enable) {
            return Ok(None);
        }
        let compare_op = if self.depth_func_valid {
            map_b197_depth_func(self.depth_func_raw)?
        } else {
            vk::CompareOp::LESS
        };
        Ok(Some(GraphicsPipelineDepthState {
            depth_test_enable: self.depth_test_enable,
            depth_write_enable: self.depth_write_enable,
            compare_op,
        }))
    }
}

fn set_iova_upper(
    address: &mut u64,
    upper_valid: &mut bool,
    value: u32,
) -> Result<(), MaxwellPipelineStateError> {
    if value > 0xff {
        return Err(MaxwellPipelineStateError::InvalidAddressUpper(value));
    }
    *address = (*address & 0xffff_ffff) | (u64::from(value) << 32);
    *upper_valid = true;
    Ok(())
}

fn set_iova_lower(address: &mut u64, lower_valid: &mut bool, value: u32) {
    *address = (*address & 0xffff_ffff_0000_0000) | u64::from(value);
    *lower_valid = true;
}

/// Applies one B197 method write to the candidate pipeline state for `subchannel`.
/// Caller ensures the subchannel is currently bound to class `0xB197`.
pub(crate) fn apply_one(
    state: &mut MaxwellSubchannelPipelineState,
    method: u16,
    value: u32,
) -> Result<bool, MaxwellPipelineStateError> {
    match method {
        METHOD_SET_DEPTH_TEST => {
            state.depth_test_enable = (value & 1) != 0;
            state.depth_state_set = true;
            Ok(true)
        }
        METHOD_SET_DEPTH_WRITE => {
            state.depth_write_enable = (value & 1) != 0;
            state.depth_state_set = true;
            Ok(true)
        }
        METHOD_SET_DEPTH_FUNC => {
            // Validate eagerly so malformed depth funcs roll back cleanly.
            let _ = map_b197_depth_func(value)?;
            state.depth_func_raw = value;
            state.depth_func_valid = true;
            state.depth_state_set = true;
            Ok(true)
        }
        METHOD_SET_TEX_SAMPLER_POOL_A => {
            set_iova_upper(&mut state.tsc_pool.address, &mut state.tsc_pool.upper_valid, value)?;
            Ok(true)
        }
        METHOD_SET_TEX_SAMPLER_POOL_B => {
            set_iova_lower(&mut state.tsc_pool.address, &mut state.tsc_pool.lower_valid, value);
            Ok(true)
        }
        METHOD_SET_TEX_SAMPLER_POOL_C => {
            state.tsc_pool.max_index = value & 0x000f_ffff;
            state.tsc_pool.max_index_valid = true;
            Ok(true)
        }
        METHOD_SET_TEX_HEADER_POOL_A => {
            set_iova_upper(&mut state.tic_pool.address, &mut state.tic_pool.upper_valid, value)?;
            Ok(true)
        }
        METHOD_SET_TEX_HEADER_POOL_B => {
            set_iova_lower(&mut state.tic_pool.address, &mut state.tic_pool.lower_valid, value);
            Ok(true)
        }
        METHOD_SET_TEX_HEADER_POOL_C => {
            state.tic_pool.max_index = value & 0x003f_ffff;
            state.tic_pool.max_index_valid = true;
            Ok(true)
        }
        METHOD_SET_CONSTANT_BUFFER_SELECTOR_A => {
            state.cbuf_selector_size = value & 0x1_ffff;
            state.cbuf_selector_size_valid = true;
            Ok(true)
        }
        METHOD_SET_CONSTANT_BUFFER_SELECTOR_B => {
            set_iova_upper(
                &mut state.cbuf_selector_address,
                &mut state.cbuf_selector_upper_valid,
                value,
            )?;
            Ok(true)
        }
        METHOD_SET_CONSTANT_BUFFER_SELECTOR_C => {
            set_iova_lower(
                &mut state.cbuf_selector_address,
                &mut state.cbuf_selector_lower_valid,
                value,
            );
            Ok(true)
        }
        METHOD_SET_BINDLESS_TEXTURE => {
            let slot = (value & 0x1f) as u8;
            if usize::from(slot) >= MAX_CONSTBUF_SLOTS {
                return Err(MaxwellPipelineStateError::InvalidBindlessTextureSlot(slot));
            }
            state.bindless_texture_cbuf_slot = slot;
            state.bindless_texture_cbuf_valid = true;
            Ok(true)
        }
        _ => {
            if method >= METHOD_BIND_GROUP_CONSTANT_BUFFER_BASE {
                let rel = method - METHOD_BIND_GROUP_CONSTANT_BUFFER_BASE;
                if rel % METHOD_BIND_GROUP_CONSTANT_BUFFER_STRIDE == 0 {
                    let group = usize::from(rel / METHOD_BIND_GROUP_CONSTANT_BUFFER_STRIDE);
                    if group < MAX_CONSTBUF_STAGE_GROUPS {
                        let valid = (value & 1) != 0;
                        let slot = ((value >> 4) & 0x1f) as u8;
                        if usize::from(slot) >= MAX_CONSTBUF_SLOTS {
                            return Err(MaxwellPipelineStateError::InvalidConstbufSlot(slot));
                        }
                        if valid {
                            if !state.cbuf_selector_upper_valid
                                || !state.cbuf_selector_lower_valid
                                || !state.cbuf_selector_size_valid
                                || state.cbuf_selector_address == 0
                                || state.cbuf_selector_address > MAX_GUEST_GPU_VA
                            {
                                return Err(MaxwellPipelineStateError::IncompleteConstbufSelector);
                            }
                            state.bound_cbufs[group][usize::from(slot)] = BoundConstantBufferSlot {
                                address: state.cbuf_selector_address,
                                size: state.cbuf_selector_size,
                                valid: true,
                            };
                        } else {
                            state.bound_cbufs[group][usize::from(slot)] =
                                BoundConstantBufferSlot::default();
                        }
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
    }
}

pub const fn abi_self_check() -> bool {
    MAX_CONSTBUF_STAGE_GROUPS == 5
        && MAX_CONSTBUF_SLOTS == 18
        && core::mem::size_of::<BoundConstantBufferSlot>() == 16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_depth_pools_cbufs_and_bindless_slot() {
        let mut s = MaxwellSubchannelPipelineState::default();
        assert_eq!(s.to_vk_depth_state().unwrap(), None);

        assert!(apply_one(&mut s, METHOD_SET_DEPTH_TEST, 1).unwrap());
        assert!(apply_one(&mut s, METHOD_SET_DEPTH_WRITE, 1).unwrap());
        assert!(apply_one(&mut s, METHOD_SET_DEPTH_FUNC, 0x203).unwrap());
        assert_eq!(
            s.to_vk_depth_state().unwrap(),
            Some(GraphicsPipelineDepthState {
                depth_test_enable: true,
                depth_write_enable: true,
                compare_op: vk::CompareOp::LESS_OR_EQUAL,
            })
        );

        assert!(apply_one(&mut s, METHOD_SET_TEX_HEADER_POOL_A, 0x01).unwrap());
        assert!(apply_one(&mut s, METHOD_SET_TEX_HEADER_POOL_B, 0x2000_0000).unwrap());
        assert!(apply_one(&mut s, METHOD_SET_TEX_HEADER_POOL_C, 127).unwrap());
        assert!(s.tic_pool.valid());
        assert_eq!(s.tic_pool.address, 0x01_2000_0000);
        assert_eq!(s.tic_pool.max_index, 127);

        assert!(apply_one(&mut s, METHOD_SET_TEX_SAMPLER_POOL_A, 0x01).unwrap());
        assert!(apply_one(&mut s, METHOD_SET_TEX_SAMPLER_POOL_B, 0x2010_0000).unwrap());
        assert!(apply_one(&mut s, METHOD_SET_TEX_SAMPLER_POOL_C, 63).unwrap());
        assert!(s.tsc_pool.valid());
        assert_eq!(s.tsc_pool.address, 0x01_2010_0000);
        assert_eq!(s.tsc_pool.max_index, 63);

        assert!(apply_one(&mut s, METHOD_SET_CONSTANT_BUFFER_SELECTOR_A, 0x100).unwrap());
        assert!(apply_one(&mut s, METHOD_SET_CONSTANT_BUFFER_SELECTOR_B, 0x01).unwrap());
        assert!(apply_one(&mut s, METHOD_SET_CONSTANT_BUFFER_SELECTOR_C, 0x3000_0000).unwrap());
        assert!(apply_one(
            &mut s,
            METHOD_BIND_GROUP_CONSTANT_BUFFER_BASE
                + (B197_STAGE_GROUP_FRAGMENT as u16) * METHOD_BIND_GROUP_CONSTANT_BUFFER_STRIDE,
            1 | (2 << 4),
        )
        .unwrap());
        let bound = s.bound_cbufs[B197_STAGE_GROUP_FRAGMENT][2];
        assert!(bound.valid);
        assert_eq!(bound.address, 0x01_3000_0000);
        assert_eq!(bound.size, 0x100);

        assert!(apply_one(&mut s, METHOD_SET_BINDLESS_TEXTURE, 2).unwrap());
        assert!(s.bindless_texture_cbuf_valid);
        assert_eq!(s.bindless_texture_cbuf_slot, 2);

        // Unbinding clears the slot cleanly.
        assert!(apply_one(
            &mut s,
            METHOD_BIND_GROUP_CONSTANT_BUFFER_BASE
                + (B197_STAGE_GROUP_FRAGMENT as u16) * METHOD_BIND_GROUP_CONSTANT_BUFFER_STRIDE,
            2 << 4,
        )
        .unwrap());
        assert!(!s.bound_cbufs[B197_STAGE_GROUP_FRAGMENT][2].valid);
    }

    #[test]
    fn rejects_invalid_depth_func_and_incomplete_cbuf_bind() {
        let mut s = MaxwellSubchannelPipelineState::default();
        assert_eq!(
            apply_one(&mut s, METHOD_SET_DEPTH_FUNC, 0x999),
            Err(MaxwellPipelineStateError::InvalidDepthFunc(0x999))
        );
        assert_eq!(
            apply_one(&mut s, METHOD_BIND_GROUP_CONSTANT_BUFFER_BASE, 1 | (0 << 4)),
            Err(MaxwellPipelineStateError::IncompleteConstbufSelector)
        );
        assert_eq!(
            apply_one(&mut s, METHOD_SET_BINDLESS_TEXTURE, 18),
            Err(MaxwellPipelineStateError::InvalidBindlessTextureSlot(18))
        );
    }
}
