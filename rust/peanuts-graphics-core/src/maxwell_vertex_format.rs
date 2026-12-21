//! Rust-owned scalar Maxwell primitive topology and vertex-format decoding.
//!
//! These functions map raw B197 method values into stable renderer-facing
//! scalar enums. They do not create Vulkan objects, interpret GPU memory or
//! claim that unsupported Maxwell encodings are emulated.

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendTopology {
    PointList = 0,
    LineList = 1,
    LineStrip = 2,
    TriangleList = 3,
    TriangleStrip = 4,
    TriangleFan = 5,
    Unsupported = u32::MAX,
}

#[allow(non_camel_case_types)]
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendVertexFormat {
    Unsupported = 0,
    R32G32B32A32_SFLOAT = 1,
    R32G32B32A32_SINT = 2,
    R32G32B32A32_UINT = 3,
    R32G32B32_SFLOAT = 4,
    R32G32B32_SINT = 5,
    R32G32B32_UINT = 6,
    R16G16B16A16_SFLOAT = 7,
    R16G16B16A16_SNORM = 8,
    R16G16B16A16_UNORM = 9,
    R16G16B16A16_SINT = 10,
    R16G16B16A16_UINT = 11,
    R32G32_SFLOAT = 12,
    R32G32_SINT = 13,
    R32G32_UINT = 14,
    R16G16B16_SFLOAT = 15,
    R16G16B16_SNORM = 16,
    R16G16B16_UNORM = 17,
    R16G16B16_SINT = 18,
    R16G16B16_UINT = 19,
    R16G16B16A16_USCALED = 20,
    R16G16B16A16_SSCALED = 21,
    R8G8B8A8_UNORM = 22,
    R8G8B8A8_SNORM = 23,
    R8G8B8A8_UINT = 24,
    R8G8B8A8_SINT = 25,
    R16G16_SFLOAT = 26,
    R16G16_SNORM = 27,
    R16G16_UNORM = 28,
    R16G16_SINT = 29,
    R16G16_UINT = 30,
    R32_SFLOAT = 31,
    R32_SINT = 32,
    R32_UINT = 33,
    R8G8B8_UNORM = 34,
    R8G8B8_SNORM = 35,
    R8G8B8_UINT = 36,
    R8G8B8_SINT = 37,
    R8G8_UNORM = 38,
    R8G8_SNORM = 39,
    R8G8_UINT = 40,
    R8G8_SINT = 41,
    R16_SFLOAT = 42,
    R16_SNORM = 43,
    R16_UNORM = 44,
    R16_SINT = 45,
    R16_UINT = 46,
    R8_UNORM = 47,
    R8_SNORM = 48,
    R8_UINT = 49,
    R8_SINT = 50,
}

pub fn map_topology(raw: u8) -> BackendTopology {
    match raw {
        0 => BackendTopology::PointList,
        1 => BackendTopology::LineList,
        3 => BackendTopology::LineStrip,
        4 => BackendTopology::TriangleList,
        5 => BackendTopology::TriangleStrip,
        6 => BackendTopology::TriangleFan,
        _ => BackendTopology::Unsupported,
    }
}

/// Byte width used by both vertex-range validation and Vulkan vertex input.
/// Preserve recognized raw widths even when no current backend format mapping
/// exists for that Maxwell component-format value.
pub fn component_byte_width(raw: u8) -> u8 {
    match raw {
        0x01 => 16,
        0x02 => 12,
        0x03 | 0x04 => 8,
        0x05 => 6,
        0x2f | 0x0a | 0x33 | 0x30 | 0x31 | 0x0f | 0x12 => 4,
        0x13 => 3,
        0x32 | 0x18 | 0x1b => 2,
        0x1d | 0x34 => 1,
        _ => 0,
    }
}

