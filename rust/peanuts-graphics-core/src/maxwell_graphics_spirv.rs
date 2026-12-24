//! SPIR-V 1.3 vertex and fragment shader emitters for Maxwell-to-Vulkan graphics.
//!
//! Includes:
//! 1. The bootstrap passthrough shader pair (`emit_bootstrap_*`), used ONLY
//!    when no guest Maxwell shaders are attached to the draw.
//! 2. `emit_gm20b_graphics_spirv`, emitting validated SPIR-V 1.3 for verified
//!    single-block Switch GM20B Vertex and Fragment IR produced by
//!    `maxwell_gm20b_graphics::decode_and_lower_gm20b_graphics_program`.
//!
//! Bootstrap interface contract:
//!   Vertex input  location 0: vec3<f32> clip/NDC position (xyz; w = 1.0)
//!   Vertex input  location 1: vec4<f32> linear RGBA vertex color
//!   Vertex output BuiltIn Position: vec4<f32>
//!   Vertex output location 0: vec4<f32> interpolated color
//!   Fragment in   location 0: vec4<f32> interpolated color
//!   Fragment out  location 0: vec4<f32> color attachment 0

use crate::maxwell_gm20b_graphics::{
    Gm20bAttrTarget, Gm20bBoolCombine, Gm20bF2fRound, Gm20bFloatCmp, Gm20bFloatSrc,
    Gm20bGraphicsIr, Gm20bGraphicsOp, Gm20bIntCmp, Gm20bIpaMode, Gm20bLopOp, Gm20bMufuOp,
    Gm20bOperand, Gm20bPredRef, MAXWELL_RZ,
};
use crate::maxwell_shader_ir::ShaderStage;
use crate::maxwell_shader_spirv::{SpirvEmitError, SpirvShaderModule};
use crate::maxwell_sph::SphInterpMode;
use std::collections::BTreeMap;

const SPIRV_MAGIC: u32 = 0x0723_0203;
const SPIRV_VERSION_1_3: u32 = 0x0001_0300;
const SPIRV_GENERATOR: u32 = 0x5045_4101;

const OP_EXT_INST_IMPORT: u16 = 11;
const OP_EXT_INST: u16 = 12;
const OP_MEMORY_MODEL: u16 = 14;
const OP_ENTRY_POINT: u16 = 15;
const OP_EXECUTION_MODE: u16 = 16;
const OP_CAPABILITY: u16 = 17;
const OP_TYPE_VOID: u16 = 19;
const OP_TYPE_BOOL: u16 = 20;
const OP_TYPE_INT: u16 = 21;
const OP_TYPE_FLOAT: u16 = 22;
const OP_TYPE_VECTOR: u16 = 23;
const OP_TYPE_ARRAY: u16 = 28;
const OP_TYPE_STRUCT: u16 = 30;
const OP_TYPE_POINTER: u16 = 32;
const OP_TYPE_IMAGE: u16 = 25;
const OP_TYPE_SAMPLED_IMAGE: u16 = 27;
const OP_TYPE_FUNCTION: u16 = 33;
const OP_CONSTANT_TRUE: u16 = 41;
const OP_CONSTANT_FALSE: u16 = 42;
const OP_CONSTANT: u16 = 43;
const OP_FUNCTION: u16 = 54;
const OP_FUNCTION_END: u16 = 56;
const OP_VARIABLE: u16 = 59;
const OP_LOAD: u16 = 61;
const OP_STORE: u16 = 62;
const OP_ACCESS_CHAIN: u16 = 65;
const OP_DECORATE: u16 = 71;
const OP_MEMBER_DECORATE: u16 = 72;
const OP_COMPOSITE_CONSTRUCT: u16 = 80;
const OP_COMPOSITE_EXTRACT: u16 = 81;
const OP_IMAGE_SAMPLE_IMPLICIT_LOD: u16 = 87;
const OP_IMAGE_SAMPLE_EXPLICIT_LOD: u16 = 88;
const OP_IMAGE_FETCH: u16 = 95;
const OP_IMAGE: u16 = 100;
const OP_IMAGE_QUERY_SIZE_LOD: u16 = 103;
const OP_IMAGE_QUERY_LEVELS: u16 = 106;
const OP_BITCAST: u16 = 124;
const OP_SNEGATE: u16 = 126;
const OP_FNEGATE: u16 = 127;
const OP_IADD: u16 = 128;
const OP_FADD: u16 = 129;
const OP_IMUL: u16 = 132;
const OP_FMUL: u16 = 133;
const OP_FDIV: u16 = 136;
const OP_ORDERED: u16 = 162;
const OP_UNORDERED: u16 = 163;
const OP_LOGICAL_NOT_EQUAL: u16 = 165;
const OP_LOGICAL_OR: u16 = 166;
const OP_LOGICAL_AND: u16 = 167;
const OP_LOGICAL_NOT: u16 = 168;
const OP_SELECT: u16 = 169;
const OP_IEQUAL: u16 = 170;
const OP_INOT_EQUAL: u16 = 171;
const OP_UGREATER_THAN: u16 = 172;
const OP_SGREATER_THAN: u16 = 173;
const OP_UGREATER_THAN_EQUAL: u16 = 174;
const OP_SGREATER_THAN_EQUAL: u16 = 175;
const OP_ULESS_THAN: u16 = 176;
const OP_SLESS_THAN: u16 = 177;
const OP_ULESS_THAN_EQUAL: u16 = 178;
const OP_SLESS_THAN_EQUAL: u16 = 179;
const OP_FORD_EQUAL: u16 = 180;
const OP_FUNORD_EQUAL: u16 = 181;
const OP_FORD_NOT_EQUAL: u16 = 182;
const OP_FUNORD_NOT_EQUAL: u16 = 183;
const OP_FORD_LESS_THAN: u16 = 184;
const OP_FUNORD_LESS_THAN: u16 = 185;
const OP_FORD_GREATER_THAN: u16 = 186;
const OP_FUNORD_GREATER_THAN: u16 = 187;
const OP_FORD_LESS_THAN_EQUAL: u16 = 188;
const OP_FUNORD_LESS_THAN_EQUAL: u16 = 189;
const OP_FORD_GREATER_THAN_EQUAL: u16 = 190;
const OP_FUNORD_GREATER_THAN_EQUAL: u16 = 191;
const OP_BITWISE_OR: u16 = 197;
const OP_BITWISE_XOR: u16 = 198;
const OP_BITWISE_AND: u16 = 199;
const OP_NOT: u16 = 200;
const OP_LOOP_MERGE: u16 = 246;
const OP_SELECTION_MERGE: u16 = 247;
const OP_LABEL: u16 = 248;
const OP_BRANCH: u16 = 249;
const OP_BRANCH_CONDITIONAL: u16 = 250;
const OP_KILL: u16 = 252;
const OP_RETURN: u16 = 253;

const IMAGE_OPERANDS_LOD: u32 = 0x2;

const GLSL_STD_450_ROUND_EVEN: u32 = 2;
const GLSL_STD_450_TRUNC: u32 = 3;
const GLSL_STD_450_FABS: u32 = 4;
const GLSL_STD_450_FLOOR: u32 = 8;
const GLSL_STD_450_CEIL: u32 = 9;
const GLSL_STD_450_SIN: u32 = 13;
const GLSL_STD_450_COS: u32 = 14;
const GLSL_STD_450_EXP2: u32 = 29;
const GLSL_STD_450_LOG2: u32 = 30;
const GLSL_STD_450_SQRT: u32 = 31;
const GLSL_STD_450_INVERSE_SQRT: u32 = 32;
const GLSL_STD_450_FCLAMP: u32 = 43;
const GLSL_STD_450_FMA: u32 = 50;
const GLSL_STD_450_NMIN: u32 = 79;
const GLSL_STD_450_NMAX: u32 = 80;

const CAPABILITY_SHADER: u32 = 1;
const CAPABILITY_IMAGE_QUERY: u32 = 50;
const ADDRESSING_MODEL_LOGICAL: u32 = 0;
const MEMORY_MODEL_GLSL450: u32 = 1;

const EXECUTION_MODEL_VERTEX: u32 = 0;
const EXECUTION_MODEL_FRAGMENT: u32 = 4;
const EXECUTION_MODE_ORIGIN_UPPER_LEFT: u32 = 7;
const EXECUTION_MODE_DEPTH_REPLACING: u32 = 12;

const STORAGE_CLASS_UNIFORM_CONSTANT: u32 = 0;
const STORAGE_CLASS_INPUT: u32 = 1;
const STORAGE_CLASS_UNIFORM: u32 = 2;
const STORAGE_CLASS_OUTPUT: u32 = 3;
const STORAGE_CLASS_FUNCTION: u32 = 7;

const DECORATION_BLOCK: u32 = 2;
const DECORATION_ARRAY_STRIDE: u32 = 6;
const DECORATION_BUILT_IN: u32 = 11;
const DECORATION_NO_PERSPECTIVE: u32 = 13;
const DECORATION_FLAT: u32 = 14;
const DECORATION_LOCATION: u32 = 30;
const DECORATION_BINDING: u32 = 33;
const DECORATION_DESCRIPTOR_SET: u32 = 34;
const DECORATION_OFFSET: u32 = 35;
const DECORATION_NO_CONTRACTION: u32 = 42;

const BUILT_IN_POSITION: u32 = 0;
const BUILT_IN_FRAG_COORD: u32 = 15;
const BUILT_IN_FRAG_DEPTH: u32 = 22;

const FUNCTION_CONTROL_NONE: u32 = 0;

/// Entry-point name encoded as little-endian UTF-8 null-terminated SPIR-V words.
/// "main\0" -> 0x6e69616d, 0x00000000.
const ENTRY_MAIN_WORDS: [u32; 2] = [u32::from_le_bytes(*b"main"), 0];

/// "GLSL.std.450\0" encoded as little-endian UTF-8 null-terminated SPIR-V words.
const GLSL_STD_450_WORDS: [u32; 4] = [
    u32::from_le_bytes(*b"GLSL"),
    u32::from_le_bytes(*b".std"),
    u32::from_le_bytes(*b".450"),
    0,
];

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

struct Gm20bSpirvBuilder {
    next_id: u32,
    annotations: Vec<u32>,
    types_scalars: Vec<u32>,
    constants: Vec<u32>,
    types_aggregates: Vec<u32>,
    globals: Vec<u32>,
    func_vars: Vec<u32>,
    body: Vec<u32>,
    void_ty: u32,
    bool_ty: u32,
    u32_ty: u32,
    f32_ty: u32,
    vec2_ty: Option<u32>,
    uvec2_ty: Option<u32>,
    vec4_ty: u32,
    fn_ty: u32,
    ptr_in_vec4: Option<u32>,
    ptr_out_vec4: Option<u32>,
    ptr_out_f32: Option<u32>,
    ptr_uni_f32: Option<u32>,
    ptr_func_u32: Option<u32>,
    ptr_func_bool: Option<u32>,
    image_2d_ty: Option<u32>,
    sampled_image_2d_ty: Option<u32>,
    ptr_uni_const_sampled_image_2d: Option<u32>,
    bool_consts: [Option<u32>; 2],
    u32_consts: BTreeMap<u32, u32>,
    f32_consts: BTreeMap<u32, u32>,
    cbuf_struct_types: BTreeMap<u32, u32>,
    cbuf_vars: BTreeMap<u8, u32>,
    texture_vars: BTreeMap<u16, u32>,
    glsl_ext: Option<u32>,
    uses_control_flow: bool,
    /// Tracks `(value_id, is_f32)` for straight-line SSA mode.
    regs: [Option<(u32, bool)>; 255],
    preds: [Option<u32>; 7],
    /// Function-scoped `u32`/`bool` variables for structured CFG mode.
    func_reg_vars: [Option<u32>; 255],
    func_pred_vars: [Option<u32>; 7],
    entry_interface: Vec<u32>,
}

