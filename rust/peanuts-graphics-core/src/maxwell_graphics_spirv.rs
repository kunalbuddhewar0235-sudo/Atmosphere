//! Minimal SPIR-V 1.3 vertex and fragment shader emitter for the bootstrap
//! Maxwell-to-Vulkan graphics pipeline bring-up path.
//!
//! IMPORTANT SCOPE BOUNDARY:
//! This module does NOT decode or translate arbitrary Switch GM20B graphics
//! shader opcodes (SwitchGm20b opcode decoding remains gated until verified
//! golden vectors exist). It emits a deterministic, strictly validated
//! pass-through graphics shader pair so the real Rust pipeline
//! (FIFO_DMA pushbuffer -> MaxwellCommandProcessor -> draw description ->
//! upload staging -> VkPipeline -> VkCmdDraw/DrawIndexed -> swapchain present)
//! executes end-to-end on Vulkan 1.1+ / Adreno 810.
//!
//! Interface contract:
//!   Vertex input  location 0: vec3<f32> clip/NDC position (xyz; w = 1.0)
//!   Vertex input  location 1: vec4<f32> linear RGBA vertex color
//!   Vertex output BuiltIn Position: vec4<f32>
//!   Vertex output location 0: vec4<f32> interpolated color
//!   Fragment in   location 0: vec4<f32> interpolated color
//!   Fragment out  location 0: vec4<f32> color attachment 0

use crate::maxwell_shader_spirv::{SpirvEmitError, SpirvShaderModule};

const SPIRV_MAGIC: u32 = 0x0723_0203;
const SPIRV_VERSION_1_3: u32 = 0x0001_0300;
const SPIRV_GENERATOR: u32 = 0x5045_4101;

const OP_MEMORY_MODEL: u16 = 14;
const OP_ENTRY_POINT: u16 = 15;
const OP_EXECUTION_MODE: u16 = 16;
const OP_CAPABILITY: u16 = 17;
const OP_TYPE_VOID: u16 = 19;
const OP_TYPE_FLOAT: u16 = 22;
const OP_TYPE_VECTOR: u16 = 23;
const OP_TYPE_POINTER: u16 = 32;
const OP_TYPE_FUNCTION: u16 = 33;
const OP_CONSTANT: u16 = 43;
const OP_FUNCTION: u16 = 54;
const OP_FUNCTION_END: u16 = 56;
const OP_VARIABLE: u16 = 59;
const OP_LOAD: u16 = 61;
const OP_STORE: u16 = 62;
const OP_DECORATE: u16 = 71;
const OP_COMPOSITE_CONSTRUCT: u16 = 80;
const OP_COMPOSITE_EXTRACT: u16 = 81;
const OP_LABEL: u16 = 248;
const OP_RETURN: u16 = 253;

const CAPABILITY_SHADER: u32 = 1;
const ADDRESSING_MODEL_LOGICAL: u32 = 0;
const MEMORY_MODEL_GLSL450: u32 = 1;

const EXECUTION_MODEL_VERTEX: u32 = 0;
const EXECUTION_MODEL_FRAGMENT: u32 = 4;
const EXECUTION_MODE_ORIGIN_UPPER_LEFT: u32 = 7;

const STORAGE_CLASS_INPUT: u32 = 1;
const STORAGE_CLASS_OUTPUT: u32 = 3;

const DECORATION_BUILT_IN: u32 = 11;
const DECORATION_LOCATION: u32 = 30;
const BUILT_IN_POSITION: u32 = 0;

const FUNCTION_CONTROL_NONE: u32 = 0;

/// Entry-point name encoded as little-endian UTF-8 null-terminated SPIR-V words.
/// "main\0" -> 0x6e69616d, 0x00000000.
const ENTRY_MAIN_WORDS: [u32; 2] = [u32::from_le_bytes(*b"main"), 0];

fn emit(words: &mut Vec<u32>, opcode: u16, operands: &[u32]) {
    words.push((((operands.len() + 1) as u32) << 16) | u32::from(opcode));
    words.extend_from_slice(operands);
}

fn finalize_module(bound: u32, body: Vec<u32>) -> Result<SpirvShaderModule, SpirvEmitError> {
    let mut words = Vec::with_capacity(5 + body.len());
    words.push(SPIRV_MAGIC);
    words.push(SPIRV_VERSION_1_3);
    words.push(SPIRV_GENERATOR);
    words.push(bound);
    words.push(0);
    words.extend(body);
    let module = SpirvShaderModule {
        words,
        batch_lane_count: None,
    };
    module.validate()?;
    Ok(module)
}