pub fn map_vertex_format(raw: u8, numeric: u8, swap_red_blue: bool) -> BackendVertexFormat {
    if swap_red_blue {
        return BackendVertexFormat::Unsupported;
    }
    use BackendVertexFormat as F;
    match (raw, numeric) {
        (0x01, 3) => F::R32G32B32A32_SINT,
        (0x01, 4) => F::R32G32B32A32_UINT,
        (0x01, 7) => F::R32G32B32A32_SFLOAT,
        (0x02, 3) => F::R32G32B32_SINT,
        (0x02, 4) => F::R32G32B32_UINT,
        (0x02, 7) => F::R32G32B32_SFLOAT,
        (0x03, 1) => F::R16G16B16A16_SNORM,
        (0x03, 2) => F::R16G16B16A16_UNORM,
        (0x03, 3) => F::R16G16B16A16_SINT,
        (0x03, 4) => F::R16G16B16A16_UINT,
        (0x03, 5) => F::R16G16B16A16_USCALED,
        (0x03, 6) => F::R16G16B16A16_SSCALED,
        (0x03, 7) => F::R16G16B16A16_SFLOAT,
        (0x04, 3) => F::R32G32_SINT,
        (0x04, 4) => F::R32G32_UINT,
        (0x04, 7) => F::R32G32_SFLOAT,
        (0x05, 1) => F::R16G16B16_SNORM,
        (0x05, 2) => F::R16G16B16_UNORM,
        (0x05, 3) => F::R16G16B16_SINT,
        (0x05, 4) => F::R16G16B16_UINT,
        (0x05, 7) => F::R16G16B16_SFLOAT,
        (0x0a, 1) => F::R8G8B8A8_SNORM,
        (0x0a, 2) => F::R8G8B8A8_UNORM,
        (0x0a, 3) => F::R8G8B8A8_SINT,
        (0x0a, 4) => F::R8G8B8A8_UINT,
        (0x0f, 1) => F::R16G16_SNORM,
        (0x0f, 2) => F::R16G16_UNORM,
        (0x0f, 3) => F::R16G16_SINT,
        (0x0f, 4) => F::R16G16_UINT,
        (0x0f, 7) => F::R16G16_SFLOAT,
        (0x12, 3) => F::R32_SINT,
        (0x12, 4) => F::R32_UINT,
        (0x12, 7) => F::R32_SFLOAT,
        (0x13, 1) => F::R8G8B8_SNORM,
        (0x13, 2) => F::R8G8B8_UNORM,
        (0x13, 3) => F::R8G8B8_SINT,
        (0x13, 4) => F::R8G8B8_UINT,
        (0x18, 1) => F::R8G8_SNORM,
        (0x18, 2) => F::R8G8_UNORM,
        (0x18, 3) => F::R8G8_SINT,
        (0x18, 4) => F::R8G8_UINT,
        (0x1b, 1) => F::R16_SNORM,
        (0x1b, 2) => F::R16_UNORM,
        (0x1b, 3) => F::R16_SINT,
        (0x1b, 4) => F::R16_UINT,
        (0x1b, 7) => F::R16_SFLOAT,
        (0x1d, 1) => F::R8_SNORM,
        (0x1d, 2) => F::R8_UNORM,
        (0x1d, 3) => F::R8_SINT,
        (0x1d, 4) => F::R8_UINT,
        _ => F::Unsupported,
    }
}

#[no_mangle]
pub extern "C" fn peanuts_maxwell_map_topology(raw: u8) -> u32 {
    map_topology(raw) as u32
}

#[no_mangle]
pub extern "C" fn peanuts_maxwell_component_byte_width(raw: u8) -> u8 {
    component_byte_width(raw)
}

