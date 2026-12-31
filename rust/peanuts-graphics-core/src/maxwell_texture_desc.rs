//! Maxwell B197 Texture Image Control (TIC) and Texture Sampler Control (TSC)
//! descriptor parsers.
//!
//! Bit positions and enumerations are transcribed verbatim from MIT-licensed
//! `NVIDIA/open-gpu-doc/classes/3d/clb197tex.h`. No GPL-3.0 code is used.
//!
//! Includes all 14 ASTC 2D block formats (natively decoded on Adreno 810),
//! BC/DXT, ETC2/EAC, depth/stencil, and standard uncompressed color formats.

/// Size of a Maxwell TIC or TSC descriptor in bytes (8 x `u32` = 256 bits).
pub const MAXWELL_TEX_DESCRIPTOR_BYTES: usize = 32;
/// Word count of a Maxwell TIC or TSC descriptor.
pub const MAXWELL_TEX_DESCRIPTOR_WORDS: usize = 8;

/// Extracts inclusive bit range `[lo..=hi]` across an 8-word (256-bit) descriptor.
/// Corresponds to the `MW(hi:lo)` macro in `clb197tex.h`.
#[inline]
fn extract_mw(words: &[u32; MAXWELL_TEX_DESCRIPTOR_WORDS], lo: u32, hi: u32) -> u32 {
    debug_assert!(lo <= hi && hi < 256 && (hi - lo) < 32);
    let word_idx = (lo / 32) as usize;
    let bit_off = lo % 32;
    let width = hi - lo + 1;
    let mask = if width == 32 {
        u32::MAX
    } else {
        (1u32 << width) - 1
    };
    let low_part = words[word_idx] >> bit_off;
    let raw = if bit_off + width > 32 {
        low_part | (words[word_idx + 1] << (32 - bit_off))
    } else {
        low_part
    };
    raw & mask
}

#[inline]
fn extract_word_bits(word: u32, lo: u32, hi: u32) -> u32 {
    let width = hi - lo + 1;
    let mask = if width == 32 {
        u32::MAX
    } else {
        (1u32 << width) - 1
    };
    (word >> lo) & mask
}

#[inline]
fn sign_extend_13(value: u32) -> i32 {
    let v = (value & 0x1fff) as i32;
    if (v & 0x1000) != 0 {
        v - 0x2000
    } else {
        v
    }
}

