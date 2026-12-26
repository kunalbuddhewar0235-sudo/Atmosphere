//! Pure-Rust SPIR-V 1.3 vertex and fragment shader emitter for the Switch-style
//! batched SDF 2D Vulkan UI renderer.
//!
//! Zero external compilers (`glslangValidator`/`naga`) and zero `Cargo.lock`
//! dependencies are required.
//!
//! Vertex layout (binding 0, stride 64 bytes, 6 vertices per quad):
//!   location 0: vec2<f32> clip-space NDC position
//!   location 1: vec2<f32> quad-local pixel position centered at (0, 0)
//!   location 2: vec4<f32> RGBA color (straight alpha)
//!   location 3: vec4<f32> (half_w, half_h, radius_px, stroke_px)
//!   location 4: vec4<f32> (shape_kind, param0, param1, param2)
//!
//! Supported `shape_kind` values:
//!   0.0 = Rounded rectangle (fill when stroke <= 0, border ring when stroke > 0)
//!   1.0 = Circle/disc (param2 > 0.5) or rounded-cap arc around -Y
//!         (param0 = sin(half_angle), param1 = cos(half_angle))
//!   2.0 = Capsule line segment from (-param0, -param1) to (+param0, +param1)
//!         with total width stroke_px
//!   3.0 = Soft shadow / outer glow rounded rect with falloff width param0
//!   4.0 = Exact 1-quad 5x7 monochrome glyph bitmap
//!         (param0 = rows 0..2 packed 15-bit, param1 = rows 3..5 packed 15-bit,
//!          param2 = row 6 packed 5-bit)

const SPIRV_MAGIC: u32 = 0x0723_0203;
const SPIRV_VERSION_1_3: u32 = 0x0001_0300;
const SPIRV_GENERATOR: u32 = 0x5045_5549;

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
const OP_CONVERT_F_TO_S: u16 = 110;
const OP_FNEGATE: u16 = 127;
const OP_FADD: u16 = 129;
const OP_ISUB: u16 = 130;
const OP_FSUB: u16 = 131;
const OP_IMUL: u16 = 132;
const OP_FMUL: u16 = 133;
const OP_FDIV: u16 = 136;
const OP_DOT: u16 = 148;
const OP_LOGICAL_AND: u16 = 167;
const OP_SELECT: u16 = 169;
const OP_INOT_EQUAL: u16 = 171;
const OP_SGREATER_THAN_EQUAL: u16 = 175;
const OP_SLESS_THAN: u16 = 177;
const OP_FORD_EQUAL: u16 = 180;
const OP_FORD_GREATER_THAN: u16 = 186;
const OP_FORD_LESS_THAN_EQUAL: u16 = 188;
const OP_SHIFT_RIGHT_LOGICAL: u16 = 194;
const OP_BITWISE_AND: u16 = 199;
const OP_LABEL: u16 = 248;
const OP_RETURN: u16 = 253;

const CAPABILITY_SHADER: u32 = 1;
const ADDRESSING_LOGICAL: u32 = 0;
const MEMORY_MODEL_GLSL450: u32 = 1;
const EXECUTION_MODEL_VERTEX: u32 = 0;
const EXECUTION_MODEL_FRAGMENT: u32 = 4;
const EXECUTION_MODE_ORIGIN_UPPER_LEFT: u32 = 7;
const STORAGE_INPUT: u32 = 1;
const STORAGE_OUTPUT: u32 = 3;
const DECORATION_BUILTIN: u32 = 11;
const DECORATION_LOCATION: u32 = 30;
const BUILTIN_POSITION: u32 = 0;

// GLSL.std.450 instruction numbers
const GLSL_FABS: u32 = 4;
const GLSL_FLOOR: u32 = 8;
const GLSL_FMIN: u32 = 37;
const GLSL_FMAX: u32 = 40;
const GLSL_FCLAMP: u32 = 43;
const GLSL_SMOOTHSTEP: u32 = 49;
const GLSL_LENGTH: u32 = 66;

struct SpvBuilder {
    next_id: u32,
    header_caps: Vec<u32>,
    entry_and_modes: Vec<u32>,
    decorations: Vec<u32>,
    types_consts_vars: Vec<u32>,
    body: Vec<u32>,
}

