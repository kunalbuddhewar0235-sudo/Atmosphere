//! Pure-Rust Maxwell B197 graphics pipeline state capture for live draws.
//!
//! Captures depth-test/write/func state, TIC/TSC descriptor pool bases,
//! per-stage bound constant-buffer `(address, size)` entries, and the bindless
//! texture constant-buffer slot directly from verified MIT-licensed
//! `NVIDIA/open-gpu-doc/classes/3d/clb197.h` method offsets and bitfields.
//!
//! Kept separate from `maxwell_render_state.rs` and `maxwell_shader_state.rs`
//! so existing C-ABI struct layouts remain completely unchanged.

use crate::maxwell_vulkan_graphics_pipeline::{
    GraphicsColorBlendAttachmentState, GraphicsPipelineDepthState, GraphicsPipelineRasterState,
};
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

/// B197 OGL rasterizer state, confirmed in NVIDIA/open-gpu-doc classes/3d/clb197.h.
pub const METHOD_OGL_SET_CULL: u16 = 0x1918;
pub const METHOD_OGL_SET_FRONT_FACE: u16 = 0x191c;
pub const METHOD_OGL_SET_CULL_FACE: u16 = 0x1920;
pub const METHOD_SET_FRONT_POLYGON_MODE: u16 = 0x0dac;
pub const METHOD_SET_BACK_POLYGON_MODE: u16 = 0x0db0;
pub const METHOD_SET_POLY_OFFSET_POINT: u16 = 0x0dc0;
pub const METHOD_SET_POLY_OFFSET_LINE: u16 = 0x0dc4;
pub const METHOD_SET_POLY_OFFSET_FILL: u16 = 0x0dc8;
pub const METHOD_SET_SLOPE_SCALE_DEPTH_BIAS: u16 = 0x156c;
pub const METHOD_SET_DEPTH_BIAS: u16 = 0x15bc;
pub const METHOD_SET_DEPTH_BIAS_CLAMP: u16 = 0x187c;

/// Global color/alpha blend equation and factor registers.
pub const METHOD_SET_BLEND_COLOR_OP: u16 = 0x1340;
pub const METHOD_SET_BLEND_COLOR_SOURCE_COEFF: u16 = 0x1344;
pub const METHOD_SET_BLEND_COLOR_DEST_COEFF: u16 = 0x1348;
pub const METHOD_SET_BLEND_ALPHA_OP: u16 = 0x134c;
pub const METHOD_SET_BLEND_ALPHA_SOURCE_COEFF: u16 = 0x1350;
pub const METHOD_SET_BLEND_ALPHA_DEST_COEFF: u16 = 0x1358;
/// Per-target blend enables, one register per color target.
pub const METHOD_SET_BLEND_BASE: u16 = 0x1360;
/// Per-target blend equation/factor banks, 0x20-byte stride.
pub const METHOD_SET_BLEND_PER_TARGET_BASE: u16 = 0x1e00;
pub const METHOD_SET_BLEND_PER_TARGET_STRIDE: u16 = 0x20;
pub const MAX_B197_BLEND_TARGETS: usize = 8;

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
    IncompleteRasterState,
    UnsupportedCullFace(u32),
    UnsupportedFrontFace(u32),
    UnsupportedBlendFactor(u32),
    UnsupportedBlendOperation(u32),
    InvalidBlendTargetCount(usize),
    UnsupportedPolygonMode(u32),
    AsymmetricPolygonMode,
    UnsupportedDepthBiasClamp,
    InvalidDepthBiasValue,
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellB197RawRegister {
    pub raw: u32,
    pub valid: bool,
}