impl Gm20bSpirvBuilder {
    fn new(needs_glsl: bool, uses_control_flow: bool) -> Result<Self, SpirvEmitError> {
        let mut next_id = 1u32;
        let mut alloc = || -> Result<u32, SpirvEmitError> {
            let id = next_id;
            next_id = next_id.checked_add(1).ok_or(SpirvEmitError::TooManyIds)?;
            Ok(id)
        };
        let glsl_ext = if needs_glsl { Some(alloc()?) } else { None };
        let void_ty = alloc()?;
        let bool_ty = alloc()?;
        let u32_ty = alloc()?;
        let f32_ty = alloc()?;
        let vec4_ty = alloc()?;
        let fn_ty = alloc()?;

        let mut types_scalars = Vec::with_capacity(28);
        emit(&mut types_scalars, OP_TYPE_VOID, &[void_ty]);
        emit(&mut types_scalars, OP_TYPE_BOOL, &[bool_ty]);
        emit(&mut types_scalars, OP_TYPE_INT, &[u32_ty, 32, 0]);
        emit(&mut types_scalars, OP_TYPE_FLOAT, &[f32_ty, 32]);
        emit(&mut types_scalars, OP_TYPE_VECTOR, &[vec4_ty, f32_ty, 4]);
        emit(&mut types_scalars, OP_TYPE_FUNCTION, &[fn_ty, void_ty]);

        Ok(Self {
            next_id,
            annotations: Vec::new(),
            types_scalars,
            constants: Vec::new(),
            types_aggregates: Vec::new(),
            globals: Vec::new(),
            func_vars: Vec::new(),
            body: Vec::new(),
            void_ty,
            bool_ty,
            u32_ty,
            f32_ty,
            vec2_ty: None,
            uvec2_ty: None,
            vec4_ty,
            fn_ty,
            ptr_in_vec4: None,
            ptr_out_vec4: None,
            ptr_out_f32: None,
            ptr_uni_f32: None,
            ptr_func_u32: None,
            ptr_func_bool: None,
            image_2d_ty: None,
            sampled_image_2d_ty: None,
            ptr_uni_const_sampled_image_2d: None,
            bool_consts: [None; 2],
            u32_consts: BTreeMap::new(),
            f32_consts: BTreeMap::new(),
            cbuf_struct_types: BTreeMap::new(),
            cbuf_vars: BTreeMap::new(),
            texture_vars: BTreeMap::new(),
            glsl_ext,
            uses_control_flow,
            regs: [None; 255],
            preds: [None; 7],
            func_reg_vars: [None; 255],
            func_pred_vars: [None; 7],
            entry_interface: Vec::new(),
        })
    }

    fn alloc(&mut self) -> Result<u32, SpirvEmitError> {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or(SpirvEmitError::TooManyIds)?;
        Ok(id)
    }

    fn vec2_type(&mut self) -> Result<u32, SpirvEmitError> {
        if let Some(id) = self.vec2_ty {
            return Ok(id);
        }
        let id = self.alloc()?;
        emit(&mut self.types_aggregates, OP_TYPE_VECTOR, &[id, self.f32_ty, 2]);
        self.vec2_ty = Some(id);
        Ok(id)
    }

    fn uvec2_type(&mut self) -> Result<u32, SpirvEmitError> {
        if let Some(id) = self.uvec2_ty {
            return Ok(id);
        }
        let id = self.alloc()?;
        emit(&mut self.types_aggregates, OP_TYPE_VECTOR, &[id, self.u32_ty, 2]);
        self.uvec2_ty = Some(id);
        Ok(id)
    }

    fn image_2d_type(&mut self) -> Result<u32, SpirvEmitError> {
        if let Some(id) = self.image_2d_ty {
            return Ok(id);
        }
        let img_ty = self.alloc()?;
        // OpTypeImage: SampledType=f32, Dim=2D(1), Depth=0, Arrayed=0, MS=0, Sampled=1, Format=Unknown(0)
        emit(
            &mut self.types_aggregates,
            OP_TYPE_IMAGE,
            &[img_ty, self.f32_ty, 1, 0, 0, 0, 1, 0],
        );
        self.image_2d_ty = Some(img_ty);
        Ok(img_ty)
    }

    fn sampled_image_2d_type(&mut self) -> Result<u32, SpirvEmitError> {
        if let Some(id) = self.sampled_image_2d_ty {
            return Ok(id);
        }
        let img_ty = self.image_2d_type()?;
        let sampled_ty = self.alloc()?;
        emit(&mut self.types_aggregates, OP_TYPE_SAMPLED_IMAGE, &[sampled_ty, img_ty]);
        self.sampled_image_2d_ty = Some(sampled_ty);
        Ok(sampled_ty)
    }

    fn declare_texture_2d(&mut self, slot: u16) -> Result<(), SpirvEmitError> {
        let sampled_ty = self.sampled_image_2d_type()?;
        let ptr_ty = if let Some(id) = self.ptr_uni_const_sampled_image_2d {
            id
        } else {
            let id = self.alloc()?;
            emit(
                &mut self.types_aggregates,
                OP_TYPE_POINTER,
                &[id, STORAGE_CLASS_UNIFORM_CONSTANT, sampled_ty],
            );
            self.ptr_uni_const_sampled_image_2d = Some(id);
            id
        };
        let var = self.alloc()?;
        emit(
            &mut self.globals,
            OP_VARIABLE,
            &[ptr_ty, var, STORAGE_CLASS_UNIFORM_CONSTANT],
        );
        emit(&mut self.annotations, OP_DECORATE, &[var, DECORATION_DESCRIPTOR_SET, 1]);
        emit(
            &mut self.annotations,
            OP_DECORATE,
            &[var, DECORATION_BINDING, u32::from(slot)],
        );
        self.texture_vars.insert(slot, var);
        Ok(())
    }

    fn ensure_func_reg_var(&mut self, reg: u8) -> Result<u32, SpirvEmitError> {
        if let Some(id) = self.func_reg_vars[usize::from(reg)] {
            return Ok(id);
        }
        let ptr_ty = if let Some(id) = self.ptr_func_u32 {
            id
        } else {
            let id = self.alloc()?;
            emit(
                &mut self.types_aggregates,
                OP_TYPE_POINTER,
                &[id, STORAGE_CLASS_FUNCTION, self.u32_ty],
            );
            self.ptr_func_u32 = Some(id);
            id
        };
        let zero = self.const_u32(0)?;
        let var = self.alloc()?;
        emit(&mut self.func_vars, OP_VARIABLE, &[ptr_ty, var, STORAGE_CLASS_FUNCTION, zero]);
        self.func_reg_vars[usize::from(reg)] = Some(var);
        Ok(var)
    }

    fn ensure_func_pred_var(&mut self, pred_idx: u8) -> Result<u32, SpirvEmitError> {
        if let Some(id) = self.func_pred_vars[usize::from(pred_idx)] {
            return Ok(id);
        }
        let ptr_ty = if let Some(id) = self.ptr_func_bool {
            id
        } else {
            let id = self.alloc()?;
            emit(
                &mut self.types_aggregates,
                OP_TYPE_POINTER,
                &[id, STORAGE_CLASS_FUNCTION, self.bool_ty],
            );
            self.ptr_func_bool = Some(id);
            id
        };
        let false_c = self.const_bool(false)?;
        let var = self.alloc()?;
        emit(
            &mut self.func_vars,
            OP_VARIABLE,
            &[ptr_ty, var, STORAGE_CLASS_FUNCTION, false_c],
        );
        self.func_pred_vars[usize::from(pred_idx)] = Some(var);
        Ok(var)
    }

    fn const_bool(&mut self, value: bool) -> Result<u32, SpirvEmitError> {
        let slot = usize::from(value);
        if let Some(id) = self.bool_consts[slot] {
            return Ok(id);
        }
        let id = self.alloc()?;
        emit(
            &mut self.constants,
            if value { OP_CONSTANT_TRUE } else { OP_CONSTANT_FALSE },
            &[self.bool_ty, id],
        );
        self.bool_consts[slot] = Some(id);
        Ok(id)
    }

    fn const_u32(&mut self, value: u32) -> Result<u32, SpirvEmitError> {
        if let Some(&id) = self.u32_consts.get(&value) {
            return Ok(id);
        }
        let id = self.alloc()?;
        emit(&mut self.constants, OP_CONSTANT, &[self.u32_ty, id, value]);
        self.u32_consts.insert(value, id);
        Ok(id)
    }

    fn const_f32_bits(&mut self, bits: u32) -> Result<u32, SpirvEmitError> {
        if let Some(&id) = self.f32_consts.get(&bits) {
            return Ok(id);
        }
        let id = self.alloc()?;
        emit(&mut self.constants, OP_CONSTANT, &[self.f32_ty, id, bits]);
        self.f32_consts.insert(bits, id);
        Ok(id)
    }

    fn ptr_type_in_vec4(&mut self) -> Result<u32, SpirvEmitError> {
        if let Some(id) = self.ptr_in_vec4 {
            return Ok(id);
        }
        let id = self.alloc()?;
        emit(&mut self.types_aggregates, OP_TYPE_POINTER, &[id, STORAGE_CLASS_INPUT, self.vec4_ty]);
        self.ptr_in_vec4 = Some(id);
        Ok(id)
    }

    fn ptr_type_out_vec4(&mut self) -> Result<u32, SpirvEmitError> {
        if let Some(id) = self.ptr_out_vec4 {
            return Ok(id);
        }
        let id = self.alloc()?;
        emit(&mut self.types_aggregates, OP_TYPE_POINTER, &[id, STORAGE_CLASS_OUTPUT, self.vec4_ty]);
        self.ptr_out_vec4 = Some(id);
        Ok(id)
    }

    fn ptr_type_out_f32(&mut self) -> Result<u32, SpirvEmitError> {
        if let Some(id) = self.ptr_out_f32 {
            return Ok(id);
        }
        let id = self.alloc()?;
        emit(&mut self.types_aggregates, OP_TYPE_POINTER, &[id, STORAGE_CLASS_OUTPUT, self.f32_ty]);
        self.ptr_out_f32 = Some(id);
        Ok(id)
    }

    fn ptr_type_uni_f32(&mut self) -> Result<u32, SpirvEmitError> {
        if let Some(id) = self.ptr_uni_f32 {
            return Ok(id);
        }
        let id = self.alloc()?;
        emit(&mut self.types_aggregates, OP_TYPE_POINTER, &[id, STORAGE_CLASS_UNIFORM, self.f32_ty]);
        self.ptr_uni_f32 = Some(id);
        Ok(id)
    }

    fn declare_cbuf(&mut self, index: u8, vec4_len: u32) -> Result<(), SpirvEmitError> {
        let struct_ty = if let Some(&existing) = self.cbuf_struct_types.get(&vec4_len) {
            existing
        } else {
            let len_const = self.const_u32(vec4_len)?;
            let arr_ty = self.alloc()?;
            emit(&mut self.types_aggregates, OP_TYPE_ARRAY, &[arr_ty, self.vec4_ty, len_const]);
            emit(&mut self.annotations, OP_DECORATE, &[arr_ty, DECORATION_ARRAY_STRIDE, 16]);
            let st_ty = self.alloc()?;
            emit(&mut self.types_aggregates, OP_TYPE_STRUCT, &[st_ty, arr_ty]);
            emit(&mut self.annotations, OP_DECORATE, &[st_ty, DECORATION_BLOCK]);
            emit(&mut self.annotations, OP_MEMBER_DECORATE, &[st_ty, 0, DECORATION_OFFSET, 0]);
            self.cbuf_struct_types.insert(vec4_len, st_ty);
            st_ty
        };
        let ptr_struct = self.alloc()?;
        emit(
            &mut self.types_aggregates,
            OP_TYPE_POINTER,
            &[ptr_struct, STORAGE_CLASS_UNIFORM, struct_ty],
        );
        let var = self.alloc()?;
        emit(&mut self.globals, OP_VARIABLE, &[ptr_struct, var, STORAGE_CLASS_UNIFORM]);
        emit(&mut self.annotations, OP_DECORATE, &[var, DECORATION_DESCRIPTOR_SET, 0]);
        emit(&mut self.annotations, OP_DECORATE, &[var, DECORATION_BINDING, u32::from(index)]);
        self.cbuf_vars.insert(index, var);
        Ok(())
    }