impl SpvBuilder {
    fn new() -> Self {
        Self {
            next_id: 1,
            header_caps: Vec::new(),
            entry_and_modes: Vec::new(),
            decorations: Vec::new(),
            types_consts_vars: Vec::new(),
            body: Vec::new(),
        }
    }

    fn alloc(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn push_inst(target: &mut Vec<u32>, opcode: u16, operands: &[u32]) {
        let word_count = (operands.len() + 1) as u32;
        target.push((word_count << 16) | u32::from(opcode));
        target.extend_from_slice(operands);
    }

    fn push_string_words(words: &mut Vec<u32>, s: &str) {
        let bytes = s.as_bytes();
        let total = bytes.len() + 1;
        let word_count = total.div_ceil(4);
        for w in 0..word_count {
            let mut word = [0u8; 4];
            for b in 0..4 {
                let idx = w * 4 + b;
                if idx < bytes.len() {
                    word[b] = bytes[idx];
                }
            }
            words.push(u32::from_le_bytes(word));
        }
    }

    fn decorate(&mut self, target: u32, decoration: u32, operand: u32) {
        Self::push_inst(&mut self.decorations, OP_DECORATE, &[target, decoration, operand]);
    }

    fn type_void(&mut self) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.types_consts_vars, OP_TYPE_VOID, &[id]);
        id
    }

    fn type_bool(&mut self) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.types_consts_vars, OP_TYPE_BOOL, &[id]);
        id
    }

    fn type_int(&mut self, width: u32, signed: u32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.types_consts_vars, OP_TYPE_INT, &[id, width, signed]);
        id
    }

    fn type_float(&mut self, width: u32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.types_consts_vars, OP_TYPE_FLOAT, &[id, width]);
        id
    }

    fn type_vec(&mut self, comp: u32, count: u32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.types_consts_vars, OP_TYPE_VECTOR, &[id, comp, count]);
        id
    }

    fn type_ptr(&mut self, storage: u32, pointee: u32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.types_consts_vars, OP_TYPE_POINTER, &[id, storage, pointee]);
        id
    }

    fn type_fn(&mut self, ret: u32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.types_consts_vars, OP_TYPE_FUNCTION, &[id, ret]);
        id
    }

    fn const_f32(&mut self, ty: u32, val: f32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.types_consts_vars, OP_CONSTANT, &[ty, id, val.to_bits()]);
        id
    }

    fn const_i32(&mut self, ty: u32, val: i32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.types_consts_vars, OP_CONSTANT, &[ty, id, val as u32]);
        id
    }

    fn variable(&mut self, ptr_ty: u32, storage: u32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.types_consts_vars, OP_VARIABLE, &[ptr_ty, id, storage]);
        id
    }

    fn load(&mut self, ty: u32, ptr: u32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.body, OP_LOAD, &[ty, id, ptr]);
        id
    }

    fn store(&mut self, ptr: u32, val: u32) {
        Self::push_inst(&mut self.body, OP_STORE, &[ptr, val]);
    }

    fn extract(&mut self, ty: u32, composite: u32, idx: u32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.body, OP_COMPOSITE_EXTRACT, &[ty, id, composite, idx]);
        id
    }

    fn vec2(&mut self, ty: u32, x: u32, y: u32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &[ty, id, x, y]);
        id
    }

    fn vec4(&mut self, ty: u32, x: u32, y: u32, z: u32, w: u32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.body, OP_COMPOSITE_CONSTRUCT, &[ty, id, x, y, z, w]);
        id
    }

    fn op1(&mut self, opcode: u16, ty: u32, a: u32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.body, opcode, &[ty, id, a]);
        id
    }

    fn op2(&mut self, opcode: u16, ty: u32, a: u32, b: u32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.body, opcode, &[ty, id, a, b]);
        id
    }

    fn select(&mut self, ty: u32, cond: u32, a: u32, b: u32) -> u32 {
        let id = self.alloc();
        Self::push_inst(&mut self.body, OP_SELECT, &[ty, id, cond, a, b]);
        id
    }

    fn glsl(&mut self, ty: u32, glsl_set: u32, inst: u32, args: &[u32]) -> u32 {
        let id = self.alloc();
        let mut ops = Vec::with_capacity(4 + args.len());
        ops.push(ty);
        ops.push(id);
        ops.push(glsl_set);
        ops.push(inst);
        ops.extend_from_slice(args);
        Self::push_inst(&mut self.body, OP_EXT_INST, &ops);
        id
    }

    fn finish(self) -> Vec<u32> {
        let total = 5
            + self.header_caps.len()
            + self.entry_and_modes.len()
            + self.decorations.len()
            + self.types_consts_vars.len()
            + self.body.len();
        let mut out = Vec::with_capacity(total);
        out.push(SPIRV_MAGIC);
        out.push(SPIRV_VERSION_1_3);
        out.push(SPIRV_GENERATOR);
        out.push(self.next_id);
        out.push(0);
        out.extend_from_slice(&self.header_caps);
        out.extend_from_slice(&self.entry_and_modes);
        out.extend_from_slice(&self.decorations);
        out.extend_from_slice(&self.types_consts_vars);
        out.extend_from_slice(&self.body);
        out
    }
}