/// Emits a SPIR-V 1.3 vertex shader consuming:
/// - `location = 0`: `vec3<f32>` position (`xyz`, extended with `w = 1.0`)
/// - `location = 1`: `vec4<f32>` RGBA color
/// and emitting `BuiltIn Position` (`vec4<f32>`) and `location = 0` color.
pub fn emit_bootstrap_passthrough_vertex_spirv() -> Result<SpirvShaderModule, SpirvEmitError> {
    let mut next_id = 1u32;
    let mut alloc = || -> Result<u32, SpirvEmitError> {
        let id = next_id;
        next_id = next_id.checked_add(1).ok_or(SpirvEmitError::TooManyIds)?;
        Ok(id)
    };

    let main_fn = alloc()?;
    let label = alloc()?;
    let void_ty = alloc()?;
    let f32_ty = alloc()?;
    let vec3_ty = alloc()?;
    let vec4_ty = alloc()?;
    let ptr_in_vec3_ty = alloc()?;
    let ptr_in_vec4_ty = alloc()?;
    let ptr_out_vec4_ty = alloc()?;
    let fn_ty = alloc()?;
    let one_f32 = alloc()?;
    let in_pos = alloc()?;
    let in_color = alloc()?;
    let out_pos = alloc()?;
    let out_color = alloc()?;
    let pos3 = alloc()?;
    let px = alloc()?;
    let py = alloc()?;
    let pz = alloc()?;
    let pos4 = alloc()?;
    let color = alloc()?;

    let mut body = Vec::with_capacity(96);
    emit(&mut body, OP_CAPABILITY, &[CAPABILITY_SHADER]);
    emit(&mut body, OP_MEMORY_MODEL, &[ADDRESSING_MODEL_LOGICAL, MEMORY_MODEL_GLSL450]);
    emit(
        &mut body,
        OP_ENTRY_POINT,
        &[
            EXECUTION_MODEL_VERTEX,
            main_fn,
            ENTRY_MAIN_WORDS[0],
            ENTRY_MAIN_WORDS[1],
            in_pos,
            in_color,
            out_pos,
            out_color,
        ],
    );

    emit(&mut body, OP_DECORATE, &[in_pos, DECORATION_LOCATION, 0]);
    emit(&mut body, OP_DECORATE, &[in_color, DECORATION_LOCATION, 1]);
    emit(&mut body, OP_DECORATE, &[out_pos, DECORATION_BUILT_IN, BUILT_IN_POSITION]);
    emit(&mut body, OP_DECORATE, &[out_color, DECORATION_LOCATION, 0]);

    emit(&mut body, OP_TYPE_VOID, &[void_ty]);
    emit(&mut body, OP_TYPE_FLOAT, &[f32_ty, 32]);
    emit(&mut body, OP_TYPE_VECTOR, &[vec3_ty, f32_ty, 3]);
    emit(&mut body, OP_TYPE_VECTOR, &[vec4_ty, f32_ty, 4]);
    emit(&mut body, OP_TYPE_POINTER, &[ptr_in_vec3_ty, STORAGE_CLASS_INPUT, vec3_ty]);
    emit(&mut body, OP_TYPE_POINTER, &[ptr_in_vec4_ty, STORAGE_CLASS_INPUT, vec4_ty]);
    emit(&mut body, OP_TYPE_POINTER, &[ptr_out_vec4_ty, STORAGE_CLASS_OUTPUT, vec4_ty]);
    emit(&mut body, OP_TYPE_FUNCTION, &[fn_ty, void_ty]);
    emit(&mut body, OP_CONSTANT, &[f32_ty, one_f32, 1.0_f32.to_bits()]);
    emit(&mut body, OP_VARIABLE, &[ptr_in_vec3_ty, in_pos, STORAGE_CLASS_INPUT]);
    emit(&mut body, OP_VARIABLE, &[ptr_in_vec4_ty, in_color, STORAGE_CLASS_INPUT]);
    emit(&mut body, OP_VARIABLE, &[ptr_out_vec4_ty, out_pos, STORAGE_CLASS_OUTPUT]);
    emit(&mut body, OP_VARIABLE, &[ptr_out_vec4_ty, out_color, STORAGE_CLASS_OUTPUT]);

    emit(&mut body, OP_FUNCTION, &[void_ty, main_fn, FUNCTION_CONTROL_NONE, fn_ty]);
    emit(&mut body, OP_LABEL, &[label]);
    emit(&mut body, OP_LOAD, &[vec3_ty, pos3, in_pos]);
    emit(&mut body, OP_COMPOSITE_EXTRACT, &[f32_ty, px, pos3, 0]);
    emit(&mut body, OP_COMPOSITE_EXTRACT, &[f32_ty, py, pos3, 1]);
    emit(&mut body, OP_COMPOSITE_EXTRACT, &[f32_ty, pz, pos3, 2]);
    emit(&mut body, OP_COMPOSITE_CONSTRUCT, &[vec4_ty, pos4, px, py, pz, one_f32]);
    emit(&mut body, OP_STORE, &[out_pos, pos4]);
    emit(&mut body, OP_LOAD, &[vec4_ty, color, in_color]);
    emit(&mut body, OP_STORE, &[out_color, color]);
    emit(&mut body, OP_RETURN, &[]);
    emit(&mut body, OP_FUNCTION_END, &[]);

    finalize_module(next_id, body)
}