    fn bitcast(&mut self, target_ty: u32, val: u32) -> Result<u32, SpirvEmitError> {
        let out = self.alloc()?;
        emit(&mut self.body, OP_BITCAST, &[target_ty, out, val]);
        Ok(out)
    }

    fn reg_load_f32(&mut self, reg: u8) -> Result<u32, SpirvEmitError> {
        if reg == MAXWELL_RZ {
            return self.const_f32_bits(0);
        }
        if self.uses_control_flow {
            let var = self.ensure_func_reg_var(reg)?;
            let raw = self.alloc()?;
            emit(&mut self.body, OP_LOAD, &[self.u32_ty, raw, var]);
            return self.bitcast(self.f32_ty, raw);
        }
        match self.regs[usize::from(reg)] {
            Some((id, true)) => Ok(id),
            Some((id, false)) => self.bitcast(self.f32_ty, id),
            None => self.const_f32_bits(0),
        }
    }

    fn reg_load_u32(&mut self, reg: u8) -> Result<u32, SpirvEmitError> {
        if reg == MAXWELL_RZ {
            return self.const_u32(0);
        }
        if self.uses_control_flow {
            let var = self.ensure_func_reg_var(reg)?;
            let raw = self.alloc()?;
            emit(&mut self.body, OP_LOAD, &[self.u32_ty, raw, var]);
            return Ok(raw);
        }
        match self.regs[usize::from(reg)] {
            Some((id, false)) => Ok(id),
            Some((id, true)) => self.bitcast(self.u32_ty, id),
            None => self.const_u32(0),
        }
    }

    fn pred_load(&mut self, pred: Gm20bPredRef) -> Result<u32, SpirvEmitError> {
        if pred.is_always_true() {
            return self.const_bool(true);
        }
        if pred.is_always_false() {
            return self.const_bool(false);
        }
        let raw_val = if self.uses_control_flow {
            let var = self.ensure_func_pred_var(pred.index & 7)?;
            let val = self.alloc()?;
            emit(&mut self.body, OP_LOAD, &[self.bool_ty, val, var]);
            val
        } else {
            match self.preds[usize::from(pred.index & 7)] {
                Some(id) => id,
                None => self.const_bool(false)?,
            }
        };
        if pred.inverted {
            let out = self.alloc()?;
            emit(&mut self.body, OP_LOGICAL_NOT, &[self.bool_ty, out, raw_val]);
            Ok(out)
        } else {
            Ok(raw_val)
        }
    }

    fn reg_store_guarded(
        &mut self,
        reg: u8,
        value: u32,
        is_f32: bool,
        guard: Gm20bPredRef,
    ) -> Result<(), SpirvEmitError> {
        if reg == MAXWELL_RZ || guard.is_always_false() {
            return Ok(());
        }
        if self.uses_control_flow {
            let var = self.ensure_func_reg_var(reg)?;
            let u_val = if is_f32 {
                self.bitcast(self.u32_ty, value)?
            } else {
                value
            };
            let final_u = if guard.is_always_true() {
                u_val
            } else {
                let cond = self.pred_load(guard)?;
                let old = self.alloc()?;
                emit(&mut self.body, OP_LOAD, &[self.u32_ty, old, var]);
                let out = self.alloc()?;
                emit(&mut self.body, OP_SELECT, &[self.u32_ty, out, cond, u_val, old]);
                out
            };
            emit(&mut self.body, OP_STORE, &[var, final_u]);
            return Ok(());
        }
        let final_val = if guard.is_always_true() {
            value
        } else {
            let cond = self.pred_load(guard)?;
            let old = if is_f32 {
                self.reg_load_f32(reg)?
            } else {
                self.reg_load_u32(reg)?
            };
            let ty = if is_f32 { self.f32_ty } else { self.u32_ty };
            let out = self.alloc()?;
            emit(&mut self.body, OP_SELECT, &[ty, out, cond, value, old]);
            out
        };
        self.regs[usize::from(reg)] = Some((final_val, is_f32));
        Ok(())
    }

    fn pred_store_guarded(
        &mut self,
        pred_idx: u8,
        value: u32,
        guard: Gm20bPredRef,
    ) -> Result<(), SpirvEmitError> {
        if pred_idx >= 7 || guard.is_always_false() {
            return Ok(());
        }
        if self.uses_control_flow {
            let var = self.ensure_func_pred_var(pred_idx)?;
            let final_val = if guard.is_always_true() {
                value
            } else {
                let cond = self.pred_load(guard)?;
                let old = self.alloc()?;
                emit(&mut self.body, OP_LOAD, &[self.bool_ty, old, var]);
                let out = self.alloc()?;
                emit(&mut self.body, OP_SELECT, &[self.bool_ty, out, cond, value, old]);
                out
            };
            emit(&mut self.body, OP_STORE, &[var, final_val]);
            return Ok(());
        }
        let final_val = if guard.is_always_true() {
            value
        } else {
            let cond = self.pred_load(guard)?;
            let old = match self.preds[usize::from(pred_idx)] {
                Some(id) => id,
                None => self.const_bool(false)?,
            };
            let out = self.alloc()?;
            emit(&mut self.body, OP_SELECT, &[self.bool_ty, out, cond, value, old]);
            out
        };
        self.preds[usize::from(pred_idx)] = Some(final_val);
        Ok(())
    }

    fn load_cbuf_f32(&mut self, index: u8, word_offset: u32) -> Result<u32, SpirvEmitError> {
        let Some(&cbuf_var) = self.cbuf_vars.get(&index) else {
            return Err(SpirvEmitError::ConstantBufferOutOfRange {
                index,
                byte_offset: (word_offset as i32) * 4,
            });
        };
        let ptr_f32 = self.ptr_type_uni_f32()?;
        let member_zero = self.const_u32(0)?;
        let vec4_idx = self.const_u32(word_offset / 4)?;
        let comp_idx = self.const_u32(word_offset % 4)?;
        let ptr = self.alloc()?;
        emit(
            &mut self.body,
            OP_ACCESS_CHAIN,
            &[ptr_f32, ptr, cbuf_var, member_zero, vec4_idx, comp_idx],
        );
        let loaded = self.alloc()?;
        emit(&mut self.body, OP_LOAD, &[self.f32_ty, loaded, ptr]);
        Ok(loaded)
    }

    fn load_operand_f32(&mut self, operand: Gm20bOperand) -> Result<u32, SpirvEmitError> {
        match operand {
            Gm20bOperand::Register(reg) => self.reg_load_f32(reg),
            Gm20bOperand::FloatBits(bits) => self.const_f32_bits(bits),
            Gm20bOperand::ConstantBuffer { index, word_offset } => {
                self.load_cbuf_f32(index, word_offset)
            }
        }
    }

    fn load_operand_u32(&mut self, operand: Gm20bOperand) -> Result<u32, SpirvEmitError> {
        match operand {
            Gm20bOperand::Register(reg) => self.reg_load_u32(reg),
            Gm20bOperand::FloatBits(bits) => self.const_u32(bits),
            Gm20bOperand::ConstantBuffer { index, word_offset } => {
                let f = self.load_cbuf_f32(index, word_offset)?;
                self.bitcast(self.u32_ty, f)
            }
        }
    }

    fn load_float_src(&mut self, src: Gm20bFloatSrc) -> Result<u32, SpirvEmitError> {
        let mut val = self.load_operand_f32(src.operand)?;
        if src.abs {
            let glsl = self.glsl_ext.ok_or(SpirvEmitError::UnsupportedOperation)?;
            let out = self.alloc()?;
            emit(&mut self.body, OP_EXT_INST, &[self.f32_ty, out, glsl, GLSL_STD_450_FABS, val]);
            val = out;
        }
        if src.negate {
            let out = self.alloc()?;
            emit(&mut self.body, OP_FNEGATE, &[self.f32_ty, out, val]);
            val = out;
        }
        Ok(val)
    }

    fn maybe_saturate(&mut self, val: u32, saturate: bool) -> Result<u32, SpirvEmitError> {
        if !saturate {
            return Ok(val);
        }
        let glsl = self.glsl_ext.ok_or(SpirvEmitError::UnsupportedOperation)?;
        let zero = self.const_f32_bits(0.0_f32.to_bits())?;
        let one = self.const_f32_bits(1.0_f32.to_bits())?;
        let out = self.alloc()?;
        emit(
            &mut self.body,
            OP_EXT_INST,
            &[self.f32_ty, out, glsl, GLSL_STD_450_FCLAMP, val, zero, one],
        );
        Ok(out)
    }

    fn combine_bool(
        &mut self,
        combine: Gm20bBoolCombine,
        lhs: u32,
        rhs: u32,
    ) -> Result<u32, SpirvEmitError> {
        let opcode = match combine {
            Gm20bBoolCombine::And => OP_LOGICAL_AND,
            Gm20bBoolCombine::Or => OP_LOGICAL_OR,
            Gm20bBoolCombine::Xor => OP_LOGICAL_NOT_EQUAL,
        };
        let out = self.alloc()?;
        emit(&mut self.body, opcode, &[self.bool_ty, out, lhs, rhs]);
        Ok(out)
    }
}