/// Emit the SPIR-V 1.3 vertex shader for the batched SDF Switch UI.
pub fn emit_switch_ui_vert_spv() -> Vec<u32> {
    let mut b = SpvBuilder::new();
    SpvBuilder::push_inst(&mut b.header_caps, OP_CAPABILITY, &[CAPABILITY_SHADER]);
    SpvBuilder::push_inst(
        &mut b.header_caps,
        OP_MEMORY_MODEL,
        &[ADDRESSING_LOGICAL, MEMORY_MODEL_GLSL450],
    );

    let t_void = b.type_void();
    let t_f32 = b.type_float(32);
    let t_vec2 = b.type_vec(t_f32, 2);
    let t_vec4 = b.type_vec(t_f32, 4);
    let t_in_v2 = b.type_ptr(STORAGE_INPUT, t_vec2);
    let t_in_v4 = b.type_ptr(STORAGE_INPUT, t_vec4);
    let t_out_v2 = b.type_ptr(STORAGE_OUTPUT, t_vec2);
    let t_out_v4 = b.type_ptr(STORAGE_OUTPUT, t_vec4);
    let t_fn = b.type_fn(t_void);

    let c_0 = b.const_f32(t_f32, 0.0);
    let c_1 = b.const_f32(t_f32, 1.0);

    let in_pos = b.variable(t_in_v2, STORAGE_INPUT);
    let in_local = b.variable(t_in_v2, STORAGE_INPUT);
    let in_color = b.variable(t_in_v4, STORAGE_INPUT);
    let in_rect = b.variable(t_in_v4, STORAGE_INPUT);
    let in_params = b.variable(t_in_v4, STORAGE_INPUT);

    let out_pos = b.variable(t_out_v4, STORAGE_OUTPUT);
    let out_local = b.variable(t_out_v2, STORAGE_OUTPUT);
    let out_color = b.variable(t_out_v4, STORAGE_OUTPUT);
    let out_rect = b.variable(t_out_v4, STORAGE_OUTPUT);
    let out_params = b.variable(t_out_v4, STORAGE_OUTPUT);

    b.decorate(in_pos, DECORATION_LOCATION, 0);
    b.decorate(in_local, DECORATION_LOCATION, 1);
    b.decorate(in_color, DECORATION_LOCATION, 2);
    b.decorate(in_rect, DECORATION_LOCATION, 3);
    b.decorate(in_params, DECORATION_LOCATION, 4);

    b.decorate(out_pos, DECORATION_BUILTIN, BUILTIN_POSITION);
    b.decorate(out_local, DECORATION_LOCATION, 0);
    b.decorate(out_color, DECORATION_LOCATION, 1);
    b.decorate(out_rect, DECORATION_LOCATION, 2);
    b.decorate(out_params, DECORATION_LOCATION, 3);

    let fn_main = b.alloc();
    let mut entry = vec![EXECUTION_MODEL_VERTEX, fn_main];
    SpvBuilder::push_string_words(&mut entry, "main");
    entry.extend_from_slice(&[
        in_pos, in_local, in_color, in_rect, in_params,
        out_pos, out_local, out_color, out_rect, out_params,
    ]);
    SpvBuilder::push_inst(&mut b.entry_and_modes, OP_ENTRY_POINT, &entry);

    SpvBuilder::push_inst(&mut b.body, OP_FUNCTION, &[t_void, fn_main, 0, t_fn]);
    let entry_lbl = b.alloc();
    SpvBuilder::push_inst(&mut b.body, OP_LABEL, &[entry_lbl]);

    let pos = b.load(t_vec2, in_pos);
    let px = b.extract(t_f32, pos, 0);
    let py = b.extract(t_f32, pos, 1);
    let clip = b.vec4(t_vec4, px, py, c_0, c_1);
    b.store(out_pos, clip);

    let v_local = b.load(t_vec2, in_local);
    let v_color = b.load(t_vec4, in_color);
    let v_rect = b.load(t_vec4, in_rect);
    let v_params = b.load(t_vec4, in_params);
    b.store(out_local, v_local);
    b.store(out_color, v_color);
    b.store(out_rect, v_rect);
    b.store(out_params, v_params);

    SpvBuilder::push_inst(&mut b.body, OP_RETURN, &[]);
    SpvBuilder::push_inst(&mut b.body, OP_FUNCTION_END, &[]);
    b.finish()
}