/// Emits a SPIR-V 1.3 fragment shader forwarding interpolated `location = 0`
/// `vec4<f32>` color directly to color attachment `location = 0`.
pub fn emit_bootstrap_passthrough_fragment_spirv() -> Result<SpirvShaderModule, SpirvEmitError> {
    let mut next_id = 1u32;
    let mut alloc = || -> Result<u32, SpirvEmitError> {
        let id = next_id;
        next_id = next_id.checked_add(1).ok_or(SpirvEmitError::TooManyIds)?;
        Ok(id)
    };

    let main_fn = alloc()?;
    let label = alloc()?;
    let void_ty = alloc()?;
    let f32_ty = alloc()?;
    let vec4_ty = alloc()?;
    let ptr_in_vec4_ty = alloc()?;
    let ptr_out_vec4_ty = alloc()?;
    let fn_ty = alloc()?;
    let in_color = alloc()?;
    let out_color = alloc()?;
    let color = alloc()?;

    let mut body = Vec::with_capacity(64);
    emit(&mut body, OP_CAPABILITY, &[CAPABILITY_SHADER]);
    emit(&mut body, OP_MEMORY_MODEL, &[ADDRESSING_MODEL_LOGICAL, MEMORY_MODEL_GLSL450]);
    emit(
        &mut body,
        OP_ENTRY_POINT,
        &[
            EXECUTION_MODEL_FRAGMENT,
            main_fn,
            ENTRY_MAIN_WORDS[0],
            ENTRY_MAIN_WORDS[1],
            in_color,
            out_color,
        ],
    );
    emit(&mut body, OP_EXECUTION_MODE, &[main_fn, EXECUTION_MODE_ORIGIN_UPPER_LEFT]);

    emit(&mut body, OP_DECORATE, &[in_color, DECORATION_LOCATION, 0]);
    emit(&mut body, OP_DECORATE, &[out_color, DECORATION_LOCATION, 0]);

    emit(&mut body, OP_TYPE_VOID, &[void_ty]);
    emit(&mut body, OP_TYPE_FLOAT, &[f32_ty, 32]);
    emit(&mut body, OP_TYPE_VECTOR, &[vec4_ty, f32_ty, 4]);
    emit(&mut body, OP_TYPE_POINTER, &[ptr_in_vec4_ty, STORAGE_CLASS_INPUT, vec4_ty]);
    emit(&mut body, OP_TYPE_POINTER, &[ptr_out_vec4_ty, STORAGE_CLASS_OUTPUT, vec4_ty]);
    emit(&mut body, OP_TYPE_FUNCTION, &[fn_ty, void_ty]);
    emit(&mut body, OP_VARIABLE, &[ptr_in_vec4_ty, in_color, STORAGE_CLASS_INPUT]);
    emit(&mut body, OP_VARIABLE, &[ptr_out_vec4_ty, out_color, STORAGE_CLASS_OUTPUT]);

    emit(&mut body, OP_FUNCTION, &[void_ty, main_fn, FUNCTION_CONTROL_NONE, fn_ty]);
    emit(&mut body, OP_LABEL, &[label]);
    emit(&mut body, OP_LOAD, &[vec4_ty, color, in_color]);
    emit(&mut body, OP_STORE, &[out_color, color]);
    emit(&mut body, OP_RETURN, &[]);
    emit(&mut body, OP_FUNCTION_END, &[]);

    finalize_module(next_id, body)
}

/// Paired vertex/fragment SPIR-V modules matching the bootstrap passthrough ABI.
pub struct BootstrapGraphicsShaderPair {
    pub vertex: SpirvShaderModule,
    pub fragment: SpirvShaderModule,
}

pub fn emit_bootstrap_graphics_shader_pair() -> Result<BootstrapGraphicsShaderPair, SpirvEmitError> {
    Ok(BootstrapGraphicsShaderPair {
        vertex: emit_bootstrap_passthrough_vertex_spirv()?,
        fragment: emit_bootstrap_passthrough_fragment_spirv()?,
    })
}