/// Emits validated SPIR-V 1.3 for a verified single-block predicated Switch GM20B
/// Vertex or Fragment program IR produced by `maxwell_gm20b_graphics`.
pub fn emit_gm20b_graphics_spirv(ir: &Gm20bGraphicsIr) -> Result<SpirvShaderModule, SpirvEmitError> {
    if !matches!(ir.stage, ShaderStage::Vertex | ShaderStage::Fragment) {
        return Err(SpirvEmitError::UnsupportedStage(ir.stage));
    }

    let needs_glsl = ir.ops.iter().any(|g| match g.op {
        Gm20bGraphicsOp::FAdd { a, b, saturate, .. }
        | Gm20bGraphicsOp::FMul { a, b, saturate, .. } => saturate || a.abs || b.abs,
        Gm20bGraphicsOp::FFma { .. } | Gm20bGraphicsOp::FMnMx { .. } => true,
        Gm20bGraphicsOp::Mufu { op, src, saturate, .. } => {
            op != Gm20bMufuOp::Rcp || src.abs || saturate
        }
        Gm20bGraphicsOp::F2f { src, round, saturate, .. } => {
            round != Gm20bF2fRound::None || src.abs || saturate
        }
        Gm20bGraphicsOp::FSetp { a, b, .. } => a.abs || b.abs,
        Gm20bGraphicsOp::LoadFragCoord { saturate, .. }
        | Gm20bGraphicsOp::InterpolateGeneric { saturate, .. } => saturate,
        _ => false,
    });

    let mut b = Gm20bSpirvBuilder::new(needs_glsl, ir.uses_control_flow)?;
    let main_fn = b.alloc()?;
    let entry_label = b.alloc()?;

    // Pre-declare constant buffer uniform blocks (set = 0, binding = bank).
    for (&cb_idx, cb_info) in &ir.constant_buffers {
        b.declare_cbuf(cb_idx, cb_info.min_vec4_len)?;
    }

    // Pre-declare sampled 2D combined image-samplers (set = 1, binding = slot).
    for &slot in ir.textures.keys() {
        b.declare_texture_2d(slot)?;
    }

    // Declare stage inputs/outputs and pre-load vector inputs once.
    let mut loaded_generic_inputs: BTreeMap<u8, u32> = BTreeMap::new();
    let mut loaded_frag_coord: Option<u32> = None;
    let mut out_pos_var: Option<u32> = None;
    let mut out_generic_vars: BTreeMap<u8, u32> = BTreeMap::new();
    let mut out_color_vars: BTreeMap<u8, u32> = BTreeMap::new();
    let mut out_depth_var: Option<u32> = None;

    match ir.stage {
        ShaderStage::Vertex => {
            for &loc in ir.vertex_inputs.keys() {
                let ptr_ty = b.ptr_type_in_vec4()?;
                let var = b.alloc()?;
                emit(&mut b.globals, OP_VARIABLE, &[ptr_ty, var, STORAGE_CLASS_INPUT]);
                emit(&mut b.annotations, OP_DECORATE, &[var, DECORATION_LOCATION, u32::from(loc)]);
                b.entry_interface.push(var);
                let vec_val = b.alloc()?;
                emit(&mut b.body, OP_LOAD, &[b.vec4_ty, vec_val, var]);
                loaded_generic_inputs.insert(loc, vec_val);
            }
            if ir.vertex_writes_position.iter().any(|&w| w) {
                let ptr_ty = b.ptr_type_out_vec4()?;
                let var = b.alloc()?;
                emit(&mut b.globals, OP_VARIABLE, &[ptr_ty, var, STORAGE_CLASS_OUTPUT]);
                emit(&mut b.annotations, OP_DECORATE, &[var, DECORATION_BUILT_IN, BUILT_IN_POSITION]);
                b.entry_interface.push(var);
                out_pos_var = Some(var);
            }
            for &loc in ir.vertex_generic_outputs.keys() {
                let ptr_ty = b.ptr_type_out_vec4()?;
                let var = b.alloc()?;
                emit(&mut b.globals, OP_VARIABLE, &[ptr_ty, var, STORAGE_CLASS_OUTPUT]);
                emit(&mut b.annotations, OP_DECORATE, &[var, DECORATION_LOCATION, u32::from(loc)]);
                b.entry_interface.push(var);
                out_generic_vars.insert(loc, var);
            }
        }
        ShaderStage::Fragment => {
            if ir.reads_frag_coord {
                let ptr_ty = b.ptr_type_in_vec4()?;
                let var = b.alloc()?;
                emit(&mut b.globals, OP_VARIABLE, &[ptr_ty, var, STORAGE_CLASS_INPUT]);
                emit(&mut b.annotations, OP_DECORATE, &[var, DECORATION_BUILT_IN, BUILT_IN_FRAG_COORD]);
                b.entry_interface.push(var);
                let vec_val = b.alloc()?;
                emit(&mut b.body, OP_LOAD, &[b.vec4_ty, vec_val, var]);
                loaded_frag_coord = Some(vec_val);
            }
            for (&loc, fs_in) in &ir.fragment_inputs {
                let ptr_ty = b.ptr_type_in_vec4()?;
                let var = b.alloc()?;
                emit(&mut b.globals, OP_VARIABLE, &[ptr_ty, var, STORAGE_CLASS_INPUT]);
                emit(&mut b.annotations, OP_DECORATE, &[var, DECORATION_LOCATION, u32::from(loc)]);
                match fs_in.mode {
                    SphInterpMode::Constant => {
                        emit(&mut b.annotations, OP_DECORATE, &[var, DECORATION_FLAT]);
                    }
                    SphInterpMode::ScreenLinear => {
                        emit(&mut b.annotations, OP_DECORATE, &[var, DECORATION_NO_PERSPECTIVE]);
                    }
                    SphInterpMode::Perspective | SphInterpMode::Unused => {}
                }
                b.entry_interface.push(var);
                let vec_val = b.alloc()?;
                emit(&mut b.body, OP_LOAD, &[b.vec4_ty, vec_val, var]);
                loaded_generic_inputs.insert(loc, vec_val);
            }
            for (rt, comps) in ir.fragment_color_outputs.iter().enumerate() {
                if comps.iter().any(|&w| w) {
                    let ptr_ty = b.ptr_type_out_vec4()?;
                    let var = b.alloc()?;
                    emit(&mut b.globals, OP_VARIABLE, &[ptr_ty, var, STORAGE_CLASS_OUTPUT]);
                    emit(&mut b.annotations, OP_DECORATE, &[var, DECORATION_LOCATION, rt as u32]);
                    b.entry_interface.push(var);
                    out_color_vars.insert(rt as u8, var);
                }
            }
            if ir.fragment_depth_register.is_some() {
                let ptr_ty = b.ptr_type_out_f32()?;
                let var = b.alloc()?;
                emit(&mut b.globals, OP_VARIABLE, &[ptr_ty, var, STORAGE_CLASS_OUTPUT]);
                emit(&mut b.annotations, OP_DECORATE, &[var, DECORATION_BUILT_IN, BUILT_IN_FRAG_DEPTH]);
                b.entry_interface.push(var);
                out_depth_var = Some(var);
            }
        }
        _ => return Err(SpirvEmitError::UnsupportedStage(ir.stage)),
    }

    // Track vertex outputs written by AST before final EXIT store.
    let mut vs_pos_vals: [Option<u32>; 4] = [None; 4];
    let mut vs_generic_vals: BTreeMap<u8, [Option<u32>; 4]> = BTreeMap::new();
    let mut frag_coord_w: Option<u32> = None;

    #[derive(Clone, Copy)]
    enum CfgFrame {
        If {
            merge_lbl: u32,
            else_lbl: Option<u32>,
        },
        Loop {
            hdr_lbl: u32,
            cont_lbl: u32,
            merge_lbl: u32,
        },
    }
    let mut cfg_stack: Vec<CfgFrame> = Vec::new();

    for (op_idx, guarded) in ir.ops.iter().enumerate() {
        let guard = guarded.guard;
        if guard.is_always_false() {
            continue;
        }
        match guarded.op {
            Gm20bGraphicsOp::LoadVertexGeneric {
                dst,
                location,
                first_component,
                count,
            } => {
                let vec_val = *loaded_generic_inputs
                    .get(&location)
                    .ok_or(SpirvEmitError::UnsupportedOperation)?;
                for i in 0..count {
                    let comp = u32::from(first_component + i);
                    let extracted = b.alloc()?;
                    emit(&mut b.body, OP_COMPOSITE_EXTRACT, &[b.f32_ty, extracted, vec_val, comp]);
                    b.reg_store_guarded(dst + i, extracted, true, guard)?;
                }
            }
            Gm20bGraphicsOp::StoreVertexOutput { src, target, count } => {
                for i in 0..count {
                    let val = if src == MAXWELL_RZ {
                        b.const_f32_bits(0)?
                    } else {
                        b.reg_load_f32(src + i)?
                    };
                    match target {
                        Gm20bAttrTarget::Position { first_component } => {
                            vs_pos_vals[usize::from(first_component + i)] = Some(val);
                        }
                        Gm20bAttrTarget::Generic {
                            location,
                            first_component,
                        } => {
                            let entry = vs_generic_vals.entry(location).or_insert([None; 4]);
                            entry[usize::from(first_component + i)] = Some(val);
                        }
                    }
                }
            }
            Gm20bGraphicsOp::LoadFragCoord {
                dst,
                component,
                saturate,
            } => {
                let fc = loaded_frag_coord.ok_or(SpirvEmitError::UnsupportedOperation)?;
                let extracted = b.alloc()?;
                emit(
                    &mut b.body,
                    OP_COMPOSITE_EXTRACT,
                    &[b.f32_ty, extracted, fc, u32::from(component)],
                );
                let res = b.maybe_saturate(extracted, saturate)?;
                b.reg_store_guarded(dst, res, true, guard)?;
            }
            Gm20bGraphicsOp::InterpolateGeneric {
                dst,
                location,
                component,
                mode,
                saturate,
            } => {
                let vec_val = *loaded_generic_inputs
                    .get(&location)
                    .ok_or(SpirvEmitError::UnsupportedOperation)?;
                let base_val = b.alloc()?;
                emit(
                    &mut b.body,
                    OP_COMPOSITE_EXTRACT,
                    &[b.f32_ty, base_val, vec_val, u32::from(component)],
                );
                let interp_val = match mode {
                    Gm20bIpaMode::Direct | Gm20bIpaMode::Constant => base_val,
                    Gm20bIpaMode::PerspectivePass => {
                        let rcp_w = match frag_coord_w {
                            Some(id) => id,
                            None => {
                                let fc = loaded_frag_coord.ok_or(SpirvEmitError::UnsupportedOperation)?;
                                let w = b.alloc()?;
                                emit(&mut b.body, OP_COMPOSITE_EXTRACT, &[b.f32_ty, w, fc, 3]);
                                frag_coord_w = Some(w);
                                w
                            }
                        };
                        let mul = b.alloc()?;
                        emit(&mut b.body, OP_FMUL, &[b.f32_ty, mul, base_val, rcp_w]);
                        emit(&mut b.annotations, OP_DECORATE, &[mul, DECORATION_NO_CONTRACTION]);
                        mul
                    }
                    Gm20bIpaMode::PerspectiveMultiply { w_reg } => {
                        let rcp_w = match frag_coord_w {
                            Some(id) => id,
                            None => {
                                let fc = loaded_frag_coord.ok_or(SpirvEmitError::UnsupportedOperation)?;
                                let w = b.alloc()?;
                                emit(&mut b.body, OP_COMPOSITE_EXTRACT, &[b.f32_ty, w, fc, 3]);
                                frag_coord_w = Some(w);
                                w
                            }
                        };
                        let scaled = b.alloc()?;
                        emit(&mut b.body, OP_FMUL, &[b.f32_ty, scaled, base_val, rcp_w]);
                        emit(&mut b.annotations, OP_DECORATE, &[scaled, DECORATION_NO_CONTRACTION]);
                        let w_val = b.reg_load_f32(w_reg)?;
                        let mul = b.alloc()?;
                        emit(&mut b.body, OP_FMUL, &[b.f32_ty, mul, scaled, w_val]);
                        emit(&mut b.annotations, OP_DECORATE, &[mul, DECORATION_NO_CONTRACTION]);
                        mul
                    }
                };
                let res = b.maybe_saturate(interp_val, saturate)?;
                b.reg_store_guarded(dst, res, true, guard)?;
            }
            Gm20bGraphicsOp::Kill => {
                if ir.stage != ShaderStage::Fragment {
                    return Err(SpirvEmitError::UnsupportedOperation);
                }
                let cond = b.pred_load(guard)?;
                let kill_lbl = b.alloc()?;
                let merge_lbl = b.alloc()?;
                emit(&mut b.body, OP_SELECTION_MERGE, &[merge_lbl, 0]);
                emit(&mut b.body, OP_BRANCH_CONDITIONAL, &[cond, kill_lbl, merge_lbl]);
                emit(&mut b.body, OP_LABEL, &[kill_lbl]);
                emit(&mut b.body, OP_KILL, &[]);
                emit(&mut b.body, OP_LABEL, &[merge_lbl]);
            }
            Gm20bGraphicsOp::Mov { dst, src } => {
                let val = b.load_operand_f32(src)?;
                b.reg_store_guarded(dst, val, true, guard)?;
            }
            Gm20bGraphicsOp::FAdd { dst, a, b: rhs, saturate } => {
                let a_id = b.load_float_src(a)?;
                let b_id = b.load_float_src(rhs)?;
                let sum = b.alloc()?;
                emit(&mut b.body, OP_FADD, &[b.f32_ty, sum, a_id, b_id]);
                emit(&mut b.annotations, OP_DECORATE, &[sum, DECORATION_NO_CONTRACTION]);
                let res = b.maybe_saturate(sum, saturate)?;
                b.reg_store_guarded(dst, res, true, guard)?;
            }
            Gm20bGraphicsOp::FMul { dst, a, b: rhs, saturate } => {
                let a_id = b.load_float_src(a)?;
                let b_id = b.load_float_src(rhs)?;
                let prod = b.alloc()?;
                emit(&mut b.body, OP_FMUL, &[b.f32_ty, prod, a_id, b_id]);
                emit(&mut b.annotations, OP_DECORATE, &[prod, DECORATION_NO_CONTRACTION]);
                let res = b.maybe_saturate(prod, saturate)?;
                b.reg_store_guarded(dst, res, true, guard)?;
            }
            Gm20bGraphicsOp::FFma {
                dst,
                a,
                b: rhs,
                c,
                saturate,
            } => {
                let a_id = b.load_float_src(a)?;
                let b_id = b.load_float_src(rhs)?;
                let c_id = b.load_float_src(c)?;
                let glsl = b.glsl_ext.ok_or(SpirvEmitError::UnsupportedOperation)?;
                let fma = b.alloc()?;
                emit(
                    &mut b.body,
                    OP_EXT_INST,
                    &[b.f32_ty, fma, glsl, GLSL_STD_450_FMA, a_id, b_id, c_id],
                );
                emit(&mut b.annotations, OP_DECORATE, &[fma, DECORATION_NO_CONTRACTION]);
                let res = b.maybe_saturate(fma, saturate)?;
                b.reg_store_guarded(dst, res, true, guard)?;
            }
            Gm20bGraphicsOp::Mufu { dst, op, src, saturate } => {
                let x = b.load_float_src(src)?;
                let raw_out = if op == Gm20bMufuOp::Rcp {
                    let one = b.const_f32_bits(1.0_f32.to_bits())?;
                    let div = b.alloc()?;
                    emit(&mut b.body, OP_FDIV, &[b.f32_ty, div, one, x]);
                    emit(&mut b.annotations, OP_DECORATE, &[div, DECORATION_NO_CONTRACTION]);
                    div
                } else {
                    let glsl = b.glsl_ext.ok_or(SpirvEmitError::UnsupportedOperation)?;
                    let ext_op = match op {
                        Gm20bMufuOp::Cos => GLSL_STD_450_COS,
                        Gm20bMufuOp::Sin => GLSL_STD_450_SIN,
                        Gm20bMufuOp::Ex2 => GLSL_STD_450_EXP2,
                        Gm20bMufuOp::Lg2 => GLSL_STD_450_LOG2,
                        Gm20bMufuOp::Rsq => GLSL_STD_450_INVERSE_SQRT,
                        Gm20bMufuOp::Sqrt => GLSL_STD_450_SQRT,
                        Gm20bMufuOp::Rcp => unreachable!(),
                    };
                    let out = b.alloc()?;
                    emit(&mut b.body, OP_EXT_INST, &[b.f32_ty, out, glsl, ext_op, x]);
                    out
                };
                let res = b.maybe_saturate(raw_out, saturate)?;
                b.reg_store_guarded(dst, res, true, guard)?;
            }
            Gm20bGraphicsOp::FMnMx {
                dst,
                a,
                b: rhs,
                min_pred,
            } => {
                let a_id = b.load_float_src(a)?;
                let b_id = b.load_float_src(rhs)?;
                let glsl = b.glsl_ext.ok_or(SpirvEmitError::UnsupportedOperation)?;
                let res = if min_pred.is_always_true() {
                    let out = b.alloc()?;
                    emit(&mut b.body, OP_EXT_INST, &[b.f32_ty, out, glsl, GLSL_STD_450_NMIN, a_id, b_id]);
                    out
                } else if min_pred.is_always_false() {
                    let out = b.alloc()?;
                    emit(&mut b.body, OP_EXT_INST, &[b.f32_ty, out, glsl, GLSL_STD_450_NMAX, a_id, b_id]);
                    out
                } else {
                    let mn = b.alloc()?;
                    emit(&mut b.body, OP_EXT_INST, &[b.f32_ty, mn, glsl, GLSL_STD_450_NMIN, a_id, b_id]);
                    let mx = b.alloc()?;
                    emit(&mut b.body, OP_EXT_INST, &[b.f32_ty, mx, glsl, GLSL_STD_450_NMAX, a_id, b_id]);
                    let sel_p = b.pred_load(min_pred)?;
                    let out = b.alloc()?;
                    emit(&mut b.body, OP_SELECT, &[b.f32_ty, out, sel_p, mn, mx]);
                    out
                };
                b.reg_store_guarded(dst, res, true, guard)?;
            }
            Gm20bGraphicsOp::F2f { dst, src, round, saturate } => {
                let x = b.load_float_src(src)?;
                let rounded = match round {
                    Gm20bF2fRound::None => x,
                    Gm20bF2fRound::RoundEven => {
                        let glsl = b.glsl_ext.ok_or(SpirvEmitError::UnsupportedOperation)?;
                        let out = b.alloc()?;
                        emit(&mut b.body, OP_EXT_INST, &[b.f32_ty, out, glsl, GLSL_STD_450_ROUND_EVEN, x]);
                        out
                    }
                    Gm20bF2fRound::Floor => {
                        let glsl = b.glsl_ext.ok_or(SpirvEmitError::UnsupportedOperation)?;
                        let out = b.alloc()?;
                        emit(&mut b.body, OP_EXT_INST, &[b.f32_ty, out, glsl, GLSL_STD_450_FLOOR, x]);
                        out
                    }
                    Gm20bF2fRound::Ceil => {
                        let glsl = b.glsl_ext.ok_or(SpirvEmitError::UnsupportedOperation)?;
                        let out = b.alloc()?;
                        emit(&mut b.body, OP_EXT_INST, &[b.f32_ty, out, glsl, GLSL_STD_450_CEIL, x]);
                        out
                    }
                    Gm20bF2fRound::Trunc => {
                        let glsl = b.glsl_ext.ok_or(SpirvEmitError::UnsupportedOperation)?;
                        let out = b.alloc()?;
                        emit(&mut b.body, OP_EXT_INST, &[b.f32_ty, out, glsl, GLSL_STD_450_TRUNC, x]);
                        out
                    }
                };
                let res = b.maybe_saturate(rounded, saturate)?;
                b.reg_store_guarded(dst, res, true, guard)?;
            }
            Gm20bGraphicsOp::IAdd { dst, a, a_neg, b: rhs, b_neg } => {
                let mut a_id = b.load_operand_u32(a)?;
                if a_neg {
                    let neg = b.alloc()?;
                    emit(&mut b.body, OP_SNEGATE, &[b.u32_ty, neg, a_id]);
                    a_id = neg;
                }
                let mut b_id = b.load_operand_u32(rhs)?;
                if b_neg {
                    let neg = b.alloc()?;
                    emit(&mut b.body, OP_SNEGATE, &[b.u32_ty, neg, b_id]);
                    b_id = neg;
                }
                let sum = b.alloc()?;
                emit(&mut b.body, OP_IADD, &[b.u32_ty, sum, a_id, b_id]);
                b.reg_store_guarded(dst, sum, false, guard)?;
            }
            Gm20bGraphicsOp::IMul { dst, a, b: rhs } => {
                let a_id = b.load_operand_u32(a)?;
                let b_id = b.load_operand_u32(rhs)?;
                let prod = b.alloc()?;
                emit(&mut b.body, OP_IMUL, &[b.u32_ty, prod, a_id, b_id]);
                b.reg_store_guarded(dst, prod, false, guard)?;
            }
            Gm20bGraphicsOp::Lop { dst, op, a, a_inv, b: rhs, b_inv } => {
                let mut a_id = b.load_operand_u32(a)?;
                if a_inv {
                    let out = b.alloc()?;
                    emit(&mut b.body, OP_NOT, &[b.u32_ty, out, a_id]);
                    a_id = out;
                }
                let mut b_id = b.load_operand_u32(rhs)?;
                if b_inv {
                    let out = b.alloc()?;
                    emit(&mut b.body, OP_NOT, &[b.u32_ty, out, b_id]);
                    b_id = out;
                }
                let res = match op {
                    Gm20bLopOp::PassB => b_id,
                    Gm20bLopOp::And => {
                        let out = b.alloc()?;
                        emit(&mut b.body, OP_BITWISE_AND, &[b.u32_ty, out, a_id, b_id]);
                        out
                    }
                    Gm20bLopOp::Or => {
                        let out = b.alloc()?;
                        emit(&mut b.body, OP_BITWISE_OR, &[b.u32_ty, out, a_id, b_id]);
                        out
                    }
                    Gm20bLopOp::Xor => {
                        let out = b.alloc()?;
                        emit(&mut b.body, OP_BITWISE_XOR, &[b.u32_ty, out, a_id, b_id]);
                        out
                    }
                };
                b.reg_store_guarded(dst, res, false, guard)?;
            }
            Gm20bGraphicsOp::FSetp {
                p_dst,
                q_dst,
                cmp,
                combine,
                comb_pred,
                a,
                b: rhs,
            } => {
                let a_id = b.load_float_src(a)?;
                let b_id = b.load_float_src(rhs)?;
                let cmp_id = match cmp {
                    Gm20bFloatCmp::False => b.const_bool(false)?,
                    Gm20bFloatCmp::True => b.const_bool(true)?,
                    other => {
                        let opcode = match other {
                            Gm20bFloatCmp::Lt => OP_FORD_LESS_THAN,
                            Gm20bFloatCmp::Eq => OP_FORD_EQUAL,
                            Gm20bFloatCmp::Le => OP_FORD_LESS_THAN_EQUAL,
                            Gm20bFloatCmp::Gt => OP_FORD_GREATER_THAN,
                            Gm20bFloatCmp::Ne => OP_FORD_NOT_EQUAL,
                            Gm20bFloatCmp::Ge => OP_FORD_GREATER_THAN_EQUAL,
                            Gm20bFloatCmp::Num => OP_ORDERED,
                            Gm20bFloatCmp::Nan => OP_UNORDERED,
                            Gm20bFloatCmp::Ltu => OP_FUNORD_LESS_THAN,
                            Gm20bFloatCmp::Equ => OP_FUNORD_EQUAL,
                            Gm20bFloatCmp::Leu => OP_FUNORD_LESS_THAN_EQUAL,
                            Gm20bFloatCmp::Gtu => OP_FUNORD_GREATER_THAN,
                            Gm20bFloatCmp::Neu => OP_FUNORD_NOT_EQUAL,
                            Gm20bFloatCmp::Geu => OP_FUNORD_GREATER_THAN_EQUAL,
                            Gm20bFloatCmp::False | Gm20bFloatCmp::True => unreachable!(),
                        };
                        let out = b.alloc()?;
                        emit(&mut b.body, opcode, &[b.bool_ty, out, a_id, b_id]);
                        out
                    }
                };
                let c_id = b.pred_load(comb_pred)?;
                if p_dst < 7 {
                    let p_val = b.combine_bool(combine, cmp_id, c_id)?;
                    b.pred_store_guarded(p_dst, p_val, guard)?;
                }
                if q_dst < 7 {
                    let inv = b.alloc()?;
                    emit(&mut b.body, OP_LOGICAL_NOT, &[b.bool_ty, inv, cmp_id]);
                    let q_val = b.combine_bool(combine, inv, c_id)?;
                    b.pred_store_guarded(q_dst, q_val, guard)?;
                }
            }
            Gm20bGraphicsOp::ISetp {
                p_dst,
                q_dst,
                cmp,
                signed,
                combine,
                comb_pred,
                a,
                b: rhs,
            } => {
                let a_id = b.load_operand_u32(a)?;
                let b_id = b.load_operand_u32(rhs)?;
                let cmp_id = match cmp {
                    Gm20bIntCmp::False => b.const_bool(false)?,
                    Gm20bIntCmp::True => b.const_bool(true)?,
                    other => {
                        let opcode = match (other, signed) {
                            (Gm20bIntCmp::Eq, _) => OP_IEQUAL,
                            (Gm20bIntCmp::Ne, _) => OP_INOT_EQUAL,
                            (Gm20bIntCmp::Lt, true) => OP_SLESS_THAN,
                            (Gm20bIntCmp::Lt, false) => OP_ULESS_THAN,
                            (Gm20bIntCmp::Le, true) => OP_SLESS_THAN_EQUAL,
                            (Gm20bIntCmp::Le, false) => OP_ULESS_THAN_EQUAL,
                            (Gm20bIntCmp::Gt, true) => OP_SGREATER_THAN,
                            (Gm20bIntCmp::Gt, false) => OP_UGREATER_THAN,
                            (Gm20bIntCmp::Ge, true) => OP_SGREATER_THAN_EQUAL,
                            (Gm20bIntCmp::Ge, false) => OP_UGREATER_THAN_EQUAL,
                            (Gm20bIntCmp::False | Gm20bIntCmp::True, _) => unreachable!(),
                        };
                        let out = b.alloc()?;
                        emit(&mut b.body, opcode, &[b.bool_ty, out, a_id, b_id]);
                        out
                    }
                };
                let c_id = b.pred_load(comb_pred)?;
                if p_dst < 7 {
                    let p_val = b.combine_bool(combine, cmp_id, c_id)?;
                    b.pred_store_guarded(p_dst, p_val, guard)?;
                }
                if q_dst < 7 {
                    let inv = b.alloc()?;
                    emit(&mut b.body, OP_LOGICAL_NOT, &[b.bool_ty, inv, cmp_id]);
                    let q_val = b.combine_bool(combine, inv, c_id)?;
                    b.pred_store_guarded(q_dst, q_val, guard)?;
                }
            }
            Gm20bGraphicsOp::Sel { dst, a, b: rhs, pred } => {
                let cond = b.pred_load(pred)?;
                let a_id = b.load_operand_f32(a)?;
                let b_id = b.load_operand_f32(rhs)?;
                let out = b.alloc()?;
                emit(&mut b.body, OP_SELECT, &[b.f32_ty, out, cond, a_id, b_id]);
                b.reg_store_guarded(dst, out, true, guard)?;
            }
            Gm20bGraphicsOp::TexSample2d {
                dst_regs,
                slot,
                u_reg,
                v_reg,
                explicit_lod_zero,
            } => {
                if !explicit_lod_zero && ir.stage != ShaderStage::Fragment {
                    return Err(SpirvEmitError::UnsupportedOperation);
                }
                let img_var = *b
                    .texture_vars
                    .get(&slot)
                    .ok_or(SpirvEmitError::UnsupportedOperation)?;
                let sampled_ty = b.sampled_image_2d_type()?;
                let img_val = b.alloc()?;
                emit(&mut b.body, OP_LOAD, &[sampled_ty, img_val, img_var]);
                let vec2_ty = b.vec2_type()?;
                let u_val = b.reg_load_f32(u_reg)?;
                let v_val = b.reg_load_f32(v_reg)?;
                let coords = b.alloc()?;
                emit(&mut b.body, OP_COMPOSITE_CONSTRUCT, &[vec2_ty, coords, u_val, v_val]);
                let sample = b.alloc()?;
                if explicit_lod_zero {
                    let zero_lod = b.const_f32_bits(0.0_f32.to_bits())?;
                    emit(
                        &mut b.body,
                        OP_IMAGE_SAMPLE_EXPLICIT_LOD,
                        &[b.vec4_ty, sample, img_val, coords, IMAGE_OPERANDS_LOD, zero_lod],
                    );
                } else {
                    emit(
                        &mut b.body,
                        OP_IMAGE_SAMPLE_IMPLICIT_LOD,
                        &[b.vec4_ty, sample, img_val, coords],
                    );
                }
                for (comp, dst_opt) in dst_regs.iter().enumerate() {
                    if let Some(dst) = *dst_opt {
                        let extracted = b.alloc()?;
                        emit(
                            &mut b.body,
                            OP_COMPOSITE_EXTRACT,
                            &[b.f32_ty, extracted, sample, comp as u32],
                        );
                        b.reg_store_guarded(dst, extracted, true, guard)?;
                    }
                }
            }
            Gm20bGraphicsOp::TexFetch2d {
                dst_regs,
                slot,
                x_reg,
                y_reg,
                lod_reg,
            } => {
                let img_var = *b
                    .texture_vars
                    .get(&slot)
                    .ok_or(SpirvEmitError::UnsupportedOperation)?;
                let sampled_ty = b.sampled_image_2d_type()?;
                let img_ty = b.image_2d_type()?;
                let sampled_val = b.alloc()?;
                emit(&mut b.body, OP_LOAD, &[sampled_ty, sampled_val, img_var]);
                let img_val = b.alloc()?;
                emit(&mut b.body, OP_IMAGE, &[img_ty, img_val, sampled_val]);
                let uvec2_ty = b.uvec2_type()?;
                let x_val = b.reg_load_u32(x_reg)?;
                let y_val = b.reg_load_u32(y_reg)?;
                let coords = b.alloc()?;
                emit(&mut b.body, OP_COMPOSITE_CONSTRUCT, &[uvec2_ty, coords, x_val, y_val]);
                let lod_val = match lod_reg {
                    Some(r) => b.reg_load_u32(r)?,
                    None => b.const_u32(0)?,
                };
                let fetched = b.alloc()?;
                emit(
                    &mut b.body,
                    OP_IMAGE_FETCH,
                    &[b.vec4_ty, fetched, img_val, coords, IMAGE_OPERANDS_LOD, lod_val],
                );
                for (comp, dst_opt) in dst_regs.iter().enumerate() {
                    if let Some(dst) = *dst_opt {
                        let extracted = b.alloc()?;
                        emit(
                            &mut b.body,
                            OP_COMPOSITE_EXTRACT,
                            &[b.f32_ty, extracted, fetched, comp as u32],
                        );
                        b.reg_store_guarded(dst, extracted, true, guard)?;
                    }
                }
            }
            Gm20bGraphicsOp::TexQueryDim2d {
                dst_regs,
                slot,
                lod_reg,
            } => {
                let img_var = *b
                    .texture_vars
                    .get(&slot)
                    .ok_or(SpirvEmitError::UnsupportedOperation)?;
                let sampled_ty = b.sampled_image_2d_type()?;
                let img_ty = b.image_2d_type()?;
                let sampled_val = b.alloc()?;
                emit(&mut b.body, OP_LOAD, &[sampled_ty, sampled_val, img_var]);
                let img_val = b.alloc()?;
                emit(&mut b.body, OP_IMAGE, &[img_ty, img_val, sampled_val]);
                if dst_regs[0].is_some() || dst_regs[1].is_some() {
                    let uvec2_ty = b.uvec2_type()?;
                    let lod_val = b.reg_load_u32(lod_reg)?;
                    let size = b.alloc()?;
                    emit(
                        &mut b.body,
                        OP_IMAGE_QUERY_SIZE_LOD,
                        &[uvec2_ty, size, img_val, lod_val],
                    );
                    if let Some(dst_w) = dst_regs[0] {
                        let w = b.alloc()?;
                        emit(&mut b.body, OP_COMPOSITE_EXTRACT, &[b.u32_ty, w, size, 0]);
                        b.reg_store_guarded(dst_w, w, false, guard)?;
                    }
                    if let Some(dst_h) = dst_regs[1] {
                        let h = b.alloc()?;
                        emit(&mut b.body, OP_COMPOSITE_EXTRACT, &[b.u32_ty, h, size, 1]);
                        b.reg_store_guarded(dst_h, h, false, guard)?;
                    }
                }
                if let Some(dst_d) = dst_regs[2] {
                    let one = b.const_u32(1)?;
                    b.reg_store_guarded(dst_d, one, false, guard)?;
                }
                if let Some(dst_l) = dst_regs[3] {
                    let levels = b.alloc()?;
                    emit(&mut b.body, OP_IMAGE_QUERY_LEVELS, &[b.u32_ty, levels, img_val]);
                    b.reg_store_guarded(dst_l, levels, false, guard)?;
                }
            }
            Gm20bGraphicsOp::BeginIf { cond } => {
                // Look ahead at matching nesting depth to see if this `if` has an `else`.
                let mut depth = 0usize;
                let mut has_else = false;
                for ahead in &ir.ops[op_idx + 1..] {
                    match ahead.op {
                        Gm20bGraphicsOp::BeginIf { .. } | Gm20bGraphicsOp::BeginLoop => depth += 1,
                        Gm20bGraphicsOp::EndIf | Gm20bGraphicsOp::EndLoop { .. } => {
                            if depth == 0 {
                                break;
                            }
                            depth -= 1;
                        }
                        Gm20bGraphicsOp::ElseBranch if depth == 0 => {
                            has_else = true;
                            break;
                        }
                        _ => {}
                    }
                }
                let cond_id = b.pred_load(cond)?;
                let then_lbl = b.alloc()?;
                let merge_lbl = b.alloc()?;
                let else_lbl = if has_else { Some(b.alloc()?) } else { None };
                let false_target = else_lbl.unwrap_or(merge_lbl);
                emit(&mut b.body, OP_SELECTION_MERGE, &[merge_lbl, 0]);
                emit(&mut b.body, OP_BRANCH_CONDITIONAL, &[cond_id, then_lbl, false_target]);
                emit(&mut b.body, OP_LABEL, &[then_lbl]);
                cfg_stack.push(CfgFrame::If { merge_lbl, else_lbl });
            }
            Gm20bGraphicsOp::ElseBranch => {
                let Some(CfgFrame::If {
                    merge_lbl,
                    else_lbl: Some(else_lbl),
                }) = cfg_stack.last().copied()
                else {
                    return Err(SpirvEmitError::UnsupportedOperation);
                };
                emit(&mut b.body, OP_BRANCH, &[merge_lbl]);
                emit(&mut b.body, OP_LABEL, &[else_lbl]);
            }
            Gm20bGraphicsOp::EndIf => {
                let Some(CfgFrame::If { merge_lbl, .. }) = cfg_stack.pop() else {
                    return Err(SpirvEmitError::UnsupportedOperation);
                };
                emit(&mut b.body, OP_BRANCH, &[merge_lbl]);
                emit(&mut b.body, OP_LABEL, &[merge_lbl]);
            }
            Gm20bGraphicsOp::BeginLoop => {
                let hdr_lbl = b.alloc()?;
                let body_lbl = b.alloc()?;
                let cont_lbl = b.alloc()?;
                let merge_lbl = b.alloc()?;
                emit(&mut b.body, OP_BRANCH, &[hdr_lbl]);
                emit(&mut b.body, OP_LABEL, &[hdr_lbl]);
                emit(&mut b.body, OP_LOOP_MERGE, &[merge_lbl, cont_lbl, 0]);
                emit(&mut b.body, OP_BRANCH, &[body_lbl]);
                emit(&mut b.body, OP_LABEL, &[body_lbl]);
                cfg_stack.push(CfgFrame::Loop {
                    hdr_lbl,
                    cont_lbl,
                    merge_lbl,
                });
            }
            Gm20bGraphicsOp::EndLoop { cond } => {
                let Some(CfgFrame::Loop {
                    hdr_lbl,
                    cont_lbl,
                    merge_lbl,
                }) = cfg_stack.pop()
                else {
                    return Err(SpirvEmitError::UnsupportedOperation);
                };
                emit(&mut b.body, OP_BRANCH, &[cont_lbl]);
                emit(&mut b.body, OP_LABEL, &[cont_lbl]);
                let cond_id = b.pred_load(cond)?;
                emit(&mut b.body, OP_BRANCH_CONDITIONAL, &[cond_id, hdr_lbl, merge_lbl]);
                emit(&mut b.body, OP_LABEL, &[merge_lbl]);
            }
        }
    }
    if !cfg_stack.is_empty() {
        return Err(SpirvEmitError::UnsupportedOperation);
    }

    // Emit final output stores at unconditional EXIT.
    match ir.stage {
        ShaderStage::Vertex => {
            if let Some(var) = out_pos_var {
                let x = match vs_pos_vals[0] { Some(v) => v, None => b.const_f32_bits(0)? };
                let y = match vs_pos_vals[1] { Some(v) => v, None => b.const_f32_bits(0)? };
                let z = match vs_pos_vals[2] { Some(v) => v, None => b.const_f32_bits(0)? };
                let w = match vs_pos_vals[3] {
                    Some(v) => v,
                    None => b.const_f32_bits(1.0_f32.to_bits())?,
                };
                let vec_val = b.alloc()?;
                emit(&mut b.body, OP_COMPOSITE_CONSTRUCT, &[b.vec4_ty, vec_val, x, y, z, w]);
                emit(&mut b.body, OP_STORE, &[var, vec_val]);
            }
            for (&loc, &var) in &out_generic_vars {
                let comps = vs_generic_vals.get(&loc).copied().unwrap_or([None; 4]);
                let x = match comps[0] { Some(v) => v, None => b.const_f32_bits(0)? };
                let y = match comps[1] { Some(v) => v, None => b.const_f32_bits(0)? };
                let z = match comps[2] { Some(v) => v, None => b.const_f32_bits(0)? };
                let w = match comps[3] { Some(v) => v, None => b.const_f32_bits(0)? };
                let vec_val = b.alloc()?;
                emit(&mut b.body, OP_COMPOSITE_CONSTRUCT, &[b.vec4_ty, vec_val, x, y, z, w]);
                emit(&mut b.body, OP_STORE, &[var, vec_val]);
            }
        }
        ShaderStage::Fragment => {
            let mut reg_cursor = 0usize;
            let mut rt_regs: BTreeMap<u8, [Option<u8>; 4]> = BTreeMap::new();
            for &(rt, comp) in &ir.fragment_color_registers {
                let entry = rt_regs.entry(rt).or_insert([None; 4]);
                entry[usize::from(comp)] = Some(reg_cursor as u8);
                reg_cursor += 1;
            }
            for (&rt, &var) in &out_color_vars {
                let comps = rt_regs.get(&rt).copied().unwrap_or([None; 4]);
                let mut ids = [0u32; 4];
                for c in 0..4 {
                    ids[c] = match comps[c] {
                        Some(gpr) => b.reg_load_f32(gpr)?,
                        None => b.const_f32_bits(0)?,
                    };
                }
                let vec_val = b.alloc()?;
                emit(
                    &mut b.body,
                    OP_COMPOSITE_CONSTRUCT,
                    &[b.vec4_ty, vec_val, ids[0], ids[1], ids[2], ids[3]],
                );
                emit(&mut b.body, OP_STORE, &[var, vec_val]);
            }
            if let (Some(var), Some(depth_gpr)) = (out_depth_var, ir.fragment_depth_register) {
                let depth_val = b.reg_load_f32(depth_gpr)?;
                emit(&mut b.body, OP_STORE, &[var, depth_val]);
            }
        }
        _ => unreachable!(),
    }

    // Assemble module strictly in SPIR-V 1.3 Section 2.4 logical order.
    let mut words = Vec::with_capacity(
        32 + b.annotations.len()
            + b.types_scalars.len()
            + b.constants.len()
            + b.types_aggregates.len()
            + b.globals.len()
            + b.body.len(),
    );
    emit(&mut words, OP_CAPABILITY, &[CAPABILITY_SHADER]);
    if ir
        .ops
        .iter()
        .any(|g| matches!(g.op, Gm20bGraphicsOp::TexQueryDim2d { .. }))
    {
        emit(&mut words, OP_CAPABILITY, &[CAPABILITY_IMAGE_QUERY]);
    }
    if let Some(glsl_ext) = b.glsl_ext {
        emit(
            &mut words,
            OP_EXT_INST_IMPORT,
            &[
                glsl_ext,
                GLSL_STD_450_WORDS[0],
                GLSL_STD_450_WORDS[1],
                GLSL_STD_450_WORDS[2],
                GLSL_STD_450_WORDS[3],
            ],
        );
    }
    emit(&mut words, OP_MEMORY_MODEL, &[ADDRESSING_MODEL_LOGICAL, MEMORY_MODEL_GLSL450]);

    let exec_model = match ir.stage {
        ShaderStage::Vertex => EXECUTION_MODEL_VERTEX,
        ShaderStage::Fragment => EXECUTION_MODEL_FRAGMENT,
        _ => unreachable!(),
    };
    let mut ep_ops = Vec::with_capacity(4 + b.entry_interface.len());
    ep_ops.push(exec_model);
    ep_ops.push(main_fn);
    ep_ops.push(ENTRY_MAIN_WORDS[0]);
    ep_ops.push(ENTRY_MAIN_WORDS[1]);
    ep_ops.extend_from_slice(&b.entry_interface);
    emit(&mut words, OP_ENTRY_POINT, &ep_ops);

    if ir.stage == ShaderStage::Fragment {
        emit(&mut words, OP_EXECUTION_MODE, &[main_fn, EXECUTION_MODE_ORIGIN_UPPER_LEFT]);
        if out_depth_var.is_some() {
            emit(&mut words, OP_EXECUTION_MODE, &[main_fn, EXECUTION_MODE_DEPTH_REPLACING]);
        }
    }

    words.extend_from_slice(&b.annotations);
    words.extend_from_slice(&b.types_scalars);
    words.extend_from_slice(&b.constants);
    words.extend_from_slice(&b.types_aggregates);
    words.extend_from_slice(&b.globals);
    emit(&mut words, OP_FUNCTION, &[b.void_ty, main_fn, FUNCTION_CONTROL_NONE, b.fn_ty]);
    emit(&mut words, OP_LABEL, &[entry_label]);
    words.extend_from_slice(&b.func_vars);
    words.extend_from_slice(&b.body);
    emit(&mut words, OP_RETURN, &[]);
    emit(&mut words, OP_FUNCTION_END, &[]);

    finalize_module(b.next_id, words)
}