/// Emit the SPIR-V 1.3 branchless SDF fragment shader for the batched Switch UI.
pub fn emit_switch_ui_frag_spv() -> Vec<u32> {
    let mut b = SpvBuilder::new();
    SpvBuilder::push_inst(&mut b.header_caps, OP_CAPABILITY, &[CAPABILITY_SHADER]);
    let glsl_set = b.alloc();
    let mut ext_ops = vec![glsl_set];
    SpvBuilder::push_string_words(&mut ext_ops, "GLSL.std.450");
    SpvBuilder::push_inst(&mut b.header_caps, OP_EXT_INST_IMPORT, &ext_ops);
    SpvBuilder::push_inst(
        &mut b.header_caps,
        OP_MEMORY_MODEL,
        &[ADDRESSING_LOGICAL, MEMORY_MODEL_GLSL450],
    );

    let t_void = b.type_void();
    let t_bool = b.type_bool();
    let t_i32 = b.type_int(32, 1);
    let t_f32 = b.type_float(32);
    let t_vec2 = b.type_vec(t_f32, 2);
    let t_vec4 = b.type_vec(t_f32, 4);
    let t_in_v2 = b.type_ptr(STORAGE_INPUT, t_vec2);
    let t_in_v4 = b.type_ptr(STORAGE_INPUT, t_vec4);
    let t_out_v4 = b.type_ptr(STORAGE_OUTPUT, t_vec4);
    let t_fn = b.type_fn(t_void);

    let c_0 = b.const_f32(t_f32, 0.0);
    let c_05 = b.const_f32(t_f32, 0.5);
    let c_1 = b.const_f32(t_f32, 1.0);
    let c_2 = b.const_f32(t_f32, 2.0);
    let c_3 = b.const_f32(t_f32, 3.0);
    let c_4 = b.const_f32(t_f32, 4.0);
    let c_5 = b.const_f32(t_f32, 5.0);
    let c_7 = b.const_f32(t_f32, 7.0);
    let c_aa = b.const_f32(t_f32, 0.75);
    let c_neg_aa = b.const_f32(t_f32, -0.75);
    let c_eps = b.const_f32(t_f32, 0.0001);

    let ci_0 = b.const_i32(t_i32, 0);
    let ci_1 = b.const_i32(t_i32, 1);
    let ci_3 = b.const_i32(t_i32, 3);
    let ci_4 = b.const_i32(t_i32, 4);
    let ci_5 = b.const_i32(t_i32, 5);
    let ci_6 = b.const_i32(t_i32, 6);
    let ci_7 = b.const_i32(t_i32, 7);
    let ci_31 = b.const_i32(t_i32, 31);

    let in_local = b.variable(t_in_v2, STORAGE_INPUT);
    let in_color = b.variable(t_in_v4, STORAGE_INPUT);
    let in_rect = b.variable(t_in_v4, STORAGE_INPUT);
    let in_params = b.variable(t_in_v4, STORAGE_INPUT);
    let out_color = b.variable(t_out_v4, STORAGE_OUTPUT);

    b.decorate(in_local, DECORATION_LOCATION, 0);
    b.decorate(in_color, DECORATION_LOCATION, 1);
    b.decorate(in_rect, DECORATION_LOCATION, 2);
    b.decorate(in_params, DECORATION_LOCATION, 3);
    b.decorate(out_color, DECORATION_LOCATION, 0);

    let fn_main = b.alloc();
    let mut entry = vec![EXECUTION_MODEL_FRAGMENT, fn_main];
    SpvBuilder::push_string_words(&mut entry, "main");
    entry.extend_from_slice(&[in_local, in_color, in_rect, in_params, out_color]);
    SpvBuilder::push_inst(&mut b.entry_and_modes, OP_ENTRY_POINT, &entry);
    SpvBuilder::push_inst(
        &mut b.entry_and_modes,
        OP_EXECUTION_MODE,
        &[fn_main, EXECUTION_MODE_ORIGIN_UPPER_LEFT],
    );

    SpvBuilder::push_inst(&mut b.body, OP_FUNCTION, &[t_void, fn_main, 0, t_fn]);
    let entry_lbl = b.alloc();
    SpvBuilder::push_inst(&mut b.body, OP_LABEL, &[entry_lbl]);

    let local = b.load(t_vec2, in_local);
    let color = b.load(t_vec4, in_color);
    let rect = b.load(t_vec4, in_rect);
    let params = b.load(t_vec4, in_params);

    let lx = b.extract(t_f32, local, 0);
    let ly = b.extract(t_f32, local, 1);
    let hw = b.extract(t_f32, rect, 0);
    let hh = b.extract(t_f32, rect, 1);
    let radius = b.extract(t_f32, rect, 2);
    let stroke = b.extract(t_f32, rect, 3);
    let kind = b.extract(t_f32, params, 0);
    let p0 = b.extract(t_f32, params, 1);
    let p1 = b.extract(t_f32, params, 2);
    let p2 = b.extract(t_f32, params, 3);

    // Common absolute coords and half-stroke
    let ax = b.glsl(t_f32, glsl_set, GLSL_FABS, &[lx]);
    let ay = b.glsl(t_f32, glsl_set, GLSL_FABS, &[ly]);
    let half_stroke = b.op2(OP_FMUL, t_f32, stroke, c_05);
    let has_stroke = b.op2(OP_FORD_GREATER_THAN, t_bool, stroke, c_0);

    // --- Shape 0 & 3: Rounded rectangle SDF ---
    let inner_x = b.op2(OP_FSUB, t_f32, hw, radius);
    let inner_y = b.op2(OP_FSUB, t_f32, hh, radius);
    let qx = b.op2(OP_FSUB, t_f32, ax, inner_x);
    let qy = b.op2(OP_FSUB, t_f32, ay, inner_y);
    let mqx = b.glsl(t_f32, glsl_set, GLSL_FMAX, &[qx, c_0]);
    let mqy = b.glsl(t_f32, glsl_set, GLSL_FMAX, &[qy, c_0]);
    let mq_vec = b.vec2(t_vec2, mqx, mqy);
    let out_dist = b.glsl(t_f32, glsl_set, GLSL_LENGTH, &[mq_vec]);
    let max_q = b.glsl(t_f32, glsl_set, GLSL_FMAX, &[qx, qy]);
    let in_dist = b.glsl(t_f32, glsl_set, GLSL_FMIN, &[max_q, c_0]);
    let d_rect_raw = b.op2(OP_FADD, t_f32, out_dist, in_dist);
    let d_rect_fill = b.op2(OP_FSUB, t_f32, d_rect_raw, radius);
    let abs_d_rect = b.glsl(t_f32, glsl_set, GLSL_FABS, &[d_rect_fill]);
    let d_rect_ring = b.op2(OP_FSUB, t_f32, abs_d_rect, half_stroke);
    let d_rect = b.select(t_f32, has_stroke, d_rect_ring, d_rect_fill);
    let ss_rect = b.glsl(t_f32, glsl_set, GLSL_SMOOTHSTEP, &[c_neg_aa, c_aa, d_rect]);
    let a_rect = b.op2(OP_FSUB, t_f32, c_1, ss_rect);

    // Shape 3: Soft shadow / outer glow rounded rect (falloff width = max(p0, 0.5))
    let glow_w = b.glsl(t_f32, glsl_set, GLSL_FMAX, &[p0, c_05]);
    let neg_glow_w = b.op1(OP_FNEGATE, t_f32, glow_w);
    let ss_glow = b.glsl(t_f32, glsl_set, GLSL_SMOOTHSTEP, &[neg_glow_w, glow_w, d_rect_fill]);
    let a_glow = b.op2(OP_FSUB, t_f32, c_1, ss_glow);

    // --- Shape 1: Circle / disc or rounded-cap arc centered around -Y ---
    let len_p = b.glsl(t_f32, glsl_set, GLSL_LENGTH, &[local]);
    let ny = b.op1(OP_FNEGATE, t_f32, ly);
    let lhs_arc = b.op2(OP_FMUL, t_f32, ax, p1); // ax * cos_a
    let rhs_arc = b.op2(OP_FMUL, t_f32, ny, p0); // ny * sin_a
    let in_sector = b.op2(OP_FORD_LESS_THAN_EQUAL, t_bool, lhs_arc, rhs_arc);
    let d_arc_mid = b.op2(OP_FSUB, t_f32, len_p, radius);
    let d_arc_mid_abs = b.glsl(t_f32, glsl_set, GLSL_FABS, &[d_arc_mid]);
    let cap_x = b.op2(OP_FMUL, t_f32, radius, p0);
    let neg_r = b.op1(OP_FNEGATE, t_f32, radius);
    let cap_y = b.op2(OP_FMUL, t_f32, neg_r, p1);
    let dx_cap = b.op2(OP_FSUB, t_f32, ax, cap_x);
    let dy_cap = b.op2(OP_FSUB, t_f32, ly, cap_y);
    let cap_vec = b.vec2(t_vec2, dx_cap, dy_cap);
    let d_cap = b.glsl(t_f32, glsl_set, GLSL_LENGTH, &[cap_vec]);
    let d_arc_open = b.select(t_f32, in_sector, d_arc_mid_abs, d_cap);
    let d_arc_stroke = b.op2(OP_FSUB, t_f32, d_arc_open, half_stroke);
    let d_circle_ring = b.op2(OP_FSUB, t_f32, d_arc_mid_abs, half_stroke);
    let d_circle = b.select(t_f32, has_stroke, d_circle_ring, d_arc_mid);
    let is_full_circle = b.op2(OP_FORD_GREATER_THAN, t_bool, p2, c_05);
    let d_shape1 = b.select(t_f32, is_full_circle, d_circle, d_arc_stroke);
    let ss_arc = b.glsl(t_f32, glsl_set, GLSL_SMOOTHSTEP, &[c_neg_aa, c_aa, d_shape1]);
    let a_arc = b.op2(OP_FSUB, t_f32, c_1, ss_arc);

    // --- Shape 2: Capsule line segment from (-p0, -p1) to (+p0, +p1) ---
    let d_vec = b.vec2(t_vec2, p0, p1);
    let pax = b.op2(OP_FADD, t_f32, lx, p0);
    let pay = b.op2(OP_FADD, t_f32, ly, p1);
    let pa = b.vec2(t_vec2, pax, pay);
    let bax = b.op2(OP_FMUL, t_f32, p0, c_2);
    let bay = b.op2(OP_FMUL, t_f32, p1, c_2);
    let ba = b.vec2(t_vec2, bax, bay);
    let dot_pa_ba = b.op2(OP_DOT, t_f32, pa, ba);
    let dot_ba_ba = b.op2(OP_DOT, t_f32, ba, ba);
    let safe_denom = b.glsl(t_f32, glsl_set, GLSL_FMAX, &[dot_ba_ba, c_eps]);
    let h_raw = b.op2(OP_FDIV, t_f32, dot_pa_ba, safe_denom);
    let h = b.glsl(t_f32, glsl_set, GLSL_FCLAMP, &[h_raw, c_0, c_1]);
    let h_bax = b.op2(OP_FMUL, t_f32, bax, h);
    let h_bay = b.op2(OP_FMUL, t_f32, bay, h);
    let rx = b.op2(OP_FSUB, t_f32, pax, h_bax);
    let ry = b.op2(OP_FSUB, t_f32, pay, h_bay);
    let r_vec = b.vec2(t_vec2, rx, ry);
    let seg_len = b.glsl(t_f32, glsl_set, GLSL_LENGTH, &[r_vec]);
    let d_seg = b.op2(OP_FSUB, t_f32, seg_len, half_stroke);
    let ss_seg = b.glsl(t_f32, glsl_set, GLSL_SMOOTHSTEP, &[c_neg_aa, c_aa, d_seg]);
    let a_seg = b.op2(OP_FSUB, t_f32, c_1, ss_seg);
    let _ = d_vec;

    // --- Shape 4: Exact 1-quad 5x7 monochrome glyph bitmap ---
    let hw2 = b.op2(OP_FMUL, t_f32, hw, c_2);
    let hh2 = b.op2(OP_FMUL, t_f32, hh, c_2);
    let w_total = b.glsl(t_f32, glsl_set, GLSL_FMAX, &[hw2, c_1]);
    let h_total = b.glsl(t_f32, glsl_set, GLSL_FMAX, &[hh2, c_1]);
    let u_num = b.op2(OP_FADD, t_f32, lx, hw);
    let v_num = b.op2(OP_FADD, t_f32, ly, hh);
    let u = b.op2(OP_FDIV, t_f32, u_num, w_total);
    let v = b.op2(OP_FDIV, t_f32, v_num, h_total);
    let u5 = b.op2(OP_FMUL, t_f32, u, c_5);
    let v7 = b.op2(OP_FMUL, t_f32, v, c_7);
    let uf = b.glsl(t_f32, glsl_set, GLSL_FLOOR, &[u5]);
    let vf = b.glsl(t_f32, glsl_set, GLSL_FLOOR, &[v7]);
    let uf_pos = b.glsl(t_f32, glsl_set, GLSL_FMAX, &[uf, c_0]);
    let vf_pos = b.glsl(t_f32, glsl_set, GLSL_FMAX, &[vf, c_0]);
    let col = b.op1(OP_CONVERT_F_TO_S, t_i32, uf_pos);
    let row = b.op1(OP_CONVERT_F_TO_S, t_i32, vf_pos);
    let col_ge0 = b.op2(OP_SGREATER_THAN_EQUAL, t_bool, col, ci_0);
    let col_lt5 = b.op2(OP_SLESS_THAN, t_bool, col, ci_5);
    let col_ok = b.op2(OP_LOGICAL_AND, t_bool, col_ge0, col_lt5);
    let row_ge0 = b.op2(OP_SGREATER_THAN_EQUAL, t_bool, row, ci_0);
    let row_lt7 = b.op2(OP_SLESS_THAN, t_bool, row, ci_7);
    let row_ok = b.op2(OP_LOGICAL_AND, t_bool, row_ge0, row_lt7);
    let in_glyph = b.op2(OP_LOGICAL_AND, t_bool, col_ok, row_ok);
    let safe_col = b.select(t_i32, col_ok, col, ci_0);
    let safe_row = b.select(t_i32, row_ok, row, ci_0);

    let p0_pos = b.glsl(t_f32, glsl_set, GLSL_FMAX, &[p0, c_0]);
    let p1_pos = b.glsl(t_f32, glsl_set, GLSL_FMAX, &[p1, c_0]);
    let p2_pos = b.glsl(t_f32, glsl_set, GLSL_FMAX, &[p2, c_0]);
    let p0_i = b.op1(OP_CONVERT_F_TO_S, t_i32, p0_pos);
    let p1_i = b.op1(OP_CONVERT_F_TO_S, t_i32, p1_pos);
    let p2_i = b.op1(OP_CONVERT_F_TO_S, t_i32, p2_pos);

    let sh_0 = b.op2(OP_IMUL, t_i32, safe_row, ci_5);
    let s0 = b.op2(OP_SHIFT_RIGHT_LOGICAL, t_i32, p0_i, sh_0);
    let bits_0 = b.op2(OP_BITWISE_AND, t_i32, s0, ci_31);
    let row_m3 = b.op2(OP_ISUB, t_i32, safe_row, ci_3);
    let row_m3_ok = b.op2(OP_SGREATER_THAN_EQUAL, t_bool, row_m3, ci_0);
    let row_m3_safe = b.select(t_i32, row_m3_ok, row_m3, ci_0);
    let sh_1 = b.op2(OP_IMUL, t_i32, row_m3_safe, ci_5);
    let s1 = b.op2(OP_SHIFT_RIGHT_LOGICAL, t_i32, p1_i, sh_1);
    let bits_1 = b.op2(OP_BITWISE_AND, t_i32, s1, ci_31);
    let bits_2 = b.op2(OP_BITWISE_AND, t_i32, p2_i, ci_31);

    let lt_3 = b.op2(OP_SLESS_THAN, t_bool, safe_row, ci_3);
    let lt_6 = b.op2(OP_SLESS_THAN, t_bool, safe_row, ci_6);
    let row_bits_12 = b.select(t_i32, lt_6, bits_1, bits_2);
    let row_bits = b.select(t_i32, lt_3, bits_0, row_bits_12);
    let bit_shift = b.op2(OP_ISUB, t_i32, ci_4, safe_col);
    let shifted_bit = b.op2(OP_SHIFT_RIGHT_LOGICAL, t_i32, row_bits, bit_shift);
    let bit_val = b.op2(OP_BITWISE_AND, t_i32, shifted_bit, ci_1);
    let bit_nz = b.op2(OP_INOT_EQUAL, t_bool, bit_val, ci_0);
    let bit_on = b.op2(OP_LOGICAL_AND, t_bool, in_glyph, bit_nz);
    let a_glyph = b.select(t_f32, bit_on, c_1, c_0);

    // Select alpha by shape kind (0, 1, 2, 3, 4)
    let is_1 = b.op2(OP_FORD_EQUAL, t_bool, kind, c_1);
    let is_2 = b.op2(OP_FORD_EQUAL, t_bool, kind, c_2);
    let is_3 = b.op2(OP_FORD_EQUAL, t_bool, kind, c_3);
    let is_4 = b.op2(OP_FORD_EQUAL, t_bool, kind, c_4);
    let alpha_01 = b.select(t_f32, is_1, a_arc, a_rect);
    let alpha_012 = b.select(t_f32, is_2, a_seg, alpha_01);
    let alpha_0123 = b.select(t_f32, is_3, a_glow, alpha_012);
    let alpha_raw = b.select(t_f32, is_4, a_glyph, alpha_0123);
    let alpha = b.glsl(t_f32, glsl_set, GLSL_FCLAMP, &[alpha_raw, c_0, c_1]);

    let cr = b.extract(t_f32, color, 0);
    let cg = b.extract(t_f32, color, 1);
    let cb = b.extract(t_f32, color, 2);
    let ca = b.extract(t_f32, color, 3);
    let out_a = b.op2(OP_FMUL, t_f32, ca, alpha);
    let final_color = b.vec4(t_vec4, cr, cg, cb, out_a);
    b.store(out_color, final_color);

    SpvBuilder::push_inst(&mut b.body, OP_RETURN, &[]);
    SpvBuilder::push_inst(&mut b.body, OP_FUNCTION_END, &[]);
    b.finish()
}