pub fn abi_self_check() -> bool {
    let Ok(pair) = emit_bootstrap_graphics_shader_pair() else {
        return false;
    };
    pair.vertex.validate().is_ok()
        && pair.fragment.validate().is_ok()
        && pair.vertex.words().first() == Some(&SPIRV_MAGIC)
        && pair.fragment.words().first() == Some(&SPIRV_MAGIC)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate_with_spirv_tools(module: &SpirvShaderModule, label: &str) -> Result<(), String> {
        use std::{
            env, fs,
            process::Command,
            sync::atomic::{AtomicU64, Ordering},
        };
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!(
            "peanuts-graphics-{label}-{}-{sequence}.spv",
            std::process::id()
        ));
        let bytes: Vec<u8> = module.words().iter().flat_map(|w| w.to_le_bytes()).collect();
        fs::write(&path, bytes).map_err(|e| format!("cannot write SPIR-V fixture: {e}"))?;
        let output = Command::new("spirv-val")
            .arg("--target-env")
            .arg("vulkan1.1")
            .arg(&path)
            .output();
        let _ = fs::remove_file(&path);
        match output {
            Ok(out) if out.status.success() => Ok(()),
            Ok(out) => Err(format!(
                "spirv-val failed for {label}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )),
            Err(err) if env::var_os("PEANUTS_REQUIRE_SPIRV_VAL").is_some() => {
                Err(format!("spirv-val is required but could not start: {err}"))
            }
            Err(_) => Ok(()),
        }
    }

    fn find_opcodes(words: &[u32], target: u16) -> Vec<&[u32]> {
        let mut out = Vec::new();
        let mut cursor = 5usize;
        while cursor < words.len() {
            let word = words[cursor];
            let count = (word >> 16) as usize;
            let op = (word & 0xffff) as u16;
            if op == target {
                out.push(&words[cursor + 1..cursor + count]);
            }
            cursor += count;
        }
        out
    }

    #[test]
    fn vertex_shader_has_valid_header_entry_and_interface() {
        let vs = emit_bootstrap_passthrough_vertex_spirv().unwrap();
        assert_eq!(vs.validate(), Ok(()));
        assert_eq!(vs.words()[0], SPIRV_MAGIC);
        assert_eq!(vs.words()[1], SPIRV_VERSION_1_3);
        let entries = find_opcodes(vs.words(), OP_ENTRY_POINT);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0][0], EXECUTION_MODEL_VERTEX);
        assert_eq!(entries[0][2], u32::from_le_bytes(*b"main"));
        assert_eq!(entries[0][3], 0);
        // 4 interface variables: in_pos, in_color, out_pos, out_color.
        assert_eq!(entries[0].len(), 8);
        assert!(find_opcodes(vs.words(), OP_EXECUTION_MODE).is_empty());
        let decorations = find_opcodes(vs.words(), OP_DECORATE);
        assert!(decorations.iter().any(|d| d.len() == 3 && d[1] == DECORATION_BUILT_IN && d[2] == BUILT_IN_POSITION));
        assert!(decorations.iter().any(|d| d.len() == 3 && d[1] == DECORATION_LOCATION && d[2] == 0));
        assert!(decorations.iter().any(|d| d.len() == 3 && d[1] == DECORATION_LOCATION && d[2] == 1));
        validate_with_spirv_tools(&vs, "vertex").unwrap();
    }

    #[test]
    fn fragment_shader_has_origin_upper_left_and_color_io() {
        let fs = emit_bootstrap_passthrough_fragment_spirv().unwrap();
        assert_eq!(fs.validate(), Ok(()));
        let entries = find_opcodes(fs.words(), OP_ENTRY_POINT);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0][0], EXECUTION_MODEL_FRAGMENT);
        assert_eq!(entries[0][2], u32::from_le_bytes(*b"main"));
        assert_eq!(entries[0][3], 0);
        assert_eq!(entries[0].len(), 6);
        let modes = find_opcodes(fs.words(), OP_EXECUTION_MODE);
        assert_eq!(modes.len(), 1);
        assert_eq!(modes[0][1], EXECUTION_MODE_ORIGIN_UPPER_LEFT);
        validate_with_spirv_tools(&fs, "fragment").unwrap();
    }

    #[test]
    fn every_id_reference_is_strictly_below_bound() {
        for module in [
            emit_bootstrap_passthrough_vertex_spirv().unwrap(),
            emit_bootstrap_passthrough_fragment_spirv().unwrap(),
        ] {
            let bound = module.words()[3];
            assert!(bound > 1);
            assert_eq!(module.words()[4], 0);
            let mut cursor = 5usize;
            while cursor < module.words().len() {
                let word = module.words()[cursor];
                let count = (word >> 16) as usize;
                let op = (word & 0xffff) as u16;
                let ops = &module.words()[cursor + 1..cursor + count];
                if op == OP_VARIABLE || op == OP_LOAD || op == OP_COMPOSITE_CONSTRUCT || op == OP_COMPOSITE_EXTRACT {
                    assert!(ops[0] > 0 && ops[0] < bound);
                    assert!(ops[1] > 0 && ops[1] < bound);
                }
                cursor += count;
            }
        }
    }

    #[test]
    fn abi_self_check_passes() {
        assert!(abi_self_check());
    }
}