#[inline]
fn decode_u32_words(bytes: &[u8]) -> Result<[u32; MAXWELL_TEX_DESCRIPTOR_WORDS], TextureDescError> {
    if bytes.len() < MAXWELL_TEX_DESCRIPTOR_BYTES {
        return Err(TextureDescError::TruncatedDescriptor {
            provided: bytes.len(),
        });
    }
    let mut words = [0u32; MAXWELL_TEX_DESCRIPTOR_WORDS];
    for (i, chunk) in bytes[..MAXWELL_TEX_DESCRIPTOR_BYTES]
        .chunks_exact(4)
        .enumerate()
    {
        words[i] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    Ok(words)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextureDescError {
    TruncatedDescriptor { provided: usize },
    UnsupportedHeaderVersion(u8),
    InvalidComponentFormat(u8),
    InvalidDataType { component: &'static str, value: u8 },
    InvalidSwizzle { channel: &'static str, value: u8 },
    InvalidTextureType(u8),
    InvalidBlockGobs { axis: &'static str, value: u8 },
    InvalidSampleCount(u8),
    InvalidPitch(u32),
    InvalidMipRange { min_mip: u8, max_mip: u8 },
    InvalidAddressMode { axis: &'static str, value: u8 },
    InvalidMagFilter(u8),
    InvalidMinFilter(u8),
    InvalidMipFilter(u8),
    InvalidReductionFilter(u8),
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TicHeaderVersion {
    OneDBuffer = 0,
    PitchColorKey = 1,
    Pitch = 2,
    BlockLinear = 3,
    BlockLinearColorKey = 4,
}

impl TicHeaderVersion {
    fn from_raw(raw: u8) -> Result<Self, TextureDescError> {
        match raw {
            0 => Ok(Self::OneDBuffer),
            1 => Ok(Self::PitchColorKey),
            2 => Ok(Self::Pitch),
            3 => Ok(Self::BlockLinear),
            4 => Ok(Self::BlockLinearColorKey),
            other => Err(TextureDescError::UnsupportedHeaderVersion(other)),
        }
    }

    pub const fn is_block_linear(self) -> bool {
        matches!(self, Self::BlockLinear | Self::BlockLinearColorKey)
    }

    pub const fn is_pitch(self) -> bool {
        matches!(self, Self::Pitch | Self::PitchColorKey)
    }
}

/// Maxwell `COMPONENTS_SIZES_*` format values from `clb197tex.h` lines 267–342.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TicComponentFormat {
    R32G32B32A32 = 0x01,
    R32G32B32 = 0x02,
    R16G16B16A16 = 0x03,
    R32G32 = 0x04,
    R32B24G8 = 0x05,
    Etc2Rgb = 0x06,
    X8B8G8R8 = 0x07,
    A8B8G8R8 = 0x08,
    A2B10G10R10 = 0x09,
    Etc2RgbPta = 0x0a,
    Etc2Rgba = 0x0b,
    R16G16 = 0x0c,
    G8R24 = 0x0d,
    G24R8 = 0x0e,
    R32 = 0x0f,
    Bc6hSf16 = 0x10,
    Bc6hUf16 = 0x11,
    A4B4G4R4 = 0x12,
    A5B5G5R1 = 0x13,
    A1B5G5R5 = 0x14,
    B5G6R5 = 0x15,
    B6G5R5 = 0x16,
    Bc7u = 0x17,
    G8R8 = 0x18,
    Eac = 0x19,
    EacX2 = 0x1a,
    R16 = 0x1b,
    Y8Video = 0x1c,
    R8 = 0x1d,
    G4R4 = 0x1e,
    R1 = 0x1f,
    E5B9G9R9SharedExp = 0x20,
    Bf10Gf11Rf11 = 0x21,
    G8B8G8R8 = 0x22,
    B8G8R8G8 = 0x23,
    Dxt1 = 0x24,
    Dxt23 = 0x25,
    Dxt45 = 0x26,
    Dxn1 = 0x27,
    Dxn2 = 0x28,
    Z24S8 = 0x29,
    X8Z24 = 0x2a,
    S8Z24 = 0x2b,
    Zf32 = 0x2f,
    Zf32X24S8 = 0x30,
    Z16 = 0x3a,
    Astc2d4x4 = 0x40,
    Astc2d5x5 = 0x41,
    Astc2d6x6 = 0x42,
    Astc2d8x8 = 0x44,
    Astc2d10x10 = 0x45,
    Astc2d12x12 = 0x46,
    Astc2d5x4 = 0x50,
    Astc2d6x5 = 0x51,
    Astc2d8x6 = 0x52,
    Astc2d10x8 = 0x53,
    Astc2d12x10 = 0x54,
    Astc2d8x5 = 0x55,
    Astc2d10x5 = 0x56,
    Astc2d10x6 = 0x57,
}

impl TicComponentFormat {
    pub fn from_raw(raw: u8) -> Result<Self, TextureDescError> {
        match raw {
            0x01 => Ok(Self::R32G32B32A32),
            0x02 => Ok(Self::R32G32B32),
            0x03 => Ok(Self::R16G16B16A16),
            0x04 => Ok(Self::R32G32),
            0x05 => Ok(Self::R32B24G8),
            0x06 => Ok(Self::Etc2Rgb),
            0x07 => Ok(Self::X8B8G8R8),
            0x08 => Ok(Self::A8B8G8R8),
            0x09 => Ok(Self::A2B10G10R10),
            0x0a => Ok(Self::Etc2RgbPta),
            0x0b => Ok(Self::Etc2Rgba),
            0x0c => Ok(Self::R16G16),
            0x0d => Ok(Self::G8R24),
            0x0e => Ok(Self::G24R8),
            0x0f => Ok(Self::R32),
            0x10 => Ok(Self::Bc6hSf16),
            0x11 => Ok(Self::Bc6hUf16),
            0x12 => Ok(Self::A4B4G4R4),
            0x13 => Ok(Self::A5B5G5R1),
            0x14 => Ok(Self::A1B5G5R5),
            0x15 => Ok(Self::B5G6R5),
            0x16 => Ok(Self::B6G5R5),
            0x17 => Ok(Self::Bc7u),
            0x18 => Ok(Self::G8R8),
            0x19 => Ok(Self::Eac),
            0x1a => Ok(Self::EacX2),
            0x1b => Ok(Self::R16),
            0x1c => Ok(Self::Y8Video),
            0x1d => Ok(Self::R8),
            0x1e => Ok(Self::G4R4),
            0x1f => Ok(Self::R1),
            0x20 => Ok(Self::E5B9G9R9SharedExp),
            0x21 => Ok(Self::Bf10Gf11Rf11),
            0x22 => Ok(Self::G8B8G8R8),
            0x23 => Ok(Self::B8G8R8G8),
            0x24 => Ok(Self::Dxt1),
            0x25 => Ok(Self::Dxt23),
            0x26 => Ok(Self::Dxt45),
            0x27 => Ok(Self::Dxn1),
            0x28 => Ok(Self::Dxn2),
            0x29 => Ok(Self::Z24S8),
            0x2a => Ok(Self::X8Z24),
            0x2b => Ok(Self::S8Z24),
            0x2f => Ok(Self::Zf32),
            0x30 => Ok(Self::Zf32X24S8),
            0x3a => Ok(Self::Z16),
            0x40 => Ok(Self::Astc2d4x4),
            0x41 => Ok(Self::Astc2d5x5),
            0x42 => Ok(Self::Astc2d6x6),
            0x44 => Ok(Self::Astc2d8x8),
            0x45 => Ok(Self::Astc2d10x10),
            0x46 => Ok(Self::Astc2d12x12),
            0x50 => Ok(Self::Astc2d5x4),
            0x51 => Ok(Self::Astc2d6x5),
            0x52 => Ok(Self::Astc2d8x6),
            0x53 => Ok(Self::Astc2d10x8),
            0x54 => Ok(Self::Astc2d12x10),
            0x55 => Ok(Self::Astc2d8x5),
            0x56 => Ok(Self::Astc2d10x5),
            0x57 => Ok(Self::Astc2d10x6),
            other => Err(TextureDescError::InvalidComponentFormat(other)),
        }
    }

    /// Returns `(block_width, block_height)` for all 14 ASTC 2D formats,
    /// which Adreno 810 decodes natively in hardware.
    pub const fn astc_block_dims(self) -> Option<(u8, u8)> {
        match self {
            Self::Astc2d4x4 => Some((4, 4)),
            Self::Astc2d5x4 => Some((5, 4)),
            Self::Astc2d5x5 => Some((5, 5)),
            Self::Astc2d6x5 => Some((6, 5)),
            Self::Astc2d6x6 => Some((6, 6)),
            Self::Astc2d8x5 => Some((8, 5)),
            Self::Astc2d8x6 => Some((8, 6)),
            Self::Astc2d8x8 => Some((8, 8)),
            Self::Astc2d10x5 => Some((10, 5)),
            Self::Astc2d10x6 => Some((10, 6)),
            Self::Astc2d10x8 => Some((10, 8)),
            Self::Astc2d10x10 => Some((10, 10)),
            Self::Astc2d12x10 => Some((12, 10)),
            Self::Astc2d12x12 => Some((12, 12)),
            _ => None,
        }
    }

    pub const fn is_astc(self) -> bool {
        self.astc_block_dims().is_some()
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TicDataType {
    Snorm = 1,
    Unorm = 2,
    Sint = 3,
    Uint = 4,
    SnormForceFp16 = 5,
    UnormForceFp16 = 6,
    Float = 7,
}

impl TicDataType {
    fn from_raw(component: &'static str, raw: u8) -> Result<Self, TextureDescError> {
        match raw {
            1 => Ok(Self::Snorm),
            2 => Ok(Self::Unorm),
            3 => Ok(Self::Sint),
            4 => Ok(Self::Uint),
            5 => Ok(Self::SnormForceFp16),
            6 => Ok(Self::UnormForceFp16),
            7 => Ok(Self::Float),
            other => Err(TextureDescError::InvalidDataType {
                component,
                value: other,
            }),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TicSwizzle {
    Zero = 0,
    R = 2,
    G = 3,
    B = 4,
    A = 5,
    OneInt = 6,
    OneFloat = 7,
}

impl TicSwizzle {
    fn from_raw(channel: &'static str, raw: u8) -> Result<Self, TextureDescError> {
        match raw {
            0 => Ok(Self::Zero),
            2 => Ok(Self::R),
            3 => Ok(Self::G),
            4 => Ok(Self::B),
            5 => Ok(Self::A),
            6 => Ok(Self::OneInt),
            7 => Ok(Self::OneFloat),
            other => Err(TextureDescError::InvalidSwizzle {
                channel,
                value: other,
            }),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TicTextureType {
    OneD = 0,
    TwoD = 1,
    ThreeD = 2,
    Cubemap = 3,
    OneDArray = 4,
    TwoDArray = 5,
    OneDBuffer = 6,
    TwoDNoMipmap = 7,
    CubemapArray = 8,
}

impl TicTextureType {
    fn from_raw(raw: u8) -> Result<Self, TextureDescError> {
        match raw {
            0 => Ok(Self::OneD),
            1 => Ok(Self::TwoD),
            2 => Ok(Self::ThreeD),
            3 => Ok(Self::Cubemap),
            4 => Ok(Self::OneDArray),
            5 => Ok(Self::TwoDArray),
            6 => Ok(Self::OneDBuffer),
            7 => Ok(Self::TwoDNoMipmap),
            8 => Ok(Self::CubemapArray),
            other => Err(TextureDescError::InvalidTextureType(other)),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TicMemoryLayout {
    /// Block-linear layout; GOB counts are powers of two (`1, 2, 4, 8, 16, 32`).
    BlockLinear {
        gobs_per_block_width: u8,
        gobs_per_block_height: u8,
        gobs_per_block_depth: u8,
        tile_width_in_gobs: u8,
    },
    /// Linear pitch layout; `pitch_bytes` is 32-byte aligned.
    Pitch { pitch_bytes: u32 },
    /// Linear 1D texel-buffer layout (`NVB197_TEXHEAD_1D_*`, 1-byte aligned VA).
    OneDBuffer,
}

/// Decoded Maxwell B197 Texture Image Control (TIC) entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellTicDescriptor {
    pub header_version: TicHeaderVersion,
    pub format: TicComponentFormat,
    pub data_types: [TicDataType; 4],
    pub swizzles: [TicSwizzle; 4],
    pub gpu_address: u64,
    pub layout: TicMemoryLayout,
    pub texture_type: TicTextureType,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub max_mip_level: u8,
    pub res_view_min_mip: u8,
    pub res_view_max_mip: u8,
    pub min_lod_clamp_raw: u16,
    pub depth_texture: bool,
    pub srgb: bool,
    pub normalized_coords: bool,
    pub multisample_count_raw: u8,
}

impl MaxwellTicDescriptor {
    pub fn parse_bytes(bytes: &[u8]) -> Result<Self, TextureDescError> {
        let words = decode_u32_words(bytes)?;
        Self::parse_words(&words)
    }

    pub fn parse_words(words: &[u32; MAXWELL_TEX_DESCRIPTOR_WORDS]) -> Result<Self, TextureDescError> {
        let header_version = TicHeaderVersion::from_raw(extract_mw(words, 85, 87) as u8)?;
        let format = TicComponentFormat::from_raw(extract_mw(words, 0, 6) as u8)?;
        let data_types = [
            TicDataType::from_raw("R", extract_mw(words, 7, 9) as u8)?,
            TicDataType::from_raw("G", extract_mw(words, 10, 12) as u8)?,
            TicDataType::from_raw("B", extract_mw(words, 13, 15) as u8)?,
            TicDataType::from_raw("A", extract_mw(words, 16, 18) as u8)?,
        ];
        let swizzles = [
            TicSwizzle::from_raw("X", extract_mw(words, 19, 21) as u8)?,
            TicSwizzle::from_raw("Y", extract_mw(words, 22, 24) as u8)?,
            TicSwizzle::from_raw("Z", extract_mw(words, 25, 27) as u8)?,
            TicSwizzle::from_raw("W", extract_mw(words, 28, 30) as u8)?,
        ];

        if header_version == TicHeaderVersion::OneDBuffer {
            let addr_lo = u64::from(extract_mw(words, 32, 63));
            let addr_hi = u64::from(extract_mw(words, 64, 79));
            let gpu_address = (addr_hi << 32) | addr_lo;
            let width_hi = extract_mw(words, 96, 111);
            let width_lo = extract_mw(words, 128, 143);
            let width_m1 = (width_hi << 16) | width_lo;
            let width = width_m1
                .checked_add(1)
                .ok_or(TextureDescError::InvalidPitch(width_m1))?;
            let srgb = extract_mw(words, 150, 150) != 0;
            let texture_type = TicTextureType::from_raw(extract_mw(words, 151, 154) as u8)?;
            return Ok(Self {
                header_version,
                format,
                data_types,
                swizzles,
                gpu_address,
                layout: TicMemoryLayout::OneDBuffer,
                texture_type,
                width,
                height: 1,
                depth: 1,
                max_mip_level: 0,
                res_view_min_mip: 0,
                res_view_max_mip: 0,
                min_lod_clamp_raw: 0,
                depth_texture: false,
                srgb,
                normalized_coords: false,
                multisample_count_raw: 0,
            });
        }

        let (gpu_address, layout) = if header_version.is_block_linear() {
            let lo = u64::from(extract_mw(words, 41, 63));
            let hi = u64::from(extract_mw(words, 64, 79));
            let addr = (hi << 32) | (lo << 9);
            let gw = extract_mw(words, 96, 98) as u8;
            let gh = extract_mw(words, 99, 101) as u8;
            let gd = extract_mw(words, 102, 104) as u8;
            let tw = extract_mw(words, 106, 108) as u8;
            if gw > 5 {
                return Err(TextureDescError::InvalidBlockGobs { axis: "width", value: gw });
            }
            if gh > 5 {
                return Err(TextureDescError::InvalidBlockGobs { axis: "height", value: gh });
            }
            if gd > 5 {
                return Err(TextureDescError::InvalidBlockGobs { axis: "depth", value: gd });
            }
            if tw > 5 {
                return Err(TextureDescError::InvalidBlockGobs { axis: "tile_width", value: tw });
            }
            (
                addr,
                TicMemoryLayout::BlockLinear {
                    gobs_per_block_width: 1u8 << gw,
                    gobs_per_block_height: 1u8 << gh,
                    gobs_per_block_depth: 1u8 << gd,
                    tile_width_in_gobs: 1u8 << tw,
                },
            )
        } else {
            let lo = u64::from(extract_mw(words, 37, 63));
            let hi = u64::from(extract_mw(words, 64, 79));
            let addr = (hi << 32) | (lo << 5);
            let pitch_bytes = extract_mw(words, 96, 111) << 5;
            if pitch_bytes == 0 {
                return Err(TextureDescError::InvalidPitch(pitch_bytes));
            }
            (addr, TicMemoryLayout::Pitch { pitch_bytes })
        };

        let depth_texture = extract_mw(words, 123, 123) != 0;
        let max_mip_level = extract_mw(words, 124, 127) as u8;
        let width = extract_mw(words, 128, 143) + 1;
        let srgb = extract_mw(words, 150, 150) != 0;
        let texture_type = TicTextureType::from_raw(extract_mw(words, 151, 154) as u8)?;
        let height = extract_mw(words, 160, 175) + 1;
        let depth = extract_mw(words, 176, 189) + 1;
        let normalized_coords = extract_mw(words, 191, 191) != 0;
        let res_view_min_mip = extract_mw(words, 224, 227) as u8;
        let res_view_max_mip = extract_mw(words, 228, 231) as u8;
        if res_view_min_mip > res_view_max_mip {
            return Err(TextureDescError::InvalidMipRange {
                min_mip: res_view_min_mip,
                max_mip: res_view_max_mip,
            });
        }
        let multisample_count_raw = extract_mw(words, 232, 235) as u8;
        if matches!(multisample_count_raw, 7 | 12..=15) {
            return Err(TextureDescError::InvalidSampleCount(multisample_count_raw));
        }
        let min_lod_clamp_raw = extract_mw(words, 236, 247) as u16;

        Ok(Self {
            header_version,
            format,
            data_types,
            swizzles,
            gpu_address,
            layout,
            texture_type,
            width,
            height,
            depth,
            max_mip_level,
            res_view_min_mip,
            res_view_max_mip,
            min_lod_clamp_raw,
            depth_texture,
            srgb,
            normalized_coords,
            multisample_count_raw,
        })
    }

    pub fn min_lod_clamp(&self) -> f32 {
        f32::from(self.min_lod_clamp_raw) / 256.0
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TscAddressMode {
    Wrap = 0,
    Mirror = 1,
    ClampToEdge = 2,
    Border = 3,
    ClampOgl = 4,
    MirrorOnceClampToEdge = 5,
    MirrorOnceBorder = 6,
    MirrorOnceClampOgl = 7,
}

impl TscAddressMode {
    fn from_raw(axis: &'static str, raw: u8) -> Result<Self, TextureDescError> {
        match raw {
            0 => Ok(Self::Wrap),
            1 => Ok(Self::Mirror),
            2 => Ok(Self::ClampToEdge),
            3 => Ok(Self::Border),
            4 => Ok(Self::ClampOgl),
            5 => Ok(Self::MirrorOnceClampToEdge),
            6 => Ok(Self::MirrorOnceBorder),
            7 => Ok(Self::MirrorOnceClampOgl),
            other => Err(TextureDescError::InvalidAddressMode { axis, value: other }),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TscDepthCompareFunc {
    Never = 0,
    Less = 1,
    Equal = 2,
    LessEqual = 3,
    Greater = 4,
    NotEqual = 5,
    GreaterEqual = 6,
    Always = 7,
}

impl TscDepthCompareFunc {
    fn from_raw(raw: u8) -> Self {
        match raw & 7 {
            0 => Self::Never,
            1 => Self::Less,
            2 => Self::Equal,
            3 => Self::LessEqual,
            4 => Self::Greater,
            5 => Self::NotEqual,
            6 => Self::GreaterEqual,
            _ => Self::Always,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TscMagFilter {
    Point = 1,
    Linear = 2,
    Vcaa4Tap = 3,
    Vcaa8Tap = 4,
}

impl TscMagFilter {
    fn from_raw(raw: u8) -> Result<Self, TextureDescError> {
        match raw {
            1 => Ok(Self::Point),
            2 => Ok(Self::Linear),
            3 => Ok(Self::Vcaa4Tap),
            4 => Ok(Self::Vcaa8Tap),
            other => Err(TextureDescError::InvalidMagFilter(other)),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TscMinFilter {
    Point = 1,
    Linear = 2,
    Aniso = 3,
}

impl TscMinFilter {
    fn from_raw(raw: u8) -> Result<Self, TextureDescError> {
        match raw {
            1 => Ok(Self::Point),
            2 => Ok(Self::Linear),
            3 => Ok(Self::Aniso),
            other => Err(TextureDescError::InvalidMinFilter(other)),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TscMipFilter {
    None = 1,
    Point = 2,
    Linear = 3,
}

impl TscMipFilter {
    fn from_raw(raw: u8) -> Result<Self, TextureDescError> {
        match raw {
            1 => Ok(Self::None),
            2 => Ok(Self::Point),
            3 => Ok(Self::Linear),
            other => Err(TextureDescError::InvalidMipFilter(other)),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TscReductionFilter {
    None = 0,
    Minimum = 1,
    Maximum = 2,
}

impl TscReductionFilter {
    fn from_raw(raw: u8) -> Result<Self, TextureDescError> {
        match raw {
            0 => Ok(Self::None),
            1 => Ok(Self::Minimum),
            2 => Ok(Self::Maximum),
            other => Err(TextureDescError::InvalidReductionFilter(other)),
        }
    }
}

/// Decoded Maxwell B197 Texture Sampler Control (TSC) entry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaxwellTscDescriptor {
    pub address_u: TscAddressMode,
    pub address_v: TscAddressMode,
    pub address_p: TscAddressMode,
    pub depth_compare: bool,
    pub depth_compare_func: TscDepthCompareFunc,
    pub srgb: bool,
    pub max_anisotropy: u8,
    pub mag_filter: TscMagFilter,
    pub min_filter: TscMinFilter,
    pub mip_filter: TscMipFilter,
    pub reduction_filter: TscReductionFilter,
    pub mip_lod_bias_raw: i16,
    pub force_unnormalized_coords: bool,
    pub min_lod_clamp_raw: u16,
    pub max_lod_clamp_raw: u16,
    pub border_color_rgba: [f32; 4],
}

impl MaxwellTscDescriptor {
    pub fn parse_bytes(bytes: &[u8]) -> Result<Self, TextureDescError> {
        let words = decode_u32_words(bytes)?;
        Self::parse_words(&words)
    }

    pub fn parse_words(words: &[u32; MAXWELL_TEX_DESCRIPTOR_WORDS]) -> Result<Self, TextureDescError> {
        let w0 = words[0];
        let w1 = words[1];
        let w2 = words[2];

        let max_anisotropy = match extract_word_bits(w0, 20, 22) {
            0 => 1,
            1 => 2,
            2 => 4,
            3 => 6,
            4 => 8,
            5 => 10,
            6 => 12,
            _ => 16,
        };

        Ok(Self {
            address_u: TscAddressMode::from_raw("U", extract_word_bits(w0, 0, 2) as u8)?,
            address_v: TscAddressMode::from_raw("V", extract_word_bits(w0, 3, 5) as u8)?,
            address_p: TscAddressMode::from_raw("P", extract_word_bits(w0, 6, 8) as u8)?,
            depth_compare: extract_word_bits(w0, 9, 9) != 0,
            depth_compare_func: TscDepthCompareFunc::from_raw(extract_word_bits(w0, 10, 12) as u8),
            srgb: extract_word_bits(w0, 13, 13) != 0,
            max_anisotropy,
            mag_filter: TscMagFilter::from_raw(extract_word_bits(w1, 0, 2) as u8)?,
            min_filter: TscMinFilter::from_raw(extract_word_bits(w1, 4, 5) as u8)?,
            mip_filter: TscMipFilter::from_raw(extract_word_bits(w1, 6, 7) as u8)?,
            reduction_filter: TscReductionFilter::from_raw(extract_word_bits(w1, 10, 11) as u8)?,
            mip_lod_bias_raw: sign_extend_13(extract_word_bits(w1, 12, 24)) as i16,
            force_unnormalized_coords: extract_word_bits(w1, 25, 25) != 0,
            min_lod_clamp_raw: extract_word_bits(w2, 0, 11) as u16,
            max_lod_clamp_raw: extract_word_bits(w2, 12, 23) as u16,
            border_color_rgba: [
                f32::from_bits(words[4]),
                f32::from_bits(words[5]),
                f32::from_bits(words[6]),
                f32::from_bits(words[7]),
            ],
        })
    }

    /// Returns signed mip LOD bias in texels (5.8 signed fixed-point).
    pub fn mip_lod_bias(&self) -> f32 {
        f32::from(self.mip_lod_bias_raw) / 256.0
    }

    pub fn min_lod_clamp(&self) -> f32 {
        f32::from(self.min_lod_clamp_raw) / 256.0
    }

    pub fn max_lod_clamp(&self) -> f32 {
        f32::from(self.max_lod_clamp_raw) / 256.0
    }
}

/// Pure encoder helpers used by unit tests and bring-up fixtures.
pub mod encode {
    use super::*;

    fn set_mw(words: &mut [u32; MAXWELL_TEX_DESCRIPTOR_WORDS], lo: u32, hi: u32, value: u32) {
        let width = hi - lo + 1;
        let mask = if width == 32 {
            u32::MAX
        } else {
            (1u32 << width) - 1
        };
        let v = value & mask;
        let word_idx = (lo / 32) as usize;
        let bit_off = lo % 32;
        words[word_idx] &= !(mask << bit_off);
        words[word_idx] |= v << bit_off;
        if bit_off + width > 32 {
            let rem = 32 - bit_off;
            let hi_mask = mask >> rem;
            words[word_idx + 1] &= !hi_mask;
            words[word_idx + 1] |= v >> rem;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tic_block_linear_2d(
        format: TicComponentFormat,
        data_type: TicDataType,
        gpu_address: u64,
        width: u32,
        height: u32,
        gob_height_log2: u8,
        max_mip_level: u8,
        srgb: bool,
    ) -> [u32; MAXWELL_TEX_DESCRIPTOR_WORDS] {
        let mut w = [0u32; MAXWELL_TEX_DESCRIPTOR_WORDS];
        set_mw(&mut w, 0, 6, format as u32);
        let dt = data_type as u32;
        set_mw(&mut w, 7, 9, dt);
        set_mw(&mut w, 10, 12, dt);
        set_mw(&mut w, 13, 15, dt);
        set_mw(&mut w, 16, 18, dt);
        set_mw(&mut w, 19, 21, TicSwizzle::R as u32);
        set_mw(&mut w, 22, 24, TicSwizzle::G as u32);
        set_mw(&mut w, 25, 27, TicSwizzle::B as u32);
        set_mw(&mut w, 28, 30, TicSwizzle::A as u32);
        set_mw(&mut w, 41, 63, ((gpu_address >> 9) & 0x007f_ffff) as u32);
        set_mw(&mut w, 64, 79, ((gpu_address >> 32) & 0xffff) as u32);
        set_mw(&mut w, 85, 87, TicHeaderVersion::BlockLinear as u32);
        set_mw(&mut w, 99, 101, u32::from(gob_height_log2));
        set_mw(&mut w, 124, 127, u32::from(max_mip_level));
        set_mw(&mut w, 128, 143, width.saturating_sub(1));
        set_mw(&mut w, 150, 150, u32::from(srgb));
        set_mw(&mut w, 151, 154, TicTextureType::TwoD as u32);
        set_mw(&mut w, 160, 175, height.saturating_sub(1));
        set_mw(&mut w, 191, 191, 1);
        set_mw(&mut w, 228, 231, u32::from(max_mip_level));
        w
    }

    pub fn tic_pitch_2d(
        format: TicComponentFormat,
        data_type: TicDataType,
        gpu_address: u64,
        pitch_bytes: u32,
        width: u32,
        height: u32,
    ) -> [u32; MAXWELL_TEX_DESCRIPTOR_WORDS] {
        let mut w = [0u32; MAXWELL_TEX_DESCRIPTOR_WORDS];
        set_mw(&mut w, 0, 6, format as u32);
        let dt = data_type as u32;
        set_mw(&mut w, 7, 9, dt);
        set_mw(&mut w, 10, 12, dt);
        set_mw(&mut w, 13, 15, dt);
        set_mw(&mut w, 16, 18, dt);
        set_mw(&mut w, 19, 21, TicSwizzle::R as u32);
        set_mw(&mut w, 22, 24, TicSwizzle::G as u32);
        set_mw(&mut w, 25, 27, TicSwizzle::B as u32);
        set_mw(&mut w, 28, 30, TicSwizzle::A as u32);
        set_mw(&mut w, 37, 63, ((gpu_address >> 5) & 0x07ff_ffff) as u32);
        set_mw(&mut w, 64, 79, ((gpu_address >> 32) & 0xffff) as u32);
        set_mw(&mut w, 85, 87, TicHeaderVersion::Pitch as u32);
        set_mw(&mut w, 96, 111, pitch_bytes >> 5);
        set_mw(&mut w, 128, 143, width.saturating_sub(1));
        set_mw(&mut w, 151, 154, TicTextureType::TwoD as u32);
        set_mw(&mut w, 160, 175, height.saturating_sub(1));
        set_mw(&mut w, 191, 191, 1);
        w
    }

    pub fn tsc_linear_repeat(border_rgba: [f32; 4]) -> [u32; MAXWELL_TEX_DESCRIPTOR_WORDS] {
        let mut w = [0u32; MAXWELL_TEX_DESCRIPTOR_WORDS];
        w[0] = (TscAddressMode::Wrap as u32)
            | ((TscAddressMode::Wrap as u32) << 3)
            | ((TscAddressMode::Wrap as u32) << 6)
            | (4u32 << 20); // 8x aniso
        w[1] = (TscMagFilter::Linear as u32)
            | ((TscMinFilter::Linear as u32) << 4)
            | ((TscMipFilter::Linear as u32) << 6);
        w[2] = 0u32 | (0x0800u32 << 12); // min LOD 0.0, max LOD 8.0
        w[4] = border_rgba[0].to_bits();
        w[5] = border_rgba[1].to_bits();
        w[6] = border_rgba[2].to_bits();
        w[7] = border_rgba[3].to_bits();
        w
    }
}

pub fn abi_self_check() -> bool {
    let tic_w = encode::tic_block_linear_2d(
        TicComponentFormat::Astc2d6x6,
        TicDataType::Unorm,
        0x10_2000_0000,
        1280,
        720,
        4,
        3,
        true,
    );
    let tsc_w = encode::tsc_linear_repeat([0.0, 0.0, 0.0, 1.0]);
    let Ok(tic) = MaxwellTicDescriptor::parse_words(&tic_w) else {
        return false;
    };
    let Ok(tsc) = MaxwellTscDescriptor::parse_words(&tsc_w) else {
        return false;
    };
    tic.format.is_astc()
        && tic.format.astc_block_dims() == Some((6, 6))
        && tic.gpu_address == 0x10_2000_0000
        && tic.width == 1280
        && tic.height == 720
        && tsc.max_anisotropy == 8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_block_linear_astc_tic_across_word_boundaries() {
        let words = encode::tic_block_linear_2d(
            TicComponentFormat::Astc2d6x6,
            TicDataType::Unorm,
            0x2a_bcde_0200,
            1920,
            1080,
            4,
            5,
            true,
        );
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let tic = MaxwellTicDescriptor::parse_bytes(&bytes).unwrap();
        assert_eq!(tic.header_version, TicHeaderVersion::BlockLinear);
        assert_eq!(tic.format, TicComponentFormat::Astc2d6x6);
        assert_eq!(tic.format.astc_block_dims(), Some((6, 6)));
        assert_eq!(tic.data_types, [TicDataType::Unorm; 4]);
        assert_eq!(
            tic.swizzles,
            [TicSwizzle::R, TicSwizzle::G, TicSwizzle::B, TicSwizzle::A]
        );
        assert_eq!(tic.gpu_address, 0x2a_bcde_0200);
        assert_eq!(
            tic.layout,
            TicMemoryLayout::BlockLinear {
                gobs_per_block_width: 1,
                gobs_per_block_height: 16,
                gobs_per_block_depth: 1,
                tile_width_in_gobs: 1,
            }
        );
        assert_eq!(tic.texture_type, TicTextureType::TwoD);
        assert_eq!(tic.width, 1920);
        assert_eq!(tic.height, 1080);
        assert_eq!(tic.depth, 1);
        assert_eq!(tic.max_mip_level, 5);
        assert_eq!(tic.res_view_max_mip, 5);
        assert!(tic.srgb);
        assert!(tic.normalized_coords);
    }

    #[test]
    fn parses_all_14_astc_2d_formats_and_pitch_tic() {
        let astc = [
            (0x40, (4, 4)),
            (0x50, (5, 4)),
            (0x41, (5, 5)),
            (0x51, (6, 5)),
            (0x42, (6, 6)),
            (0x55, (8, 5)),
            (0x52, (8, 6)),
            (0x44, (8, 8)),
            (0x56, (10, 5)),
            (0x57, (10, 6)),
            (0x53, (10, 8)),
            (0x45, (10, 10)),
            (0x54, (12, 10)),
            (0x46, (12, 12)),
        ];
        for (raw, dims) in astc {
            let fmt = TicComponentFormat::from_raw(raw).unwrap();
            assert_eq!(fmt.astc_block_dims(), Some(dims));
            assert!(fmt.is_astc());
        }

        let pitch_w = encode::tic_pitch_2d(
            TicComponentFormat::A8B8G8R8,
            TicDataType::Unorm,
            0x01_0040_0020,
            5120,
            1280,
            720,
        );
        let tic = MaxwellTicDescriptor::parse_words(&pitch_w).unwrap();
        assert_eq!(tic.header_version, TicHeaderVersion::Pitch);
        assert_eq!(tic.gpu_address, 0x01_0040_0020);
        assert_eq!(tic.layout, TicMemoryLayout::Pitch { pitch_bytes: 5120 });
        assert_eq!(tic.width, 1280);
        assert_eq!(tic.height, 720);
        assert!(!tic.format.is_astc());
    }

    #[test]
    fn parses_tsc_sampler_fields_and_signed_lod_bias() {
        let mut words = encode::tsc_linear_repeat([0.25, 0.5, 0.75, 1.0]);
        // Negative LOD bias: -1.5 = -384 in 5.8 signed fixed-point (13-bit two's complement).
        let neg_bias = ((-384i32) & 0x1fff) as u32;
        words[1] |= neg_bias << 12;
        words[1] |= 1u32 << 25; // force unnormalized coords
        let tsc = MaxwellTscDescriptor::parse_words(&words).unwrap();
        assert_eq!(tsc.address_u, TscAddressMode::Wrap);
        assert_eq!(tsc.address_v, TscAddressMode::Wrap);
        assert_eq!(tsc.address_p, TscAddressMode::Wrap);
        assert_eq!(tsc.mag_filter, TscMagFilter::Linear);
        assert_eq!(tsc.min_filter, TscMinFilter::Linear);
        assert_eq!(tsc.mip_filter, TscMipFilter::Linear);
        assert_eq!(tsc.max_anisotropy, 8);
        assert_eq!(tsc.mip_lod_bias(), -1.5);
        assert!(tsc.force_unnormalized_coords);
        assert_eq!(tsc.min_lod_clamp(), 0.0);
        assert_eq!(tsc.max_lod_clamp(), 8.0);
        assert_eq!(tsc.border_color_rgba, [0.25, 0.5, 0.75, 1.0]);
    }

    #[test]
    fn rejects_truncated_and_invalid_tic_and_tsc_fields() {
        assert_eq!(
            MaxwellTicDescriptor::parse_bytes(&[0u8; 31]),
            Err(TextureDescError::TruncatedDescriptor { provided: 31 })
        );
        // Header version 0 parses as OneDBuffer with 1-byte aligned 48-bit VA and 32-bit width.
        let mut w = encode::tic_pitch_2d(
            TicComponentFormat::A8B8G8R8,
            TicDataType::Unorm,
            0x2000,
            256,
            64,
            64,
        );
        w[1] = 0x1234_5679;
        w[2] = (w[2] & !(0x7u32 << 21)) | 0x00ab;
        w[3] = 0x0002; // width_hi = 2
        w[4] = (w[4] & 0xffff_0000) | 0x000f; // width_lo = 15 -> width = 0x20010
        let one_d = MaxwellTicDescriptor::parse_words(&w).unwrap();
        assert_eq!(one_d.header_version, TicHeaderVersion::OneDBuffer);
        assert_eq!(one_d.layout, TicMemoryLayout::OneDBuffer);
        assert_eq!(one_d.gpu_address, 0x00ab_1234_5679);
        assert_eq!(one_d.width, 0x0002_0010);
        // Invalid header version 5.
        w[2] |= 5u32 << 21;
        assert_eq!(
            MaxwellTicDescriptor::parse_words(&w),
            Err(TextureDescError::UnsupportedHeaderVersion(5))
        );
        // Invalid pitch == 0.
        let mut p0 = encode::tic_pitch_2d(
            TicComponentFormat::A8B8G8R8,
            TicDataType::Unorm,
            0x2000,
            256,
            64,
            64,
        );
        p0[3] = 0;
        assert_eq!(
            MaxwellTicDescriptor::parse_words(&p0),
            Err(TextureDescError::InvalidPitch(0))
        );
        // Invalid TSC mag filter == 0.
        let bad_tsc = [0u32; MAXWELL_TEX_DESCRIPTOR_WORDS];
        assert_eq!(
            MaxwellTscDescriptor::parse_words(&bad_tsc),
            Err(TextureDescError::InvalidMagFilter(0))
        );
    }

    #[test]
    fn abi_self_check_passes() {
        assert!(abi_self_check());
    }
}