/// Pack a 5x7 glyph bitmap into 3 exact IEEE-754 f32 values `(rows_0_2, rows_3_5, row_6)`.
pub fn pack_glyph_5x7(rows: [u8; 7]) -> (f32, f32, f32) {
    let p0 = ((rows[0] & 31) as u32)
        | (((rows[1] & 31) as u32) << 5)
        | (((rows[2] & 31) as u32) << 10);
    let p1 = ((rows[3] & 31) as u32)
        | (((rows[4] & 31) as u32) << 5)
        | (((rows[5] & 31) as u32) << 10);
    let p2 = (rows[6] & 31) as u32;
    (p0 as f32, p1 as f32, p2 as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate_spirv_stream(words: &[u32]) {
        assert!(words.len() >= 5);
        assert_eq!(words[0], SPIRV_MAGIC);
        assert_eq!(words[1], SPIRV_VERSION_1_3);
        let bound = words[3];
        assert!(bound > 1);
        let mut i = 5;
        while i < words.len() {
            let hdr = words[i];
            let count = (hdr >> 16) as usize;
            let op = (hdr & 0xffff) as u16;
            assert!(count >= 1, "zero-length instruction at word {i} op {op}");
            assert!(i + count <= words.len(), "truncated instruction at word {i}");
            i += count;
        }
        assert_eq!(i, words.len());
    }

    #[test]
    fn emits_structurally_valid_switch_ui_spirv_shaders() {
        let vert = emit_switch_ui_vert_spv();
        let frag = emit_switch_ui_frag_spv();
        validate_spirv_stream(&vert);
        validate_spirv_stream(&frag);
        assert!(vert.len() > 40 && vert.len() < 400);
        assert!(frag.len() > 120 && frag.len() < 1200);
    }

    #[test]
    fn glyph_packing_is_exact_in_f32() {
        let rows = [0x1f, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11];
        let (p0, p1, p2) = pack_glyph_5x7(rows);
        assert_eq!(p0 as u32 & 31, 0x1f);
        assert_eq!((p0 as u32 >> 5) & 31, 0x11);
        assert_eq!((p0 as u32 >> 10) & 31, 0x11);
        assert_eq!(p1 as u32 & 31, 0x1f);
        assert_eq!(p2 as u32 & 31, 0x11);
    }
}