#[no_mangle]
pub extern "C" fn peanuts_maxwell_map_vertex_format(
    raw: u8,
    numeric: u8,
    swap_red_blue: u8,
) -> u8 {
    map_vertex_format(raw, numeric, swap_red_blue != 0) as u8
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<BackendTopology>() == 4
        && core::mem::size_of::<BackendVertexFormat>() == 1
        && map_topology(0) as u32 == 0
        && map_topology(6) as u32 == 5
        && map_topology(2) as u32 == u32::MAX
        && map_vertex_format(0x01, 7, false) as u8 == 1
        && map_vertex_format(0x1d, 4, false) as u8 == 50
        && map_vertex_format(0x01, 7, true) as u8 == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topology_mapping_preserves_supported_primitive_values() {
        for (raw, expected) in [
            (0, 0), (1, 1), (3, 2), (4, 3), (5, 4), (6, 5),
            (2, u32::MAX), (7, u32::MAX), (0xff, u32::MAX),
        ] {
            assert_eq!(map_topology(raw) as u32, expected);
        }
    }

    #[test]
    fn component_width_table_matches_existing_draw_validator() {
        for (raw, width) in [
            (0x01, 16), (0x02, 12), (0x03, 8), (0x04, 8), (0x05, 6),
            (0x2f, 4), (0x0a, 4), (0x33, 4), (0x30, 4), (0x31, 4),
            (0x0f, 4), (0x12, 4), (0x13, 3), (0x32, 2), (0x18, 2),
            (0x1b, 2), (0x1d, 1), (0x34, 1), (0xff, 0),
        ] {
            assert_eq!(component_byte_width(raw), width, "raw format {raw:#04x}");
        }
    }

    #[test]
    fn vertex_format_mapping_matches_renderer_enum_values() {
        use BackendVertexFormat as F;
        let cases = [
            (0x01, 3, F::R32G32B32A32_SINT),
            (0x01, 4, F::R32G32B32A32_UINT),
            (0x01, 7, F::R32G32B32A32_SFLOAT),
            (0x02, 3, F::R32G32B32_SINT),
            (0x02, 4, F::R32G32B32_UINT),
            (0x02, 7, F::R32G32B32_SFLOAT),
            (0x03, 1, F::R16G16B16A16_SNORM),
            (0x03, 2, F::R16G16B16A16_UNORM),
            (0x03, 3, F::R16G16B16A16_SINT),
            (0x03, 4, F::R16G16B16A16_UINT),
            (0x03, 5, F::R16G16B16A16_USCALED),
            (0x03, 6, F::R16G16B16A16_SSCALED),
            (0x03, 7, F::R16G16B16A16_SFLOAT),
            (0x04, 3, F::R32G32_SINT),
            (0x04, 4, F::R32G32_UINT),
            (0x04, 7, F::R32G32_SFLOAT),
            (0x05, 1, F::R16G16B16_SNORM),
            (0x05, 2, F::R16G16B16_UNORM),
            (0x05, 3, F::R16G16B16_SINT),
            (0x05, 4, F::R16G16B16_UINT),
            (0x05, 7, F::R16G16B16_SFLOAT),
            (0x0a, 1, F::R8G8B8A8_SNORM),
            (0x0a, 2, F::R8G8B8A8_UNORM),
            (0x0a, 3, F::R8G8B8A8_SINT),
            (0x0a, 4, F::R8G8B8A8_UINT),
            (0x0f, 1, F::R16G16_SNORM),
            (0x0f, 2, F::R16G16_UNORM),
            (0x0f, 3, F::R16G16_SINT),
            (0x0f, 4, F::R16G16_UINT),
            (0x0f, 7, F::R16G16_SFLOAT),
            (0x12, 3, F::R32_SINT),
            (0x12, 4, F::R32_UINT),
            (0x12, 7, F::R32_SFLOAT),
            (0x13, 1, F::R8G8B8_SNORM),
            (0x13, 2, F::R8G8B8_UNORM),
            (0x13, 3, F::R8G8B8_SINT),
            (0x13, 4, F::R8G8B8_UINT),
            (0x18, 1, F::R8G8_SNORM),
            (0x18, 2, F::R8G8_UNORM),
            (0x18, 3, F::R8G8_SINT),
            (0x18, 4, F::R8G8_UINT),
            (0x1b, 1, F::R16_SNORM),
            (0x1b, 2, F::R16_UNORM),
            (0x1b, 3, F::R16_SINT),
            (0x1b, 4, F::R16_UINT),
            (0x1b, 7, F::R16_SFLOAT),
            (0x1d, 1, F::R8_SNORM),
            (0x1d, 2, F::R8_UNORM),
            (0x1d, 3, F::R8_SINT),
            (0x1d, 4, F::R8_UINT),
        ];
        for (raw, numeric, expected) in cases {
            assert_eq!(
                map_vertex_format(raw, numeric, false) as u8,
                expected as u8,
                "raw={raw:#04x}, numeric={numeric}"
            );
        }
    }

    #[test]
    fn unsupported_numeric_and_swizzle_formats_fail_closed() {
        for raw in [0x01, 0x03, 0x0a, 0x1d, 0xff] {
            assert_eq!(map_vertex_format(raw, 0, false), BackendVertexFormat::Unsupported);
            assert_eq!(map_vertex_format(raw, 7, true), BackendVertexFormat::Unsupported);
        }
    }

    #[test]
    fn c_abi_exports_match_host_mapping() {
        assert_eq!(peanuts_maxwell_map_topology(4), 3);
        assert_eq!(peanuts_maxwell_component_byte_width(0x13), 3);
        assert_eq!(peanuts_maxwell_map_vertex_format(0x0a, 2, 0), 22);
        assert_eq!(peanuts_maxwell_map_vertex_format(0x0a, 2, 1), 0);
        assert!(abi_self_check());
    }
}
