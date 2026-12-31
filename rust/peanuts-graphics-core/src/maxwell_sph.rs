//! Switch GM20B / Maxwell Shader Program Header version 3 (SPHv3) parser.
//!
//! Bit positions and enum values are transcribed verbatim from NVIDIA's
//! MIT-licensed `open-gpu-doc/classes/3d/cla097sph.h` specification
//! (`NVA097_SPHV3T1_*` for VTG/Vertex and `NVA097_SPHV3T2_*` for Pixel).
//! No GPL-3.0 code is used.

use crate::maxwell_shader_ir::ShaderStage;
use crate::maxwell_shader_program::GRAPHICS_SHADER_HEADER_BYTES;

/// Exact byte length of a Maxwell graphics Shader Program Header (0x50 bytes = 20 x u32).
pub const MAXWELL_SPH_BYTE_LEN: usize = GRAPHICS_SHADER_HEADER_BYTES;
pub const MAXWELL_SPH_WORDS: usize = MAXWELL_SPH_BYTE_LEN / 4;
pub const MAXWELL_SPH_VERSION_3: u8 = 3;
pub const MAXWELL_GENERIC_ATTR_COUNT: usize = 32;
pub const MAXWELL_COLOR_TARGET_COUNT: usize = 8;

/// Attribute-memory byte offsets matching `cla097sph.h` VTG/PS header bit order:
/// `offset = (bit - 160) * 4`.
pub const ATTR_OFFSET_PRIMITIVE_ID: u32 = 0x60;
pub const ATTR_OFFSET_RT_ARRAY_INDEX: u32 = 0x64;
pub const ATTR_OFFSET_VIEWPORT_INDEX: u32 = 0x68;
pub const ATTR_OFFSET_POINT_SIZE: u32 = 0x6c;
pub const ATTR_OFFSET_POSITION_BASE: u32 = 0x70;
pub const ATTR_OFFSET_GENERIC_BASE: u32 = 0x80;
pub const ATTR_OFFSET_GENERIC_END: u32 = ATTR_OFFSET_GENERIC_BASE + (MAXWELL_GENERIC_ATTR_COUNT as u32) * 16;
pub const ATTR_OFFSET_INSTANCE_ID: u32 = 0x2f8;
pub const ATTR_OFFSET_VERTEX_ID: u32 = 0x2fc;

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SphType {
    Vtg = 1,
    Pixel = 2,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SphShaderType {
    /// First Maxwell vertex slot (VERTEX_CULL_BEFORE_FETCH), SPH shader_type 0.
    VertexA = 0,
    /// Second/ordinary Maxwell vertex slot, SPH shader_type 1.
    Vertex = 1,
    TessellationInit = 2,
    Tessellation = 3,
    Geometry = 4,
    Pixel = 5,
}

impl SphShaderType {
    pub const fn to_shader_stage(self) -> ShaderStage {
        match self {
            Self::VertexA | Self::Vertex => ShaderStage::Vertex,
            Self::TessellationInit => ShaderStage::TessellationControl,
            Self::Tessellation => ShaderStage::TessellationEvaluation,
            Self::Geometry => ShaderStage::Geometry,
            Self::Pixel => ShaderStage::Fragment,
        }
    }
}

/// Two-bit per-component interpolation mode from `NVA097_SPHV3T2_GENERIC_IMAP_*`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SphInterpMode {
    #[default]
    Unused = 0,
    Constant = 1,
    Perspective = 2,
    ScreenLinear = 3,
}