impl MaxwellB197RawRegister {
    fn assign(&mut self, raw: u32) {
        self.raw = raw;
        self.valid = true;
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellB197BlendTargetState {
    pub enabled: MaxwellB197RawRegister,
    pub separate_alpha: MaxwellB197RawRegister,
    pub color_operation: MaxwellB197RawRegister,
    pub color_source_factor: MaxwellB197RawRegister,
    pub color_destination_factor: MaxwellB197RawRegister,
    pub alpha_operation: MaxwellB197RawRegister,
    pub alpha_source_factor: MaxwellB197RawRegister,
    pub alpha_destination_factor: MaxwellB197RawRegister,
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
    pub cull_enable: MaxwellB197RawRegister,
    pub front_face: MaxwellB197RawRegister,
    pub cull_face: MaxwellB197RawRegister,
    pub front_polygon_mode: MaxwellB197RawRegister,
    pub back_polygon_mode: MaxwellB197RawRegister,
    pub poly_offset_point_enable: MaxwellB197RawRegister,
    pub poly_offset_line_enable: MaxwellB197RawRegister,
    pub poly_offset_fill_enable: MaxwellB197RawRegister,
    pub depth_bias_slope_factor: MaxwellB197RawRegister,
    pub depth_bias_constant_factor: MaxwellB197RawRegister,
    pub depth_bias_clamp: MaxwellB197RawRegister,
    pub blend_color_operation: MaxwellB197RawRegister,
    pub blend_color_source_factor: MaxwellB197RawRegister,
    pub blend_color_destination_factor: MaxwellB197RawRegister,
    pub blend_alpha_operation: MaxwellB197RawRegister,
    pub blend_alpha_source_factor: MaxwellB197RawRegister,
    pub blend_alpha_destination_factor: MaxwellB197RawRegister,
    pub blend_targets: [MaxwellB197BlendTargetState; MAX_B197_BLEND_TARGETS],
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
            cull_enable: MaxwellB197RawRegister::default(),
            front_face: MaxwellB197RawRegister::default(),
            cull_face: MaxwellB197RawRegister::default(),
            front_polygon_mode: MaxwellB197RawRegister::default(),
            back_polygon_mode: MaxwellB197RawRegister::default(),
            poly_offset_point_enable: MaxwellB197RawRegister::default(),
            poly_offset_line_enable: MaxwellB197RawRegister::default(),
            poly_offset_fill_enable: MaxwellB197RawRegister::default(),
            depth_bias_slope_factor: MaxwellB197RawRegister::default(),
            depth_bias_constant_factor: MaxwellB197RawRegister::default(),
            depth_bias_clamp: MaxwellB197RawRegister::default(),
            blend_color_operation: MaxwellB197RawRegister::default(),
            blend_color_source_factor: MaxwellB197RawRegister::default(),
            blend_color_destination_factor: MaxwellB197RawRegister::default(),
            blend_alpha_operation: MaxwellB197RawRegister::default(),
            blend_alpha_source_factor: MaxwellB197RawRegister::default(),
            blend_alpha_destination_factor: MaxwellB197RawRegister::default(),
            blend_targets: [MaxwellB197BlendTargetState::default(); MAX_B197_BLEND_TARGETS],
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
    /// Converts captured B197 cull/front-face and color/alpha blending state
    /// for the exact number of attached Maxwell render targets.
    pub fn to_vk_raster_state(
        &self,
        color_target_count: usize,
    ) -> Result<GraphicsPipelineRasterState, MaxwellPipelineStateError> {
        if color_target_count == 0 || color_target_count > MAX_B197_BLEND_TARGETS {
            return Err(MaxwellPipelineStateError::InvalidBlendTargetCount(color_target_count));
        }
        let cull_mode = if self.cull_enable.valid && self.cull_enable.raw & 1 != 0 {
            if !self.cull_face.valid {
                return Err(MaxwellPipelineStateError::IncompleteRasterState);
            }
            match self.cull_face.raw {
                0x0404 => vk::CullModeFlags::FRONT,
                0x0405 => vk::CullModeFlags::BACK,
                0x0408 => vk::CullModeFlags::FRONT_AND_BACK,
                other => return Err(MaxwellPipelineStateError::UnsupportedCullFace(other)),
            }
        } else {
            vk::CullModeFlags::NONE
        };
        let front_face = if self.front_face.valid {
            match self.front_face.raw {
                0x0900 => vk::FrontFace::CLOCKWISE,
                0x0901 => vk::FrontFace::COUNTER_CLOCKWISE,
                other => return Err(MaxwellPipelineStateError::UnsupportedFrontFace(other)),
            }
        } else {
            vk::FrontFace::COUNTER_CLOCKWISE
        };

        let front_mode = if self.front_polygon_mode.valid {
            self.front_polygon_mode.raw
        } else {
            0x1b02
        };
        let back_mode = if self.back_polygon_mode.valid {
            self.back_polygon_mode.raw
        } else {
            0x1b02
        };
        if front_mode != back_mode {
            return Err(MaxwellPipelineStateError::AsymmetricPolygonMode);
        }
        let polygon_mode = match front_mode {
            // Fill is the Vulkan core mode and is guaranteed on the target.
            0x1b02 => vk::PolygonMode::FILL,
            // Point/line modes require fillModeNonSolid, which is not enabled
            // by the current Android device feature set. Reject explicitly.
            other => return Err(MaxwellPipelineStateError::UnsupportedPolygonMode(other)),
        };
        let bias_enabled = self.poly_offset_fill_enable.valid
            && self.poly_offset_fill_enable.raw & 1 != 0;
        let bias_slope = if self.depth_bias_slope_factor.valid {
            f32::from_bits(self.depth_bias_slope_factor.raw)
        } else { 0.0 };
        let bias_constant = if self.depth_bias_constant_factor.valid {
            f32::from_bits(self.depth_bias_constant_factor.raw)
        } else { 0.0 };
        let bias_clamp = if self.depth_bias_clamp.valid {
            f32::from_bits(self.depth_bias_clamp.raw)
        } else { 0.0 };
        if !bias_slope.is_finite() || !bias_constant.is_finite() || !bias_clamp.is_finite() {
            return Err(MaxwellPipelineStateError::InvalidDepthBiasValue);
        }
        // depthBiasClamp is an optional Vulkan feature which the current
        // Android bootstrap does not enable. Zero is always valid; non-zero
        // guest clamp is rejected instead of dropped.
        if bias_clamp != 0.0 {
            return Err(MaxwellPipelineStateError::UnsupportedDepthBiasClamp);
        }

        let mut color_attachments = Vec::new();
        color_attachments.try_reserve_exact(color_target_count)
            .map_err(|_| MaxwellPipelineStateError::IncompleteRasterState)?;
        for target_index in 0..color_target_count {
            let target = self.blend_targets[target_index];
            let enabled = target.enabled.valid && target.enabled.raw & 1 != 0;
            if !enabled {
                color_attachments.push(GraphicsColorBlendAttachmentState::default());
                continue;
            }
            let color = resolve_blend_triplet(
                [
                    target.color_operation,
                    target.color_source_factor,
                    target.color_destination_factor,
                ],
                [
                    self.blend_color_operation,
                    self.blend_color_source_factor,
                    self.blend_color_destination_factor,
                ],
            )?;
            let alpha = if target.separate_alpha.valid && target.separate_alpha.raw & 1 != 0 {
                resolve_blend_triplet(
                    [
                        target.alpha_operation,
                        target.alpha_source_factor,
                        target.alpha_destination_factor,
                    ],
                    [
                        MaxwellB197RawRegister::default(),
                        MaxwellB197RawRegister::default(),
                        MaxwellB197RawRegister::default(),
                    ],
                )?
            } else {
                let global_alpha = [
                    self.blend_alpha_operation,
                    self.blend_alpha_source_factor,
                    self.blend_alpha_destination_factor,
                ];
                if global_alpha.iter().any(|register| register.valid) {
                    resolve_blend_triplet(
                        [
                            MaxwellB197RawRegister::default(),
                            MaxwellB197RawRegister::default(),
                            MaxwellB197RawRegister::default(),
                        ],
                        global_alpha,
                    )?
                } else {
                    color
                }
            };
            color_attachments.push(GraphicsColorBlendAttachmentState {
                blend_enable: true,
                src_color_blend_factor: color.1,
                dst_color_blend_factor: color.2,
                color_blend_op: color.0,
                src_alpha_blend_factor: alpha.1,
                dst_alpha_blend_factor: alpha.2,
                alpha_blend_op: alpha.0,
            });
        }
        Ok(GraphicsPipelineRasterState {
            cull_mode,
            front_face,
            polygon_mode,
            depth_bias_enable: bias_enabled,
            depth_bias_constant_factor_bits: bias_constant.to_bits(),
            depth_bias_clamp_bits: bias_clamp.to_bits(),
            depth_bias_slope_factor_bits: bias_slope.to_bits(),
            color_attachments,
        })
    }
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

fn map_b197_blend_operation(raw: u32) -> Result<vk::BlendOp, MaxwellPipelineStateError> {
    Ok(match raw {
        0x8006 | 1 => vk::BlendOp::ADD,
        0x800a | 2 => vk::BlendOp::SUBTRACT,
        0x800b | 3 => vk::BlendOp::REVERSE_SUBTRACT,
        0x8007 | 4 => vk::BlendOp::MIN,
        0x8008 | 5 => vk::BlendOp::MAX,
        other => return Err(MaxwellPipelineStateError::UnsupportedBlendOperation(other)),
    })
}

fn map_b197_blend_factor(raw: u32) -> Result<vk::BlendFactor, MaxwellPipelineStateError> {
    Ok(match raw {
        0x4000 | 1 => vk::BlendFactor::ZERO,
        0x4001 | 2 => vk::BlendFactor::ONE,
        0x4300 | 3 => vk::BlendFactor::SRC_COLOR,
        0x4301 | 4 => vk::BlendFactor::ONE_MINUS_SRC_COLOR,
        0x4302 | 5 => vk::BlendFactor::SRC_ALPHA,
        0x4303 | 6 => vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
        0x4304 | 7 => vk::BlendFactor::DST_ALPHA,
        0x4305 | 8 => vk::BlendFactor::ONE_MINUS_DST_ALPHA,
        0x4306 | 9 => vk::BlendFactor::DST_COLOR,
        0x4307 | 10 => vk::BlendFactor::ONE_MINUS_DST_COLOR,
        0x4308 | 11 => vk::BlendFactor::SRC_ALPHA_SATURATE,
        0xc001 | 14 => vk::BlendFactor::CONSTANT_COLOR,
        0xc002 | 15 => vk::BlendFactor::ONE_MINUS_CONSTANT_COLOR,
        0xc003 => vk::BlendFactor::CONSTANT_ALPHA,
        0xc004 => vk::BlendFactor::ONE_MINUS_CONSTANT_ALPHA,
        // Dual-source factors require shader capability and feature enablement
        // which the current Android device bootstrap does not request.
        other => return Err(MaxwellPipelineStateError::UnsupportedBlendFactor(other)),
    })
}

fn resolve_blend_triplet(
    per_target: [MaxwellB197RawRegister; 3],
    global: [MaxwellB197RawRegister; 3],
) -> Result<(vk::BlendOp, vk::BlendFactor, vk::BlendFactor), MaxwellPipelineStateError> {
    let any_target = per_target.iter().any(|register| register.valid);
    let selected = if any_target {
        if !per_target.iter().all(|register| register.valid) {
            return Err(MaxwellPipelineStateError::IncompleteRasterState);
        }
        per_target
    } else if global.iter().any(|register| register.valid) {
        if !global.iter().all(|register| register.valid) {
            return Err(MaxwellPipelineStateError::IncompleteRasterState);
        }
        global
    } else {
        return Ok((vk::BlendOp::ADD, vk::BlendFactor::ONE, vk::BlendFactor::ZERO));
    };
    Ok((
        map_b197_blend_operation(selected[0].raw)?,
        map_b197_blend_factor(selected[1].raw)?,
        map_b197_blend_factor(selected[2].raw)?,
    ))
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
        METHOD_OGL_SET_CULL => {
            state.cull_enable.assign(value);
            Ok(true)
        }
        METHOD_OGL_SET_FRONT_FACE => {
            state.front_face.assign(value);
            Ok(true)
        }
        METHOD_OGL_SET_CULL_FACE => {
            state.cull_face.assign(value);
            Ok(true)
        }
        METHOD_SET_FRONT_POLYGON_MODE => {
            state.front_polygon_mode.assign(value);
            Ok(true)
        }
        METHOD_SET_BACK_POLYGON_MODE => {
            state.back_polygon_mode.assign(value);
            Ok(true)
        }
        METHOD_SET_POLY_OFFSET_POINT => {
            state.poly_offset_point_enable.assign(value);
            Ok(true)
        }
        METHOD_SET_POLY_OFFSET_LINE => {
            state.poly_offset_line_enable.assign(value);
            Ok(true)
        }
        METHOD_SET_POLY_OFFSET_FILL => {
            state.poly_offset_fill_enable.assign(value);
            Ok(true)
        }
        METHOD_SET_SLOPE_SCALE_DEPTH_BIAS => {
            state.depth_bias_slope_factor.assign(value);
            Ok(true)
        }
        METHOD_SET_DEPTH_BIAS => {
            state.depth_bias_constant_factor.assign(value);
            Ok(true)
        }
        METHOD_SET_DEPTH_BIAS_CLAMP => {
            state.depth_bias_clamp.assign(value);
            Ok(true)
        }
        METHOD_SET_BLEND_COLOR_OP => {
            state.blend_color_operation.assign(value);
            Ok(true)
        }
        METHOD_SET_BLEND_COLOR_SOURCE_COEFF => {
            state.blend_color_source_factor.assign(value);
            Ok(true)
        }
        METHOD_SET_BLEND_COLOR_DEST_COEFF => {
            state.blend_color_destination_factor.assign(value);
            Ok(true)
        }
        METHOD_SET_BLEND_ALPHA_OP => {
            state.blend_alpha_operation.assign(value);
            Ok(true)
        }
        METHOD_SET_BLEND_ALPHA_SOURCE_COEFF => {
            state.blend_alpha_source_factor.assign(value);
            Ok(true)
        }
        METHOD_SET_BLEND_ALPHA_DEST_COEFF => {
            state.blend_alpha_destination_factor.assign(value);
            Ok(true)
        }
        _ if (METHOD_SET_BLEND_BASE..METHOD_SET_BLEND_BASE + (MAX_B197_BLEND_TARGETS as u16 * 4))
            .contains(&method) && (method - METHOD_SET_BLEND_BASE) % 4 == 0 =>
        {
            let target = usize::from((method - METHOD_SET_BLEND_BASE) / 4);
            state.blend_targets[target].enabled.assign(value);
            Ok(true)
        }
        _ if (METHOD_SET_BLEND_PER_TARGET_BASE
            ..METHOD_SET_BLEND_PER_TARGET_BASE + (MAX_B197_BLEND_TARGETS as u16 * METHOD_SET_BLEND_PER_TARGET_STRIDE))
            .contains(&method) =>
        {
            let relative = method - METHOD_SET_BLEND_PER_TARGET_BASE;
            let target = usize::from(relative / METHOD_SET_BLEND_PER_TARGET_STRIDE);
            let field = relative % METHOD_SET_BLEND_PER_TARGET_STRIDE;
            let target_state = &mut state.blend_targets[target];
            let register = match field {
                0x00 => &mut target_state.separate_alpha,
                0x04 => &mut target_state.color_operation,
                0x08 => &mut target_state.color_source_factor,
                0x0c => &mut target_state.color_destination_factor,
                0x10 => &mut target_state.alpha_operation,
                0x14 => &mut target_state.alpha_source_factor,
                0x18 => &mut target_state.alpha_destination_factor,
                _ => return Ok(false),
            };
            register.assign(value);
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
                if rel.is_multiple_of(METHOD_BIND_GROUP_CONSTANT_BUFFER_STRIDE) {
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
    fn translates_b197_cull_front_face_and_global_blend_into_vulkan_state() {
        let mut state = MaxwellSubchannelPipelineState::default();
        assert!(apply_one(&mut state, METHOD_OGL_SET_CULL, 1).unwrap());
        assert!(apply_one(&mut state, METHOD_OGL_SET_FRONT_FACE, 0x0900).unwrap());
        assert!(apply_one(&mut state, METHOD_OGL_SET_CULL_FACE, 0x0405).unwrap());

        assert!(apply_one(&mut state, METHOD_SET_BLEND_COLOR_OP, 0x8006).unwrap());
        assert!(apply_one(&mut state, METHOD_SET_BLEND_COLOR_SOURCE_COEFF, 0x4302).unwrap());
        assert!(apply_one(&mut state, METHOD_SET_BLEND_COLOR_DEST_COEFF, 0x4303).unwrap());
        assert!(apply_one(&mut state, METHOD_SET_BLEND_BASE, 1).unwrap());

        let raster = state.to_vk_raster_state(1).unwrap();
        assert_eq!(raster.cull_mode, vk::CullModeFlags::BACK);
        assert_eq!(raster.front_face, vk::FrontFace::CLOCKWISE);
        assert_eq!(raster.color_attachments.len(), 1);
        let blend = raster.color_attachments[0];
        assert!(blend.blend_enable);
        assert_eq!(blend.color_blend_op, vk::BlendOp::ADD);
        assert_eq!(blend.src_color_blend_factor, vk::BlendFactor::SRC_ALPHA);
        assert_eq!(blend.dst_color_blend_factor, vk::BlendFactor::ONE_MINUS_SRC_ALPHA);
        // No separate alpha state means the alpha channel mirrors color blending.
        assert_eq!(blend.src_alpha_blend_factor, vk::BlendFactor::SRC_ALPHA);
        assert_eq!(blend.dst_alpha_blend_factor, vk::BlendFactor::ONE_MINUS_SRC_ALPHA);
    }

    #[test]
    fn translates_polygon_fill_and_fill_depth_bias() {
        let mut state = MaxwellSubchannelPipelineState::default();
        assert!(apply_one(&mut state, METHOD_SET_FRONT_POLYGON_MODE, 0x1b02).unwrap());
        assert!(apply_one(&mut state, METHOD_SET_BACK_POLYGON_MODE, 0x1b02).unwrap());
        assert!(apply_one(&mut state, METHOD_SET_POLY_OFFSET_FILL, 1).unwrap());
        assert!(apply_one(
            &mut state,
            METHOD_SET_SLOPE_SCALE_DEPTH_BIAS,
            1.25f32.to_bits(),
        ).unwrap());
        assert!(apply_one(
            &mut state,
            METHOD_SET_DEPTH_BIAS,
            (-1.5f32).to_bits(),
        ).unwrap());
        assert!(apply_one(
            &mut state,
            METHOD_SET_DEPTH_BIAS_CLAMP,
            0.0f32.to_bits(),
        ).unwrap());

        let raster = state.to_vk_raster_state(1).unwrap();
        assert_eq!(raster.polygon_mode, vk::PolygonMode::FILL);
        assert!(raster.depth_bias_enable);
        assert_eq!(f32::from_bits(raster.depth_bias_constant_factor_bits), -1.5);
        assert_eq!(f32::from_bits(raster.depth_bias_slope_factor_bits), 1.25);
        assert_eq!(f32::from_bits(raster.depth_bias_clamp_bits), 0.0);
    }

    #[test]
    fn rejects_asymmetric_and_non_fill_polygon_modes_and_nonzero_bias_clamp() {
        let mut asymmetric = MaxwellSubchannelPipelineState::default();
        assert!(apply_one(&mut asymmetric, METHOD_SET_FRONT_POLYGON_MODE, 0x1b02).unwrap());
        assert!(apply_one(&mut asymmetric, METHOD_SET_BACK_POLYGON_MODE, 0x1b01).unwrap());
        assert_eq!(
            asymmetric.to_vk_raster_state(1),
            Err(MaxwellPipelineStateError::AsymmetricPolygonMode),
        );

        let mut line = MaxwellSubchannelPipelineState::default();
        assert!(apply_one(&mut line, METHOD_SET_FRONT_POLYGON_MODE, 0x1b01).unwrap());
        assert!(apply_one(&mut line, METHOD_SET_BACK_POLYGON_MODE, 0x1b01).unwrap());
        assert_eq!(
            line.to_vk_raster_state(1),
            Err(MaxwellPipelineStateError::UnsupportedPolygonMode(0x1b01)),
        );

        let mut clamp = MaxwellSubchannelPipelineState::default();
        assert!(apply_one(&mut clamp, METHOD_SET_DEPTH_BIAS_CLAMP, 0.25f32.to_bits()).unwrap());
        assert_eq!(
            clamp.to_vk_raster_state(1),
            Err(MaxwellPipelineStateError::UnsupportedDepthBiasClamp),
        );
    }

    #[test]
    fn translates_mrt_blend_overrides_and_rejects_partial_or_unknown_factors() {
        let mut state = MaxwellSubchannelPipelineState::default();
        assert!(apply_one(&mut state, METHOD_SET_BLEND_BASE, 1).unwrap());
        assert!(apply_one(&mut state, METHOD_SET_BLEND_BASE + 4, 1).unwrap());
        assert!(apply_one(
            &mut state,
            METHOD_SET_BLEND_COLOR_OP,
            0x8006,
        ).unwrap());
        assert!(apply_one(
            &mut state,
            METHOD_SET_BLEND_COLOR_SOURCE_COEFF,
            0x4001,
        ).unwrap());
        assert!(apply_one(
            &mut state,
            METHOD_SET_BLEND_COLOR_DEST_COEFF,
            0x4000,
        ).unwrap());

        // RT1 overrides the color equation while RT0 inherits the global
        // equation. RT1 also enables a separate alpha equation.
        let rt1 = METHOD_SET_BLEND_PER_TARGET_BASE + METHOD_SET_BLEND_PER_TARGET_STRIDE;
        assert!(apply_one(&mut state, rt1 + 0x04, 0x800b).unwrap());
        assert!(apply_one(&mut state, rt1 + 0x08, 0x4302).unwrap());
        assert!(apply_one(&mut state, rt1 + 0x0c, 0x4303).unwrap());
        assert!(apply_one(&mut state, rt1 + 0x00, 1).unwrap());
        assert!(apply_one(&mut state, rt1 + 0x10, 0x8006).unwrap());
        assert!(apply_one(&mut state, rt1 + 0x14, 0x4001).unwrap());
        assert!(apply_one(&mut state, rt1 + 0x18, 0x4000).unwrap());

        let raster = state.to_vk_raster_state(2).unwrap();
        assert_eq!(raster.color_attachments.len(), 2);
        assert_eq!(raster.color_attachments[0].color_blend_op, vk::BlendOp::ADD);
        assert_eq!(raster.color_attachments[1].color_blend_op, vk::BlendOp::REVERSE_SUBTRACT);
        assert_eq!(raster.color_attachments[1].alpha_blend_op, vk::BlendOp::ADD);
        assert_eq!(raster.color_attachments[1].src_alpha_blend_factor, vk::BlendFactor::ONE);
        assert_eq!(raster.color_attachments[1].dst_alpha_blend_factor, vk::BlendFactor::ZERO);

        let mut partial = MaxwellSubchannelPipelineState::default();
        assert!(apply_one(&mut partial, METHOD_SET_BLEND_BASE, 1).unwrap());
        assert!(apply_one(&mut partial, METHOD_SET_BLEND_COLOR_OP, 0x8006).unwrap());
        assert_eq!(
            partial.to_vk_raster_state(1),
            Err(MaxwellPipelineStateError::IncompleteRasterState),
        );

        let mut unsupported = MaxwellSubchannelPipelineState::default();
        assert!(apply_one(&mut unsupported, METHOD_SET_BLEND_BASE, 1).unwrap());
        assert!(apply_one(&mut unsupported, METHOD_SET_BLEND_COLOR_OP, 0x8006).unwrap());
        assert!(apply_one(&mut unsupported, METHOD_SET_BLEND_COLOR_SOURCE_COEFF, 0xdead).unwrap());
        assert!(apply_one(&mut unsupported, METHOD_SET_BLEND_COLOR_DEST_COEFF, 0x4000).unwrap());
        assert_eq!(
            unsupported.to_vk_raster_state(1),
            Err(MaxwellPipelineStateError::UnsupportedBlendFactor(0xdead)),
        );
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