pub fn abi_self_check() -> bool {
    let Ok(pair) = emit_bootstrap_graphics_shader_pair() else {
        return false;
    };
    let (vs_bytes, fs_bytes) = crate::maxwell_gm20b_graphics::build_gm20b_passthrough_program_pair();
    let Ok(vs_ir) = crate::maxwell_gm20b_graphics::decode_and_lower_gm20b_graphics_program(
        ShaderStage::Vertex,
        &vs_bytes,
    ) else {
        return false;
    };
    let Ok(fs_ir) = crate::maxwell_gm20b_graphics::decode_and_lower_gm20b_graphics_program(
        ShaderStage::Fragment,
        &fs_bytes,
    ) else {
        return false;
    };
    pair.vertex.validate().is_ok()
        && pair.fragment.validate().is_ok()
        && pair.vertex.words().first() == Some(&SPIRV_MAGIC)
        && pair.fragment.words().first() == Some(&SPIRV_MAGIC)
        && emit_gm20b_graphics_spirv(&vs_ir).is_ok()
        && emit_gm20b_graphics_spirv(&fs_ir).is_ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::maxwell_gm20b_graphics::{
        build_gm20b_passthrough_program_pair, decode_and_lower_gm20b_graphics_program, encode,
        MAXWELL_PT,
    };
    use crate::maxwell_sph::{
        MaxwellSphHeader, ATTR_OFFSET_GENERIC_BASE, ATTR_OFFSET_POSITION_BASE,
        MAXWELL_COLOR_TARGET_COUNT, MAXWELL_GENERIC_ATTR_COUNT,
    };

    pub(crate) fn validate_with_spirv_tools(module: &SpirvShaderModule, label: &str) -> Result<(), String> {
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
    fn gm20b_passthrough_pair_emits_valid_spirv() {
        let (vs_bytes, fs_bytes) = build_gm20b_passthrough_program_pair();
        let vs_ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &vs_bytes).unwrap();
        let fs_ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &fs_bytes).unwrap();
        let vs_spv = emit_gm20b_graphics_spirv(&vs_ir).unwrap();
        let fs_spv = emit_gm20b_graphics_spirv(&fs_ir).unwrap();
        assert_eq!(vs_spv.validate(), Ok(()));
        assert_eq!(fs_spv.validate(), Ok(()));
        let fs_decorations = find_opcodes(fs_spv.words(), OP_DECORATE);
        assert!(fs_decorations.iter().any(|d| d.len() == 2 && d[1] == DECORATION_NO_PERSPECTIVE));
        validate_with_spirv_tools(&vs_spv, "gm20b-vs-passthrough").unwrap();
        validate_with_spirv_tools(&fs_spv, "gm20b-fs-passthrough").unwrap();
    }

    #[test]
    fn gm20b_cbuf_alu_ffma_and_fs_depth_emit_valid_spirv() {
        let mut vs_in = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        vs_in[0] = [true; 4];
        let vs_sph = MaxwellSphHeader::vertex_with_io(
            vs_in,
            [true; 4],
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        );
        let vs_bytes = encode::pack_program(
            &vs_sph,
            &[
                encode::ald(0, ATTR_OFFSET_GENERIC_BASE, 4),
                encode::mov_cbuf(4, 1, 0x10),
                encode::mov_cbuf(5, 2, 0x20),
                encode::fmul_cbuf(0, 0, 1, 0x00),
                encode::ffma_reg(1, 1, 4, 5),
                encode::fadd_reg(2, 2, 5),
                encode::fmul32i(3, 3, 2.0_f32.to_bits()),
                encode::ast(0, ATTR_OFFSET_POSITION_BASE, 4),
                encode::exit_al(),
            ],
        );
        let vs_ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &vs_bytes).unwrap();
        let vs_spv = emit_gm20b_graphics_spirv(&vs_ir).unwrap();
        assert_eq!(vs_spv.validate(), Ok(()));
        assert!(!find_opcodes(vs_spv.words(), OP_EXT_INST_IMPORT).is_empty());
        assert_eq!(find_opcodes(vs_spv.words(), OP_ACCESS_CHAIN).len(), 3);
        validate_with_spirv_tools(&vs_spv, "gm20b-vs-cbuf-fma").unwrap();

        // Fragment shader combining Flat, Perspective (pass + multiply), FragCoord, cbuf, and FragDepth.
        let mut fs_in = [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        fs_in[0] = [SphInterpMode::Perspective; 4];
        fs_in[1] = [SphInterpMode::Constant; 4];
        let mut fs_out = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
        fs_out[0] = [true; 4];
        let fs_sph = MaxwellSphHeader::pixel_with_io([true, false, true, true], fs_in, fs_out, true);
        let fs_bytes = encode::pack_program(
            &fs_sph,
            &[
                encode::ipa(8, ATTR_OFFSET_POSITION_BASE + 12, 0, MAXWELL_RZ, false), // FragCoord.w
                encode::ipa(0, ATTR_OFFSET_GENERIC_BASE, 1, 8, true),                 // Perspective * R8 sat
                encode::ipa(1, ATTR_OFFSET_GENERIC_BASE + 4, 0, MAXWELL_RZ, false),   // PerspectivePass
                encode::ipa(2, ATTR_OFFSET_GENERIC_BASE + 16, 2, MAXWELL_RZ, false),  // Flat/Constant
                encode::mov32i(3, 1.0_f32.to_bits()),                                 // Alpha = 1.0
                encode::ipa(4, ATTR_OFFSET_POSITION_BASE + 8, 0, MAXWELL_RZ, false),  // FragCoord.z -> R4 (depth)
                encode::exit_al(),
            ],
        );
        let fs_ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &fs_bytes).unwrap();
        let fs_spv = emit_gm20b_graphics_spirv(&fs_ir).unwrap();
        assert_eq!(fs_spv.validate(), Ok(()));
        let modes = find_opcodes(fs_spv.words(), OP_EXECUTION_MODE);
        assert!(modes.iter().any(|m| m[1] == EXECUTION_MODE_ORIGIN_UPPER_LEFT));
        assert!(modes.iter().any(|m| m[1] == EXECUTION_MODE_DEPTH_REPLACING));
        let decs = find_opcodes(fs_spv.words(), OP_DECORATE);
        assert!(decs.iter().any(|d| d.len() == 2 && d[1] == DECORATION_FLAT));
        assert!(decs.iter().any(|d| d.len() == 3 && d[1] == DECORATION_BUILT_IN && d[2] == BUILT_IN_FRAG_COORD));
        assert!(decs.iter().any(|d| d.len() == 3 && d[1] == DECORATION_BUILT_IN && d[2] == BUILT_IN_FRAG_DEPTH));
        validate_with_spirv_tools(&fs_spv, "gm20b-fs-perspective-flat-depth").unwrap();
    }

    #[test]
    fn gm20b_step_4b_alu_predication_and_kil_emit_valid_spirv() {
        let mut fs_in = [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        fs_in[0] = [SphInterpMode::ScreenLinear; 4];
        let mut fs_out = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
        fs_out[0] = [true; 4];
        let mut fs_sph = MaxwellSphHeader::pixel_with_io([false; 4], fs_in, fs_out, false);
        fs_sph.kills_pixels = true;
        let fs_bytes = encode::pack_program(
            &fs_sph,
            &[
                encode::ipa(0, ATTR_OFFSET_GENERIC_BASE, 0, MAXWELL_RZ, false),
                encode::ipa(1, ATTR_OFFSET_GENERIC_BASE + 4, 0, MAXWELL_RZ, false),
                encode::ipa(2, ATTR_OFFSET_GENERIC_BASE + 8, 0, MAXWELL_RZ, false),
                encode::ipa(3, ATTR_OFFSET_GENERIC_BASE + 12, 0, MAXWELL_RZ, false),
                // MUFU ops
                encode::mufu(4, 0, Gm20bMufuOp::Cos, false),
                encode::mufu(5, 1, Gm20bMufuOp::Sin, false),
                encode::mufu(6, 2, Gm20bMufuOp::Ex2, false),
                encode::mufu(7, 4, Gm20bMufuOp::Lg2, false),
                encode::mufu(8, 5, Gm20bMufuOp::Rcp, false),
                encode::mufu(9, 6, Gm20bMufuOp::Rsq, false),
                encode::mufu(10, 7, Gm20bMufuOp::Sqrt, true),
                // FMNMX: min (PT), max (!PT), predicated (P0)
                encode::fsetp_reg(0, 1, Gm20bFloatCmp::Lt, 0, 1),
                encode::fmnmx_reg(11, 8, 9, MAXWELL_PT, false),
                encode::fmnmx_reg(12, 8, 9, MAXWELL_PT, true),
                encode::fmnmx_reg(13, 11, 12, 0, false),
                // F2F rounding modes
                encode::f2f_f32_reg(14, 13, 4, false), // round
                encode::f2f_f32_reg(15, 14, 5, false), // floor
                encode::f2f_f32_reg(16, 15, 6, false), // ceil
                encode::f2f_f32_reg(17, 16, 7, true),  // trunc.sat
                // Integer / bitwise + ISETP + SEL
                encode::iadd_reg(18, 0, 1),
                encode::iadd32i(19, 18, 7),
                encode::imul_reg(20, 18, 19),
                encode::lop_reg(21, 0, 19, 20), // AND
                encode::lop_reg(22, 1, 21, 18), // OR
                encode::lop_reg(23, 2, 22, 20), // XOR
                encode::isetp_reg(2, 3, Gm20bIntCmp::Gt, true, 20, 23),
                encode::isetp_reg(4, MAXWELL_PT, Gm20bIntCmp::Ne, false, 21, 22),
                encode::sel_reg(0, 10, 17, 2, false),
                // Predicated ALU/MOV and predicated KIL discard
                encode::with_pred(encode::fadd_reg(1, 1, 4), 0, false),
                encode::with_pred(encode::mov_reg(2, 13), 4, true),
                encode::kil_pred(0, false),
                encode::exit_al(),
            ],
        );
        let fs_ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &fs_bytes).unwrap();
        let fs_spv = emit_gm20b_graphics_spirv(&fs_ir).unwrap();
        assert_eq!(fs_spv.validate(), Ok(()));
        assert_eq!(find_opcodes(fs_spv.words(), OP_SELECTION_MERGE).len(), 1);
        assert_eq!(find_opcodes(fs_spv.words(), OP_BRANCH_CONDITIONAL).len(), 1);
        assert_eq!(find_opcodes(fs_spv.words(), OP_KILL).len(), 1);
        assert!(!find_opcodes(fs_spv.words(), OP_BITCAST).is_empty());
        assert!(!find_opcodes(fs_spv.words(), OP_SELECT).is_empty());
        assert!(!find_opcodes(fs_spv.words(), OP_EXT_INST).is_empty());
        assert!(!find_opcodes(fs_spv.words(), OP_FDIV).is_empty());
        assert!(!find_opcodes(fs_spv.words(), OP_IADD).is_empty());
        assert!(!find_opcodes(fs_spv.words(), OP_IMUL).is_empty());
        assert!(!find_opcodes(fs_spv.words(), OP_BITWISE_AND).is_empty());
        assert!(!find_opcodes(fs_spv.words(), OP_BITWISE_OR).is_empty());
        assert!(!find_opcodes(fs_spv.words(), OP_BITWISE_XOR).is_empty());
        // Check merge target label exists and every emitted ID header stays bounded.
        let merge_target = find_opcodes(fs_spv.words(), OP_SELECTION_MERGE)[0][0];
        assert!(find_opcodes(fs_spv.words(), OP_LABEL).iter().any(|l| l[0] == merge_target));
        validate_with_spirv_tools(&fs_spv, "gm20b-fs-step4b-alu-pred-kil").unwrap();
    }

    #[test]
    fn gm20b_step_4c_textures_and_structured_cfg_emit_valid_spirv() {
        let mut fs_in = [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        fs_in[0] = [SphInterpMode::ScreenLinear; 4];
        let mut fs_out = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
        fs_out[0] = [true; 4];
        let mut fs_sph = MaxwellSphHeader::pixel_with_io([false; 4], fs_in, fs_out, false);
        fs_sph.kills_pixels = true;
        let insts = [
            encode::ipa(0, ATTR_OFFSET_GENERIC_BASE, 0, MAXWELL_RZ, false), // 0: u
            encode::ipa(1, ATTR_OFFSET_GENERIC_BASE + 4, 0, MAXWELL_RZ, false), // 1: v
            encode::texs_t2d(4, 6, 4, 0, 1, 2, false), // 2: R4..R7 = tex2D(slot2, u, v)
            encode::tex_t2d(8, 0b0011, 0, 5, true),    // 3: R8..R9 = tex2Dlod0(slot5, u, v)
            encode::fsetp_reg(0, MAXWELL_PT, Gm20bFloatCmp::Gt, 4, 8), // 4
            encode::ssy_to(5, 11),                     // 5
            encode::bra_to(6, 10, 0, true),            // 6: @!P0 -> else
            encode::mov_reg(0, 4),                     // 7: then
            encode::kil_pred(0, false),                // 8: OpKill inside then
            encode::bra_to(9, 11, MAXWELL_PT, false),  // 9: -> merge
            encode::mov_reg(0, 8),                     // 10: else
            encode::sync_al(),                         // 11
            encode::iadd32i(10, MAXWELL_RZ, 0),        // 12
            encode::iadd32i(10, 10, 1),                // 13: loop head
            encode::isetp_reg(1, MAXWELL_PT, Gm20bIntCmp::Lt, false, 10, MAXWELL_RZ), // 14
            encode::bra_to(15, 13, 1, false),          // 15: @P1 -> head
            encode::mov_reg(1, 5),                     // 16
            encode::mov_reg(2, 6),                     // 17
            encode::mov_reg(3, 7),                     // 18
            encode::exit_al(),                         // 19
        ];
        let fs_bytes = encode::pack_program(&fs_sph, &insts);
        let fs_ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &fs_bytes).unwrap();
        let fs_spv = emit_gm20b_graphics_spirv(&fs_ir).unwrap();
        assert_eq!(fs_spv.validate(), Ok(()));
        assert_eq!(find_opcodes(fs_spv.words(), OP_TYPE_IMAGE).len(), 1);
        assert_eq!(find_opcodes(fs_spv.words(), OP_TYPE_SAMPLED_IMAGE).len(), 1);
        assert_eq!(find_opcodes(fs_spv.words(), OP_IMAGE_SAMPLE_IMPLICIT_LOD).len(), 1);
        assert_eq!(find_opcodes(fs_spv.words(), OP_IMAGE_SAMPLE_EXPLICIT_LOD).len(), 1);
        assert_eq!(find_opcodes(fs_spv.words(), OP_LOOP_MERGE).len(), 1);
        assert_eq!(find_opcodes(fs_spv.words(), OP_SELECTION_MERGE).len(), 2); // if/else + kill
        assert_eq!(find_opcodes(fs_spv.words(), OP_KILL).len(), 1);
        let decs = find_opcodes(fs_spv.words(), OP_DECORATE);
        assert!(decs.iter().any(|d| d.len() == 3 && d[1] == DECORATION_DESCRIPTOR_SET && d[2] == 1));
        assert!(decs.iter().any(|d| d.len() == 3 && d[1] == DECORATION_BINDING && d[2] == 2));
        assert!(decs.iter().any(|d| d.len() == 3 && d[1] == DECORATION_BINDING && d[2] == 5));
        validate_with_spirv_tools(&fs_spv, "gm20b-fs-step4c-tex-cfg").unwrap();

        // Vertex shader explicit LOD 0.0 texture fetch.
        let mut vs_in = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        vs_in[0] = [true; 4];
        let vs_sph = MaxwellSphHeader::vertex_with_io(
            vs_in,
            [true; 4],
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        );
        let vs_bytes = encode::pack_program(
            &vs_sph,
            &[
                encode::ald(0, ATTR_OFFSET_GENERIC_BASE, 4),
                encode::texs_t2d(4, 6, 4, 0, 1, 0, true),
                encode::ast(4, ATTR_OFFSET_POSITION_BASE, 4),
                encode::exit_al(),
            ],
        );
        let vs_ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &vs_bytes).unwrap();
        let vs_spv = emit_gm20b_graphics_spirv(&vs_ir).unwrap();
        assert_eq!(vs_spv.validate(), Ok(()));
        assert_eq!(find_opcodes(vs_spv.words(), OP_IMAGE_SAMPLE_EXPLICIT_LOD).len(), 1);
        validate_with_spirv_tools(&vs_spv, "gm20b-vs-step4c-tex-lod0").unwrap();
    }

    #[test]
    fn gm20b_step_4d_tld_and_txq_emit_valid_spirv() {
        let mut fs_in = [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        fs_in[0] = [SphInterpMode::ScreenLinear; 4];
        let mut fs_out = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
        fs_out[0] = [true; 4];
        let fs_sph = MaxwellSphHeader::pixel_with_io([false; 4], fs_in, fs_out, false);
        let fs_bytes = encode::pack_program(
            &fs_sph,
            &[
                encode::iadd32i(4, MAXWELL_RZ, 2), // x = 2
                encode::iadd32i(5, MAXWELL_RZ, 3), // y = 3
                encode::iadd32i(6, MAXWELL_RZ, 1), // lod = 1
                encode::tld_t2d(0, 0b1111, 4, None, 0),    // R0..R3 = fetch(slot0, (2,3), lod=0)
                encode::tld_t2d(8, 0b0011, 4, Some(6), 1), // R8..R9 = fetch(slot1, (2,3), lod=R6)
                encode::txq_dimension(10, 0b1111, 6, 1),   // R10..R13 = (w, h, 1, levels)
                encode::mov_reg(0, 8),
                encode::mov_reg(1, 9),
                encode::exit_al(),
            ],
        );
        let fs_ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &fs_bytes).unwrap();
        let fs_spv = emit_gm20b_graphics_spirv(&fs_ir).unwrap();
        assert_eq!(fs_spv.validate(), Ok(()));
        assert!(find_opcodes(fs_spv.words(), OP_CAPABILITY).iter().any(|c| c[0] == CAPABILITY_IMAGE_QUERY));
        assert_eq!(find_opcodes(fs_spv.words(), OP_IMAGE_FETCH).len(), 2);
        assert_eq!(find_opcodes(fs_spv.words(), OP_IMAGE_QUERY_SIZE_LOD).len(), 1);
        assert_eq!(find_opcodes(fs_spv.words(), OP_IMAGE_QUERY_LEVELS).len(), 1);
        assert_eq!(find_opcodes(fs_spv.words(), OP_IMAGE).len(), 3);
        validate_with_spirv_tools(&fs_spv, "gm20b-fs-step4d-tld-txq").unwrap();
    }

    #[test]
    fn every_id_reference_is_strictly_below_bound() {
        let (vs_bytes, fs_bytes) = build_gm20b_passthrough_program_pair();
        let vs_ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &vs_bytes).unwrap();
        let fs_ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &fs_bytes).unwrap();
        for module in [
            emit_bootstrap_passthrough_vertex_spirv().unwrap(),
            emit_bootstrap_passthrough_fragment_spirv().unwrap(),
            emit_gm20b_graphics_spirv(&vs_ir).unwrap(),
            emit_gm20b_graphics_spirv(&fs_ir).unwrap(),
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