impl SphInterpMode {
    fn from_raw(raw: u32) -> Self {
        match raw & 0x3 {
            0 => Self::Unused,
            1 => Self::Constant,
            2 => Self::Perspective,
            _ => Self::ScreenLinear,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SphStageIo {
    Vtg {
        imap_position: [bool; 4],
        imap_generic: [[bool; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        imap_point_size: bool,
        imap_instance_id: bool,
        imap_vertex_id: bool,
        omap_position: [bool; 4],
        omap_generic: [[bool; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        omap_point_size: bool,
    },
    Pixel {
        imap_position: [bool; 4],
        imap_generic: [[SphInterpMode; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        omap_color: [[bool; 4]; MAXWELL_COLOR_TARGET_COUNT],
        omap_sample_mask: bool,
        omap_depth: bool,
    },
}

/// Parsed SPHv3 header for Maxwell graphics stages.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MaxwellSphHeader {
    pub sph_type: SphType,
    pub version: u8,
    pub shader_type: SphShaderType,
    pub mrt_enable: bool,
    pub kills_pixels: bool,
    pub does_global_store: bool,
    pub sass_version: u8,
    pub does_load_or_store: bool,
    pub does_fp64: bool,
    pub stream_out_mask: u8,
    pub local_memory_low_size: u32,
    pub local_memory_high_size: u32,
    pub local_memory_crs_size: u32,
    pub io: SphStageIo,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SphError {
    InvalidLength(usize),
    UnsupportedSphType(u32),
    UnsupportedVersion(u32),
    UnsupportedShaderType(u32),
    TypeShaderMismatch {
        sph_type: SphType,
        shader_type: SphShaderType,
    },
    StageMismatch {
        expected: ShaderStage,
        found: ShaderStage,
    },
}

#[inline]
fn read_mw(words: &[u32; MAXWELL_SPH_WORDS], lo: u32, hi: u32) -> u32 {
    debug_assert!(lo <= hi && hi < 640 && hi - lo < 32);
    let width = hi - lo + 1;
    let word_idx = (lo / 32) as usize;
    let bit_off = lo % 32;
    let mut value = words[word_idx] >> bit_off;
    if bit_off + width > 32 {
        value |= words[word_idx + 1] << (32 - bit_off);
    }
    if width == 32 {
        value
    } else {
        value & ((1u32 << width) - 1)
    }
}

#[inline]
fn read_bit(words: &[u32; MAXWELL_SPH_WORDS], bit: u32) -> bool {
    read_mw(words, bit, bit) != 0
}

#[inline]
fn write_mw(words: &mut [u32; MAXWELL_SPH_WORDS], lo: u32, hi: u32, val: u32) {
    debug_assert!(lo <= hi && hi < 640 && hi - lo < 32);
    let width = hi - lo + 1;
    let mask = if width == 32 {
        u32::MAX
    } else {
        (1u32 << width) - 1
    };
    let masked = val & mask;
    let word_idx = (lo / 32) as usize;
    let bit_off = lo % 32;
    words[word_idx] &= !(mask << bit_off);
    words[word_idx] |= masked << bit_off;
    if bit_off + width > 32 {
        let hi_bits = bit_off + width - 32;
        let hi_mask = (1u32 << hi_bits) - 1;
        words[word_idx + 1] &= !hi_mask;
        words[word_idx + 1] |= masked >> (32 - bit_off);
    }
}

#[inline]
fn write_bit(words: &mut [u32; MAXWELL_SPH_WORDS], bit: u32, value: bool) {
    write_mw(words, bit, bit, u32::from(value));
}

/// Parses an exact 0x50-byte Maxwell SPHv3 header.
pub fn parse_maxwell_sph_v3(bytes: &[u8]) -> Result<MaxwellSphHeader, SphError> {
    if bytes.len() < MAXWELL_SPH_BYTE_LEN {
        return Err(SphError::InvalidLength(bytes.len()));
    }
    let mut words = [0u32; MAXWELL_SPH_WORDS];
    for (idx, word) in words.iter_mut().enumerate() {
        let off = idx * 4;
        *word = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
    }

    let raw_sph_type = read_mw(&words, 0, 4);
    let sph_type = match raw_sph_type {
        1 => SphType::Vtg,
        2 => SphType::Pixel,
        other => return Err(SphError::UnsupportedSphType(other)),
    };

    let raw_version = read_mw(&words, 5, 9);
    if raw_version != u32::from(MAXWELL_SPH_VERSION_3) {
        return Err(SphError::UnsupportedVersion(raw_version));
    }

    let raw_shader_type = read_mw(&words, 10, 13);
    let shader_type = match raw_shader_type {
        0 => SphShaderType::VertexA,
        1 => SphShaderType::Vertex,
        2 => SphShaderType::TessellationInit,
        3 => SphShaderType::Tessellation,
        4 => SphShaderType::Geometry,
        5 => SphShaderType::Pixel,
        other => return Err(SphError::UnsupportedShaderType(other)),
    };

    match (sph_type, shader_type) {
        (SphType::Pixel, SphShaderType::Pixel) => {}
        (
            SphType::Vtg,
            SphShaderType::VertexA
            | SphShaderType::Vertex
            | SphShaderType::TessellationInit
            | SphShaderType::Tessellation
            | SphShaderType::Geometry,
        ) => {}
        _ => {
            return Err(SphError::TypeShaderMismatch {
                sph_type,
                shader_type,
            });
        }
    }

    let mrt_enable = read_bit(&words, 14);
    let kills_pixels = read_bit(&words, 15);
    let does_global_store = read_bit(&words, 16);
    let sass_version = read_mw(&words, 17, 20) as u8;
    let does_load_or_store = read_bit(&words, 26);
    let does_fp64 = read_bit(&words, 27);
    let stream_out_mask = read_mw(&words, 28, 31) as u8;
    let local_memory_low_size = read_mw(&words, 32, 55);
    let local_memory_high_size = read_mw(&words, 64, 87);
    let local_memory_crs_size = read_mw(&words, 96, 119);

    let imap_position = [
        read_bit(&words, 188),
        read_bit(&words, 189),
        read_bit(&words, 190),
        read_bit(&words, 191),
    ];

    let io = match sph_type {
        SphType::Vtg => {
            let mut imap_generic = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
            let mut omap_generic = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
            for slot in 0..MAXWELL_GENERIC_ATTR_COUNT {
                for comp in 0..4 {
                    let ibit = 192 + (slot as u32) * 4 + (comp as u32);
                    let obit = 432 + (slot as u32) * 4 + (comp as u32);
                    imap_generic[slot][comp] = read_bit(&words, ibit);
                    omap_generic[slot][comp] = read_bit(&words, obit);
                }
            }
            SphStageIo::Vtg {
                imap_position,
                imap_generic,
                imap_point_size: read_bit(&words, 187),
                imap_instance_id: read_bit(&words, 350),
                imap_vertex_id: read_bit(&words, 351),
                omap_position: [
                    read_bit(&words, 428),
                    read_bit(&words, 429),
                    read_bit(&words, 430),
                    read_bit(&words, 431),
                ],
                omap_generic,
                omap_point_size: read_bit(&words, 427),
            }
        }
        SphType::Pixel => {
            let mut imap_generic = [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT];
            for slot in 0..MAXWELL_GENERIC_ATTR_COUNT {
                for comp in 0..4 {
                    let lo = 192 + (slot as u32) * 8 + (comp as u32) * 2;
                    imap_generic[slot][comp] = SphInterpMode::from_raw(read_mw(&words, lo, lo + 1));
                }
            }
            let mut omap_color = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
            for rt in 0..MAXWELL_COLOR_TARGET_COUNT {
                for comp in 0..4 {
                    let bit = 576 + (rt as u32) * 4 + (comp as u32);
                    omap_color[rt][comp] = read_bit(&words, bit);
                }
            }
            SphStageIo::Pixel {
                imap_position,
                imap_generic,
                omap_color,
                omap_sample_mask: read_bit(&words, 608),
                omap_depth: read_bit(&words, 609),
            }
        }
    };

    Ok(MaxwellSphHeader {
        sph_type,
        version: raw_version as u8,
        shader_type,
        mrt_enable,
        kills_pixels,
        does_global_store,
        sass_version,
        does_load_or_store,
        does_fp64,
        stream_out_mask,
        local_memory_low_size,
        local_memory_high_size,
        local_memory_crs_size,
        io,
    })
}

/// Parses an SPHv3 header and validates that its stage matches `expected`.
pub fn parse_maxwell_sph_v3_for_stage(
    bytes: &[u8],
    expected: ShaderStage,
) -> Result<MaxwellSphHeader, SphError> {
    let header = parse_maxwell_sph_v3(bytes)?;
    let found = header.stage();
    if found != expected {
        return Err(SphError::StageMismatch { expected, found });
    }
    Ok(header)
}

impl MaxwellSphHeader {
    pub const fn stage(&self) -> ShaderStage {
        self.shader_type.to_shader_stage()
    }

    /// Encodes this SPHv3 header into its canonical 0x50-byte little-endian layout.
    pub fn encode(&self) -> [u8; MAXWELL_SPH_BYTE_LEN] {
        let mut words = [0u32; MAXWELL_SPH_WORDS];
        write_mw(&mut words, 0, 4, self.sph_type as u32);
        write_mw(&mut words, 5, 9, u32::from(self.version));
        write_mw(&mut words, 10, 13, self.shader_type as u32);
        write_bit(&mut words, 14, self.mrt_enable);
        write_bit(&mut words, 15, self.kills_pixels);
        write_bit(&mut words, 16, self.does_global_store);
        write_mw(&mut words, 17, 20, u32::from(self.sass_version));
        write_bit(&mut words, 26, self.does_load_or_store);
        write_bit(&mut words, 27, self.does_fp64);
        write_mw(&mut words, 28, 31, u32::from(self.stream_out_mask));
        write_mw(&mut words, 32, 55, self.local_memory_low_size);
        write_mw(&mut words, 64, 87, self.local_memory_high_size);
        write_mw(&mut words, 96, 119, self.local_memory_crs_size);

        match &self.io {
            SphStageIo::Vtg {
                imap_position,
                imap_generic,
                imap_point_size,
                imap_instance_id,
                imap_vertex_id,
                omap_position,
                omap_generic,
                omap_point_size,
            } => {
                write_bit(&mut words, 187, *imap_point_size);
                for (comp, &enabled) in imap_position.iter().enumerate() {
                    write_bit(&mut words, 188 + comp as u32, enabled);
                }
                for slot in 0..MAXWELL_GENERIC_ATTR_COUNT {
                    for comp in 0..4 {
                        write_bit(
                            &mut words,
                            192 + (slot as u32) * 4 + comp as u32,
                            imap_generic[slot][comp],
                        );
                        write_bit(
                            &mut words,
                            432 + (slot as u32) * 4 + comp as u32,
                            omap_generic[slot][comp],
                        );
                    }
                }
                write_bit(&mut words, 350, *imap_instance_id);
                write_bit(&mut words, 351, *imap_vertex_id);
                write_bit(&mut words, 427, *omap_point_size);
                for (comp, &enabled) in omap_position.iter().enumerate() {
                    write_bit(&mut words, 428 + comp as u32, enabled);
                }
            }
            SphStageIo::Pixel {
                imap_position,
                imap_generic,
                omap_color,
                omap_sample_mask,
                omap_depth,
            } => {
                for (comp, &enabled) in imap_position.iter().enumerate() {
                    write_bit(&mut words, 188 + comp as u32, enabled);
                }
                for slot in 0..MAXWELL_GENERIC_ATTR_COUNT {
                    for comp in 0..4 {
                        let lo = 192 + (slot as u32) * 8 + (comp as u32) * 2;
                        write_mw(&mut words, lo, lo + 1, imap_generic[slot][comp] as u32);
                    }
                }
                for rt in 0..MAXWELL_COLOR_TARGET_COUNT {
                    for comp in 0..4 {
                        write_bit(
                            &mut words,
                            576 + (rt as u32) * 4 + comp as u32,
                            omap_color[rt][comp],
                        );
                    }
                }
                write_bit(&mut words, 608, *omap_sample_mask);
                write_bit(&mut words, 609, *omap_depth);
            }
        }

        let mut out = [0u8; MAXWELL_SPH_BYTE_LEN];
        for (idx, word) in words.iter().enumerate() {
            out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        out
    }

    /// Maps each packed pixel-shader output GPR (`R0, R1, ...`) to `(render_target, component)`.
    /// Returns `None` for VTG headers.
    pub fn pixel_color_output_registers(&self) -> Option<Vec<(u8, u8)>> {
        let SphStageIo::Pixel { omap_color, .. } = &self.io else {
            return None;
        };
        let mut regs = Vec::new();
        for (rt, comps) in omap_color.iter().enumerate() {
            for (comp, &enabled) in comps.iter().enumerate() {
                if enabled {
                    regs.push((rt as u8, comp as u8));
                }
            }
        }
        Some(regs)
    }

    /// Builds a clean vertex SPHv3 header with the given input/output masks.
    pub fn vertex_with_io(
        imap_generic: [[bool; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        omap_position: [bool; 4],
        omap_generic: [[bool; 4]; MAXWELL_GENERIC_ATTR_COUNT],
    ) -> Self {
        Self {
            sph_type: SphType::Vtg,
            version: MAXWELL_SPH_VERSION_3,
            shader_type: SphShaderType::Vertex,
            mrt_enable: false,
            kills_pixels: false,
            does_global_store: false,
            sass_version: 0,
            does_load_or_store: false,
            does_fp64: false,
            stream_out_mask: 0,
            local_memory_low_size: 0,
            local_memory_high_size: 0,
            local_memory_crs_size: 0,
            io: SphStageIo::Vtg {
                imap_position: [false; 4],
                imap_generic,
                imap_point_size: false,
                imap_instance_id: false,
                imap_vertex_id: false,
                omap_position,
                omap_generic,
                omap_point_size: false,
            },
        }
    }

    /// Builds a clean pixel SPHv3 header with the given interpolation and color-output masks.
    pub fn pixel_with_io(
        imap_position: [bool; 4],
        imap_generic: [[SphInterpMode; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        omap_color: [[bool; 4]; MAXWELL_COLOR_TARGET_COUNT],
        omap_depth: bool,
    ) -> Self {
        Self {
            sph_type: SphType::Pixel,
            version: MAXWELL_SPH_VERSION_3,
            shader_type: SphShaderType::Pixel,
            mrt_enable: omap_color.iter().skip(1).any(|c| c.iter().any(|&b| b)),
            kills_pixels: false,
            does_global_store: false,
            sass_version: 0,
            does_load_or_store: false,
            does_fp64: false,
            stream_out_mask: 0,
            local_memory_low_size: 0,
            local_memory_high_size: 0,
            local_memory_crs_size: 0,
            io: SphStageIo::Pixel {
                imap_position,
                imap_generic,
                omap_color,
                omap_sample_mask: false,
                omap_depth,
            },
        }
    }
}

pub fn abi_self_check() -> bool {
    let mut g_in = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
    g_in[0] = [true, true, true, false];
    let vs = MaxwellSphHeader::vertex_with_io(g_in, [true; 4], g_in);
    let encoded = vs.encode();
    parse_maxwell_sph_v3_for_stage(&encoded, ShaderStage::Vertex).ok() == Some(vs)
        && MAXWELL_SPH_BYTE_LEN == 0x50
        && ATTR_OFFSET_GENERIC_END == 0x280
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_vertex_sph_v3_bitfields() {
        let mut imap_generic = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        let mut omap_generic = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        imap_generic[0] = [true, true, true, false];
        imap_generic[1] = [true, true, true, true];
        omap_generic[0] = [true, true, true, true];
        omap_generic[31] = [false, false, false, true];
        let mut header = MaxwellSphHeader::vertex_with_io(imap_generic, [true; 4], omap_generic);
        header.local_memory_low_size = 0x12_3456;
        header.local_memory_high_size = 0x0a_bcde;
        header.local_memory_crs_size = 0x00_0200;
        header.sass_version = 5;

        let encoded = header.encode();
        // Verify raw common header bits per cla097sph.h.
        let w0 = u32::from_le_bytes(encoded[0..4].try_into().unwrap());
        assert_eq!(w0 & 0x1f, 1); // TYPE_01_VTG
        assert_eq!((w0 >> 5) & 0x1f, 3); // VERSION 3
        assert_eq!((w0 >> 10) & 0x0f, 1); // SHADER_TYPE_VERTEX
        assert_eq!((w0 >> 17) & 0x0f, 5); // SASS_VERSION
        // Verify OMAP_POSITION bits 428..431 live in word 13 bits 12..15.
        let w13 = u32::from_le_bytes(encoded[13 * 4..14 * 4].try_into().unwrap());
        assert_eq!((w13 >> 12) & 0xf, 0xf);

        let decoded = parse_maxwell_sph_v3_for_stage(&encoded, ShaderStage::Vertex).unwrap();
        assert_eq!(decoded, header);
    }

    #[test]
    fn round_trips_vertex_a_sph_type_zero_as_the_vertex_stage() {
        let mut header = MaxwellSphHeader::vertex_with_io(
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
            [true; 4],
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        );
        header.shader_type = SphShaderType::VertexA;

        let encoded = header.encode();
        let first_word = u32::from_le_bytes(encoded[0..4].try_into().unwrap());
        assert_eq!((first_word >> 10) & 0x0f, 0);

        let decoded = parse_maxwell_sph_v3_for_stage(&encoded, ShaderStage::Vertex).unwrap();
        assert_eq!(decoded, header);
        assert_eq!(decoded.stage(), ShaderStage::Vertex);
    }

    #[test]
    fn rejects_vertex_a_shader_type_zero_in_a_pixel_sph() {
        let mut encoded = MaxwellSphHeader::pixel_with_io(
            [false; 4],
            [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT],
            [[true; 4]; MAXWELL_COLOR_TARGET_COUNT],
            false,
        ).encode();
        let mut first_word = u32::from_le_bytes(encoded[0..4].try_into().unwrap());
        first_word &= !(0x0f << 10);
        encoded[0..4].copy_from_slice(&first_word.to_le_bytes());

        assert_eq!(
            parse_maxwell_sph_v3(&encoded),
            Err(SphError::TypeShaderMismatch {
                sph_type: SphType::Pixel,
                shader_type: SphShaderType::VertexA,
            })
        );
    }

    #[test]
    fn round_trips_pixel_sph_v3_and_color_register_map() {
        let mut imap_generic = [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        imap_generic[0] = [
            SphInterpMode::Perspective,
            SphInterpMode::Perspective,
            SphInterpMode::Perspective,
            SphInterpMode::Perspective,
        ];
        imap_generic[2] = [
            SphInterpMode::Constant,
            SphInterpMode::ScreenLinear,
            SphInterpMode::Unused,
            SphInterpMode::Unused,
        ];
        let mut omap_color = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
        omap_color[0] = [true, true, true, true];
        omap_color[1] = [true, false, false, true];

        let header =
            MaxwellSphHeader::pixel_with_io([true, true, false, true], imap_generic, omap_color, true);
        let encoded = header.encode();
        let w0 = u32::from_le_bytes(encoded[0..4].try_into().unwrap());
        assert_eq!(w0 & 0x1f, 2); // TYPE_02_PS
        assert_eq!((w0 >> 5) & 0x1f, 3); // VERSION 3
        assert_eq!((w0 >> 10) & 0x0f, 5); // SHADER_TYPE_PIXEL
        // OMAP_DEPTH is bit 609 -> word 19 bit 1.
        let w19 = u32::from_le_bytes(encoded[19 * 4..20 * 4].try_into().unwrap());
        assert_eq!((w19 >> 1) & 1, 1);

        let decoded = parse_maxwell_sph_v3_for_stage(&encoded, ShaderStage::Fragment).unwrap();
        assert_eq!(decoded, header);
        assert_eq!(
            decoded.pixel_color_output_registers().unwrap(),
            vec![(0, 0), (0, 1), (0, 2), (0, 3), (1, 0), (1, 3)]
        );
    }

    #[test]
    fn rejects_truncation_bad_version_and_stage_mismatch() {
        assert_eq!(
            parse_maxwell_sph_v3(&[0u8; 0x4f]),
            Err(SphError::InvalidLength(0x4f))
        );

        let mut bad = MaxwellSphHeader::vertex_with_io(
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
            [true; 4],
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        )
        .encode();
        // Force version = 4.
        bad[0] = (bad[0] & !0xe0) | (4 << 5);
        bad[1] &= !0x03;
        assert_eq!(parse_maxwell_sph_v3(&bad), Err(SphError::UnsupportedVersion(4)));

        // Valid vertex header checked as fragment must fail.
        let vs = MaxwellSphHeader::vertex_with_io(
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
            [true; 4],
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        )
        .encode();
        assert_eq!(
            parse_maxwell_sph_v3_for_stage(&vs, ShaderStage::Fragment),
            Err(SphError::StageMismatch {
                expected: ShaderStage::Fragment,
                found: ShaderStage::Vertex,
            })
        );

        // SPH_TYPE = PS with SHADER_TYPE = Vertex must fail.
        let mut mismatch = vs;
        mismatch[0] = (mismatch[0] & !0x1f) | 2;
        assert_eq!(
            parse_maxwell_sph_v3(&mismatch),
            Err(SphError::TypeShaderMismatch {
                sph_type: SphType::Pixel,
                shader_type: SphShaderType::Vertex,
            })
        );
    }

    #[test]
    fn abi_self_check_passes() {
        assert!(abi_self_check());
    }
}
