//! Rust-owned Maxwell B197 register-bank state.
//!
//! This module owns raw per-subchannel register storage and method decoding.
//! Draw validation, render-snapshot orchestration and Vulkan work remain at
//! their existing boundaries for this incremental migration.

pub const MAXWELL_B197_CLASS_ID: u16 = 0xb197;
pub const APPLY_UNHANDLED: i32 = 0;
pub const APPLY_RECOGNIZED: i32 = 1;
pub const APPLY_CLASS_BINDING: i32 = 2;
pub const APPLY_INVALID_POINTER: i32 = -1;
pub const APPLY_INVALID_METHOD_WRITE: i32 = -2;
pub const APPLY_INVALID_INDEX_ELEMENT_SIZE: i32 = -3;
pub const APPLY_INVALID_VERTEX_BEGIN_PRIMITIVE: i32 = -4;

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IndexElementSize { UInt8 = 0, UInt16 = 1, UInt32 = 2 }
impl Default for IndexElementSize { fn default() -> Self { Self::UInt8 } }

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[allow(non_snake_case)]
pub struct IndexBufferState {
    pub address: u64, pub limitAddress: u64, pub elementSize: IndexElementSize,
    pub addressValid: bool, pub limitValid: bool, pub sizeValid: bool,
    pub addressUpperValid: bool, pub addressLowerValid: bool,
    pub limitUpperValid: bool, pub limitLowerValid: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[allow(non_snake_case)]
pub struct VertexStreamState {
    pub address: u64, pub limitAddress: u64, pub stride: u32, pub divisor: u32,
    pub enabled: bool, pub formatValid: bool, pub addressValid: bool,
    pub limitValid: bool, pub divisorValid: bool, pub perInstance: bool,
    pub perInstanceValid: bool, pub addressUpperValid: bool, pub addressLowerValid: bool,
    pub limitUpperValid: bool, pub limitLowerValid: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[allow(non_snake_case)]
pub struct VertexAttributeState {
    pub bufferId: u8, pub componentFormat: u8, pub numericType: u8,
    pub offset: u16, pub active: bool, pub swapRedBlue: bool, pub valid: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[allow(non_snake_case)]
pub struct DrawVertexInputSnapshot {
    pub vertexStreams: [VertexStreamState; 16],
    pub vertexAttributes: [VertexAttributeState; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[allow(non_snake_case)]
pub struct MaxwellBSubchannelState {
    pub objectClass: u16,
    pub index: IndexBufferState,
    pub vertexArrays: [VertexStreamState; 16],
    pub attributes: [VertexAttributeState; 32],
    pub drawArraysFirst: u32,
    pub drawElementsFirst: u32,
    pub vertexBeginValue: u32,
    pub drawArraysFirstValid: bool,
    pub drawElementsFirstValid: bool,
    pub vertexBeginValid: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellBStateCore { pub subchannels: [MaxwellBSubchannelState; 8] }

const K_SET_OBJECT: u16 = 0x0000;
const K_VERTEX_ATTRIBUTES: u16 = 0x1160;
const K_VERTEX_END_GL: u16 = 0x1614;
const K_VERTEX_BEGIN_GL: u16 = 0x1618;
const K_DRAW_ARRAYS_FIRST: u16 = 0x0d74;
const K_DRAW_ARRAYS_COUNT: u16 = 0x0d78;
const K_INDEX_ARRAY_START: u16 = 0x17c8;
const K_INDEX_ARRAY_LIMIT: u16 = 0x17d0;
const K_INDEX_ARRAY_FORMAT: u16 = 0x17d8;
const K_DRAW_ELEMENTS_FIRST: u16 = 0x17dc;
const K_DRAW_ELEMENTS_COUNT: u16 = 0x17e0;
const K_VERTEX_ARRAY: u16 = 0x1c00;
const K_VERTEX_ARRAY_PER_INSTANCE: u16 = 0x1880;
const K_VERTEX_ARRAY_LIMIT: u16 = 0x1f00;

pub(crate) fn apply_one(state: &mut MaxwellBStateCore, subchannel: u8, method: u16, value: u32) -> i32 {
    if subchannel >= 8 || method > 0x7ffc || method & 3 != 0 {
        return APPLY_INVALID_METHOD_WRITE;
    }
    let s = &mut state.subchannels[usize::from(subchannel)];
    if method == K_SET_OBJECT {
        s.objectClass = (value & 0xffff) as u16;
        return APPLY_CLASS_BINDING;
    }
    if s.objectClass != MAXWELL_B197_CLASS_ID { return APPLY_UNHANDLED; }

    if (K_VERTEX_ATTRIBUTES..K_VERTEX_ATTRIBUTES + 32 * 4).contains(&method) {
        let i = usize::from((method - K_VERTEX_ATTRIBUTES) / 4);
        let a = &mut s.attributes[i];
        a.bufferId = (value & 0x1f) as u8;
        a.active = ((value >> 6) & 1) == 0;
        a.offset = ((value >> 7) & 0x3fff) as u16;
        a.componentFormat = ((value >> 21) & 0x3f) as u8;
        a.numericType = ((value >> 27) & 0x7) as u8;
        a.swapRedBlue = (value >> 31) != 0;
        a.valid = true;
        return APPLY_RECOGNIZED;
    }

    if (K_VERTEX_ARRAY..K_VERTEX_ARRAY + 16 * 16).contains(&method) {
        let relative = method - K_VERTEX_ARRAY;
        let i = usize::from(relative / 16);
        let slot = relative % 16;
        let v = &mut s.vertexArrays[i];
        match slot {
            0 => { v.stride = value & 0xfff; v.enabled = ((value >> 12) & 1) != 0; v.formatValid = true; }
            4 => {
                v.address = (v.address & 0xffff_ffff) | (u64::from(value) << 32);
                v.addressUpperValid = true; v.addressValid = v.addressUpperValid && v.addressLowerValid;
            }
            8 => {
                v.address = (v.address & 0xffff_ffff_0000_0000) | u64::from(value);
                v.addressLowerValid = true; v.addressValid = v.addressUpperValid && v.addressLowerValid;
            }
            12 => { v.divisor = value; v.divisorValid = true; }
            _ => return APPLY_UNHANDLED,
        }
        return APPLY_RECOGNIZED;
    }

    if (K_VERTEX_ARRAY_PER_INSTANCE..K_VERTEX_ARRAY_PER_INSTANCE + 16 * 4).contains(&method) {
        let i = usize::from((method - K_VERTEX_ARRAY_PER_INSTANCE) / 4);
        let v = &mut s.vertexArrays[i];
        v.perInstance = (value & 1) != 0; v.perInstanceValid = true;
        return APPLY_RECOGNIZED;
    }

    if (K_VERTEX_ARRAY_LIMIT..K_VERTEX_ARRAY_LIMIT + 16 * 8).contains(&method) {
        let relative = method - K_VERTEX_ARRAY_LIMIT;
        let i = usize::from(relative / 8);
        let slot = relative % 8;
        let v = &mut s.vertexArrays[i];
        match slot {
            0 => {
                v.limitAddress = (v.limitAddress & 0xffff_ffff) | (u64::from(value) << 32);
                v.limitUpperValid = true; v.limitValid = v.limitUpperValid && v.limitLowerValid;
            }
            4 => {
                v.limitAddress = (v.limitAddress & 0xffff_ffff_0000_0000) | u64::from(value);
                v.limitLowerValid = true; v.limitValid = v.limitUpperValid && v.limitLowerValid;
            }
            _ => return APPLY_UNHANDLED,
        }
        return APPLY_RECOGNIZED;
    }

    let ib = &mut s.index;
    match method {
        K_INDEX_ARRAY_START => {
            ib.address = (ib.address & 0xffff_ffff) | (u64::from(value & 0xff) << 32);
            ib.addressUpperValid = true; ib.addressValid = ib.addressUpperValid && ib.addressLowerValid;
            APPLY_RECOGNIZED
        }
        x if x == K_INDEX_ARRAY_START + 4 => {
            ib.address = (ib.address & 0xffff_ffff_0000_0000) | u64::from(value);
            ib.addressLowerValid = true; ib.addressValid = ib.addressUpperValid && ib.addressLowerValid;
            APPLY_RECOGNIZED
        }
        K_INDEX_ARRAY_LIMIT => {
            ib.limitAddress = (ib.limitAddress & 0xffff_ffff) | (u64::from(value & 0xff) << 32);
            ib.limitUpperValid = true; ib.limitValid = ib.limitUpperValid && ib.limitLowerValid;
            APPLY_RECOGNIZED
        }
        x if x == K_INDEX_ARRAY_LIMIT + 4 => {
            ib.limitAddress = (ib.limitAddress & 0xffff_ffff_0000_0000) | u64::from(value);
            ib.limitLowerValid = true; ib.limitValid = ib.limitUpperValid && ib.limitLowerValid;
            APPLY_RECOGNIZED
        }
        K_INDEX_ARRAY_FORMAT => {
            ib.elementSize = match value {
                0 => IndexElementSize::UInt8, 1 => IndexElementSize::UInt16,
                2 => IndexElementSize::UInt32, _ => return APPLY_INVALID_INDEX_ELEMENT_SIZE,
            };
            ib.sizeValid = true; APPLY_RECOGNIZED
        }
        K_VERTEX_BEGIN_GL => {
            if value & 0xffff > 14 { return APPLY_INVALID_VERTEX_BEGIN_PRIMITIVE; }
            s.vertexBeginValue = value; s.vertexBeginValid = true; APPLY_RECOGNIZED
        }
        K_VERTEX_END_GL | K_DRAW_ARRAYS_FIRST | K_DRAW_ELEMENTS_FIRST
        | K_DRAW_ARRAYS_COUNT | K_DRAW_ELEMENTS_COUNT => {
            match method {
                K_DRAW_ARRAYS_FIRST => { s.drawArraysFirst = value; s.drawArraysFirstValid = true; }
                K_DRAW_ELEMENTS_FIRST => { s.drawElementsFirst = value; s.drawElementsFirstValid = true; }
                _ => {}
            }
            APPLY_RECOGNIZED
        }
        _ => APPLY_UNHANDLED,
    }
}

/// # Safety
/// state must be non-null, aligned and writable for one MaxwellBStateCore.
#[no_mangle]
pub unsafe extern "C" fn peanuts_maxwell_b_state_apply_register_write(
    state: *mut MaxwellBStateCore, subchannel: u8, method: u16, value: u32,
) -> i32 {
    if state.is_null() { return APPLY_INVALID_POINTER; }
    apply_one(unsafe { &mut *state }, subchannel, method, value)
}

/// # Safety
/// state must be non-null, aligned and writable for one MaxwellBStateCore.
#[no_mangle]
pub unsafe extern "C" fn peanuts_maxwell_b_state_clear(state: *mut MaxwellBStateCore) -> i32 {
    if state.is_null() { return APPLY_INVALID_POINTER; }
    unsafe { *state = MaxwellBStateCore::default(); }
    0
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<IndexBufferState>() == 24
        && core::mem::size_of::<VertexStreamState>() == 40
        && core::mem::size_of::<VertexAttributeState>() == 10
        && core::mem::size_of::<DrawVertexInputSnapshot>() == 960
        && core::mem::size_of::<MaxwellBSubchannelState>() == 1008
        && core::mem::size_of::<MaxwellBStateCore>() == 8064
        && core::mem::offset_of!(MaxwellBSubchannelState, index) == 8
        && core::mem::offset_of!(MaxwellBSubchannelState, vertexArrays) == 32
        && core::mem::offset_of!(MaxwellBSubchannelState, attributes) == 672
        && core::mem::offset_of!(MaxwellBSubchannelState, drawArraysFirst) == 992
}

#[cfg(test)]
mod tests {
    use super::*;
    fn apply(s: &mut MaxwellBStateCore, m: u16, v: u32) -> i32 { apply_one(s, 0, m, v) }

    #[test]
    fn attribute_fields_keep_existing_bit_layout() {
        let mut s = MaxwellBStateCore::default();
        assert_eq!(apply(&mut s, 0, 0xb197), APPLY_CLASS_BINDING);
        assert_eq!(apply(&mut s, 0x1168, 2 | (12 << 7) | (1 << 21) | (7 << 27)), APPLY_RECOGNIZED);
        let a = s.subchannels[0].attributes[2];
        assert_eq!((a.bufferId, a.offset, a.componentFormat, a.numericType), (2, 12, 1, 7));
        assert!(a.active && a.valid && !a.swapRedBlue);
    }

    #[test]
    fn vertex_stream_banks_preserve_address_halves_and_validity() {
        let mut s = MaxwellBStateCore::default(); apply(&mut s, 0, 0xb197);
        for (m,v) in [(0x1c20,0x1010),(0x1c24,0x12),(0x1c28,0x0345_6789),(0x1c2c,1)] {
            assert_eq!(apply(&mut s,m,v), APPLY_RECOGNIZED);
        }
        let v = s.subchannels[0].vertexArrays[2];
        assert_eq!(v.stride,16); assert_eq!(v.address,0x1203_456789);
        assert!(v.enabled && v.formatValid && v.addressValid && v.divisorValid);
        assert_eq!(v.divisor,1);
    }

    #[test]
    fn per_instance_and_limit_banks_share_the_same_stream_slots() {
        let mut s = MaxwellBStateCore::default(); apply(&mut s,0,0xb197);
        for (m,v) in [(0x1cf0,0x1020),(0x1cf4,0x1000),(0x1cf8,0x2000),(0x1cfc,4),
                      (0x18bc,1),(0x1f78,0x1000),(0x1f7c,0x2fff)] {
            assert_eq!(apply(&mut s,m,v),APPLY_RECOGNIZED);
        }
        let v=s.subchannels[0].vertexArrays[15];
        assert!(v.enabled && v.perInstance && v.perInstanceValid && v.limitValid);
        assert_eq!(v.address,0x1000_0000_2000); assert_eq!(v.limitAddress,0x1000_0000_2fff);
        assert_eq!(v.divisor,4);
    }

    #[test]
    fn index_registers_preserve_halves_and_reject_unknown_formats() {
        let mut s=MaxwellBStateCore::default(); apply(&mut s,0,0xb197);
        for (m,v) in [(0x17c8,0),(0x17cc,0x1000),(0x17d0,0),(0x17d4,0x1020),(0x17d8,1)] {
            assert_eq!(apply(&mut s,m,v),APPLY_RECOGNIZED);
        }
        let ib=s.subchannels[0].index;
        assert!(ib.addressValid && ib.limitValid && ib.sizeValid);
        assert_eq!((ib.address,ib.limitAddress,ib.elementSize),(0x1000,0x1020,IndexElementSize::UInt16));
        assert_eq!(apply(&mut s,0x17d8,3),APPLY_INVALID_INDEX_ELEMENT_SIZE);
    }

    #[test]
    fn draw_prerequisites_and_trigger_methods_are_recognized() {
        let mut s=MaxwellBStateCore::default(); apply(&mut s,0,0xb197);
        for (m,v) in [(0x0d74,7),(0x1618,(1<<26)|4),(0x0d78,12),(0x17dc,2),(0x17e0,6),(0x1614,0)] {
            assert_eq!(apply(&mut s,m,v),APPLY_RECOGNIZED);
        }
        let sub=s.subchannels[0];
        assert!(sub.drawArraysFirstValid && sub.drawElementsFirstValid && sub.vertexBeginValid);
        assert_eq!((sub.drawArraysFirst,sub.drawElementsFirst),(7,2));
        assert_ne!(sub.vertexBeginValue & (1<<26),0);
    }

    #[test]
    fn class_gating_reserved_offsets_and_invalid_writes_are_preserved() {
        let mut s=MaxwellBStateCore::default();
        assert_eq!(apply(&mut s,0x0d74,1),APPLY_UNHANDLED);
        assert_eq!(apply(&mut s,0,0x1234),APPLY_CLASS_BINDING);
        assert_eq!(apply(&mut s,0x0d74,1),APPLY_UNHANDLED);
        assert_eq!(apply(&mut s,0,0xb197),APPLY_CLASS_BINDING);
        for m in [0x1d00,0x18c0,0x1214,0x17e4,0x17e8,0x17ec,0x17f0] {
            assert_eq!(apply(&mut s,m,0x4005_0002),APPLY_UNHANDLED);
        }
        assert_eq!(apply_one(&mut s,8,0,0xb197),APPLY_INVALID_METHOD_WRITE);
        assert_eq!(apply(&mut s,0x8000,1),APPLY_INVALID_METHOD_WRITE);
        assert_eq!(apply(&mut s,3,1),APPLY_INVALID_METHOD_WRITE);
        assert_eq!(apply(&mut s,0x1618,15),APPLY_INVALID_VERTEX_BEGIN_PRIMITIVE);
        assert!(!s.subchannels[0].vertexBeginValid);
    }

    #[test]
    fn subchannels_are_independent() {
        let mut s=MaxwellBStateCore::default();
        assert_eq!(apply_one(&mut s,0,0,0xb197),APPLY_CLASS_BINDING);
        assert_eq!(apply_one(&mut s,1,0,0xb197),APPLY_CLASS_BINDING);
        apply_one(&mut s,0,0x0d74,123); apply_one(&mut s,1,0x0d74,456);
        assert_eq!((s.subchannels[0].drawArraysFirst,s.subchannels[1].drawArraysFirst),(123,456));
    }

    #[test]
    fn ffi_clear_null_and_layout_contract() {
        assert_eq!(unsafe { peanuts_maxwell_b_state_apply_register_write(core::ptr::null_mut(),0,0,0) },APPLY_INVALID_POINTER);
        assert_eq!(unsafe { peanuts_maxwell_b_state_clear(core::ptr::null_mut()) },APPLY_INVALID_POINTER);
        let mut s=MaxwellBStateCore::default(); apply(&mut s,0,0xb197); apply(&mut s,0x0d74,99);
        assert_eq!(unsafe { peanuts_maxwell_b_state_clear(&mut s) },0);
        assert_eq!(s,MaxwellBStateCore::default());
        assert!(abi_self_check());
    }

    #[test]
    fn ffi_register_write_uses_same_state_layout() {
        let mut s=MaxwellBStateCore::default();
        assert_eq!(unsafe { peanuts_maxwell_b_state_apply_register_write(&mut s,2,0,0xb197) },APPLY_CLASS_BINDING);
        assert_eq!(unsafe { peanuts_maxwell_b_state_apply_register_write(&mut s,2,0x1160,0x1234) },APPLY_RECOGNIZED);
        assert_eq!(s.subchannels[2].attributes[0].bufferId,0x14);
    }

    #[test]
    fn storage_layout_matches_cpp_contract() {
        assert_eq!(core::mem::size_of::<IndexBufferState>(),24);
        assert_eq!(core::mem::size_of::<VertexStreamState>(),40);
        assert_eq!(core::mem::size_of::<VertexAttributeState>(),10);
        assert_eq!(core::mem::size_of::<DrawVertexInputSnapshot>(),960);
        assert_eq!(core::mem::size_of::<MaxwellBSubchannelState>(),1008);
        assert_eq!(core::mem::size_of::<MaxwellBStateCore>(),8064);
        assert_eq!(core::mem::offset_of!(MaxwellBSubchannelState,index),8);
        assert_eq!(core::mem::offset_of!(MaxwellBSubchannelState,vertexArrays),32);
        assert_eq!(core::mem::offset_of!(MaxwellBSubchannelState,attributes),672);
        assert_eq!(core::mem::offset_of!(MaxwellBSubchannelState,drawArraysFirst),992);
    }
}
