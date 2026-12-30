//! Minimal SPIR-V 1.3 emitter for the bounded SM53 FADD compute slice.
//!
//! This is not a general Maxwell or NVN backend. It accepts only a validated
//! single-block compute ShaderModule containing the guest-state operations used
//! by maxwell_sm53_fadd.rs. Descriptor ABI:
//!   set 0, binding 0: guest GPR bit patterns
//!   set 0, binding 1: guest predicates (zero=false, nonzero=true)
//!   set 0, binding 2: shared constant-buffer words
//! Serial emission uses one state lane. Batched emission uses SoA GPR/predicate
//! storage and GlobalInvocationId.x so adjacent GPU lanes access adjacent words.

use crate::maxwell_shader_ir::{
    BinaryOp, Operation, ScalarKind, ShaderModule, ShaderStage, Terminator, UnaryOp,
    ValidationError, ValueId, ValueType,
};
use std::collections::BTreeMap;

/// Maximum words accepted from a single SPIR-V module (16 MiB).
pub const MAXIMUM_SPIRV_MODULE_WORDS: usize = 4 * 1024 * 1024;

const SPIRV_MAGIC: u32 = 0x0723_0203;
const SPIRV_VERSION_1_3: u32 = 0x0001_0300;
const SPIRV_GENERATOR: u32 = 0x5045_4101;
const STORAGE_BUFFER_CLASS: u32 = 12;

const OP_CAPABILITY: u16 = 17;
const OP_MEMORY_MODEL: u16 = 14;
const OP_ENTRY_POINT: u16 = 15;
const OP_EXECUTION_MODE: u16 = 16;
const OP_DECORATE: u16 = 71;
const OP_MEMBER_DECORATE: u16 = 72;
const OP_TYPE_VOID: u16 = 19;
const OP_TYPE_BOOL: u16 = 20;
const OP_TYPE_INT: u16 = 21;
const OP_TYPE_FLOAT: u16 = 22;
const OP_TYPE_VECTOR: u16 = 23;
const OP_TYPE_RUNTIME_ARRAY: u16 = 29;
const OP_TYPE_STRUCT: u16 = 30;
const OP_TYPE_POINTER: u16 = 32;
const OP_TYPE_FUNCTION: u16 = 33;
const OP_CONSTANT_TRUE: u16 = 41;
const OP_CONSTANT_FALSE: u16 = 42;
const OP_CONSTANT: u16 = 43;
const OP_VARIABLE: u16 = 59;
const OP_LOAD: u16 = 61;
const OP_STORE: u16 = 62;
const OP_ACCESS_CHAIN: u16 = 65;
const OP_COMPOSITE_EXTRACT: u16 = 81;
const OP_I_ADD: u16 = 128;
const OP_FUNCTION: u16 = 54;
const OP_FUNCTION_END: u16 = 56;
const OP_LABEL: u16 = 248;
const OP_RETURN: u16 = 253;
const OP_BITCAST: u16 = 124;
const OP_FADD: u16 = 129;
const OP_LOGICAL_AND: u16 = 167;
const OP_LOGICAL_NOT: u16 = 168;
const OP_SELECT: u16 = 169;
const OP_I_EQUAL: u16 = 170;
const OP_I_NOT_EQUAL: u16 = 171;
const OP_F_ORD_LESS_THAN: u16 = 184;
const OP_F_ORD_GREATER_THAN: u16 = 186;
const OP_BITWISE_XOR: u16 = 198;
const OP_BITWISE_AND: u16 = 199;

const DECORATION_BLOCK: u32 = 2;
const DECORATION_ARRAY_STRIDE: u32 = 6;
const DECORATION_BINDING: u32 = 33;
const DECORATION_DESCRIPTOR_SET: u32 = 34;
const DECORATION_OFFSET: u32 = 35;
const DECORATION_NO_CONTRACTION: u32 = 42;
const DECORATION_BUILT_IN: u32 = 11;
const BUILT_IN_GLOBAL_INVOCATION_ID: u32 = 28;
const STORAGE_CLASS_INPUT: u32 = 1;
pub const SM53_BATCH_MAX_WORKGROUP_SIZE_X: u32 = 128;

const EXECUTION_MODEL_GL_COMPUTE: u32 = 5;
const EXECUTION_MODE_LOCAL_SIZE: u32 = 17;
const ADDRESSING_MODEL_LOGICAL: u32 = 0;
const MEMORY_MODEL_GLSL450: u32 = 1;
const CAPABILITY_SHADER: u32 = 1;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpirvShaderModule {
    pub(crate) words: Vec<u32>,
    /// SoA register/predicate stride baked into batched access-chain indices.
    /// None identifies the serial one-invocation ABI.
    pub(crate) batch_lane_count: Option<u32>,
}

impl SpirvShaderModule {
    pub fn words(&self) -> &[u32] {
        &self.words
    }

    /// Performs bounded structural checks before handing the words to Vulkan.
    /// Full target-environment validation is performed by SPIRV-Tools in CI.
    pub fn validate(&self) -> Result<(), SpirvEmitError> {
        if self.words.len() > MAXIMUM_SPIRV_MODULE_WORDS {
            return Err(SpirvEmitError::ModuleTooLarge);
        }
        if self.words.len() < 5 || self.words[0] != SPIRV_MAGIC {
            return Err(SpirvEmitError::InvalidHeader);
        }
        if self.words[1] != SPIRV_VERSION_1_3 {
            return Err(SpirvEmitError::UnsupportedVersion(self.words[1]));
        }
        if self.words[2] != SPIRV_GENERATOR || self.words[3] < 1 || self.words[4] != 0 {
            return Err(SpirvEmitError::InvalidHeader);
        }

        let mut cursor = 5usize;
        while cursor < self.words.len() {
            let instruction = self.words[cursor];
            let word_count = (instruction >> 16) as usize;
            let Some(instruction_end) = cursor.checked_add(word_count) else {
                return Err(SpirvEmitError::MalformedInstruction { word_offset: cursor });
            };
            if word_count == 0 || instruction_end > self.words.len() {
                return Err(SpirvEmitError::MalformedInstruction { word_offset: cursor });
            }
            cursor = instruction_end;
        }
        if cursor != self.words.len() {
            return Err(SpirvEmitError::MalformedInstruction { word_offset: cursor });
        }
        Ok(())
    }

    #[cfg(test)]
    fn validate_with_spirv_tools(&self) -> Result<(), String> {
        use std::{
            env, fs,
            process::Command,
            sync::atomic::{AtomicU64, Ordering},
        };
        static NEXT: AtomicU64 = AtomicU64::new(0);

        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!(
            "peanuts-sm53-fadd-{}-{sequence}.spv",
            std::process::id()
        ));
        let bytes: Vec<u8> = self.words.iter()
            .flat_map(|word| word.to_le_bytes())
            .collect();
        fs::write(&path, bytes)
            .map_err(|error| format!("cannot write SPIR-V fixture: {error}"))?;

        let output = Command::new("spirv-val")
            .arg("--target-env")
            .arg("vulkan1.1")
            .arg(&path)
            .output();
        let _ = fs::remove_file(&path);
        match output {
            Ok(output) if output.status.success() => Ok(()),
            Ok(output) => Err(format!(
                "spirv-val failed: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )),
            Err(error) if env::var_os("PEANUTS_REQUIRE_SPIRV_VAL").is_some() => {
                Err(format!("spirv-val is required but could not start: {error}"))
            }
            Err(_) => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpirvEmitError {
    InvalidIr(ValidationError),
    UnsupportedStage(ShaderStage),
    ExpectedSingleBlock,
    BlockParameters,
    UnsupportedTerminator,
    UnsupportedValueType(ValueType),
    UndefinedValue(ValueId),
    UnsupportedOperation,
    InvalidBatchGeometry { lane_count: u32, local_size_x: u32 },
    ConstantBufferOutOfRange { index: u8, byte_offset: i32 },
    TooManyIds,
    InvalidHeader,
    ModuleTooLarge,
    UnsupportedVersion(u32),
    MalformedInstruction { word_offset: usize },
}

#[derive(Clone, Copy)]
struct ModuleIds {
    void_type: u32,
    bool_type: u32,
    uint_type: u32,
    float_type: u32,
    runtime_array_type: u32,
    block_type: u32,
    block_pointer_type: u32,
    uint_pointer_type: u32,
    function_type: u32,
    function: u32,
    label: u32,
    gpr_variable: u32,
    predicate_variable: u32,
    cbuf_variable: u32,
    global_invocation_id_variable: Option<u32>,
    uint_vec3_type: Option<u32>,
    input_uint_vec3_pointer_type: Option<u32>,
}

struct EmitContext {
    next_id: u32,
    ids: ModuleIds,
    annotations: Vec<u32>,
    types: Vec<u32>,
    constants: Vec<u32>,
    variables: Vec<u32>,
    function_body: Vec<u32>,
    values: BTreeMap<ValueId, u32>,
    constant_ids: BTreeMap<(u32, u32), u32>,
    fadd_results: Vec<u32>,
    batched: bool,
    batch_lane_count: u32,
    cached_lane_index: Option<u32>,
}

impl EmitContext {
    fn allocate(&mut self) -> Result<u32, SpirvEmitError> {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or(SpirvEmitError::TooManyIds)?;
        Ok(id)
    }

    fn emit(words: &mut Vec<u32>, opcode: u16, operands: &[u32]) {
        words.push((((operands.len() + 1) as u32) << 16) | u32::from(opcode));
        words.extend_from_slice(operands);
    }

    fn constant_u32(&mut self, value: u32) -> Result<u32, SpirvEmitError> {
        self.constant_value(self.ids.uint_type, value, false)
    }

    fn constant_f32_bits(&mut self, bits: u32) -> Result<u32, SpirvEmitError> {
        self.constant_value(self.ids.float_type, bits, false)
    }

    fn constant_bool(&mut self, value: bool) -> Result<u32, SpirvEmitError> {
        self.constant_value(self.ids.bool_type, u32::from(value), true)
    }

    fn constant_value(
        &mut self,
        type_id: u32,
        bits: u32,
        boolean: bool,
    ) -> Result<u32, SpirvEmitError> {
        let key = (type_id, bits);
        if let Some(id) = self.constant_ids.get(&key) {
            return Ok(*id);
        }
        let id = self.allocate()?;
        if boolean {
            Self::emit(
                &mut self.constants,
                if bits == 0 { OP_CONSTANT_FALSE } else { OP_CONSTANT_TRUE },
                &[type_id, id],
            );
        } else {
            Self::emit(&mut self.constants, OP_CONSTANT, &[type_id, id, bits]);
        }
        self.constant_ids.insert(key, id);
        Ok(id)
    }

    fn type_for(&self, ty: ValueType) -> Result<u32, SpirvEmitError> {
        if ty.lanes != 1 {
            return Err(SpirvEmitError::UnsupportedValueType(ty));
        }
        match ty.scalar {
            ScalarKind::Bool => Ok(self.ids.bool_type),
            ScalarKind::U32 => Ok(self.ids.uint_type),
            ScalarKind::F32 => Ok(self.ids.float_type),
            _ => Err(SpirvEmitError::UnsupportedValueType(ty)),
        }
    }

    fn emit_result(
        &mut self,
        opcode: u16,
        result_type: u32,
        operands: &[u32],
    ) -> Result<u32, SpirvEmitError> {
        let id = self.allocate()?;
        let mut full = Vec::with_capacity(2 + operands.len());
        full.push(result_type);
        full.push(id);
        full.extend_from_slice(operands);
        Self::emit(&mut self.function_body, opcode, &full);
        Ok(id)
    }

    fn value(&self, id: ValueId) -> Result<u32, SpirvEmitError> {
        self.values.get(&id).copied().ok_or(SpirvEmitError::UndefinedValue(id))
    }

    fn load_lane_index(&mut self) -> Result<u32, SpirvEmitError> {
        if let Some(index) = self.cached_lane_index {
            return Ok(index);
        }
        let variable = self.ids.global_invocation_id_variable
            .ok_or(SpirvEmitError::UnsupportedOperation)?;
        let vector_type = self.ids.uint_vec3_type
            .ok_or(SpirvEmitError::UnsupportedOperation)?;
        let vector = self.emit_result(OP_LOAD, vector_type, &[variable])?;
        let index = self.emit_result(
            OP_COMPOSITE_EXTRACT,
            self.ids.uint_type,
            &[vector, 0],
        )?;
        self.cached_lane_index = Some(index);
        Ok(index)
    }

    /// Convert a register/predicate index to its register-plane offset while
    /// storing buffers in SoA order: [R0 for every lane][R1 for every lane]...
    /// This makes neighboring GPU invocations touch neighboring LPDDR words.
    /// Constant buffers remain shared across all invocations in the dispatch.
    fn storage_array_index(
        &mut self,
        variable: u32,
        index: u32,
    ) -> Result<u32, SpirvEmitError> {
        if !self.batched || variable == self.ids.cbuf_variable {
            return self.constant_u32(index);
        }
        let base = if variable == self.ids.gpr_variable
            || variable == self.ids.predicate_variable
        {
            index.checked_mul(self.batch_lane_count)
                .ok_or(SpirvEmitError::TooManyIds)?
        } else {
            return self.constant_u32(index);
        };
        let base_id = self.constant_u32(base)?;
        let lane_id = self.load_lane_index()?;
        self.emit_result(OP_I_ADD, self.ids.uint_type, &[base_id, lane_id])
    }

    fn access_buffer(
        &mut self,
        variable: u32,
        index: u32,
    ) -> Result<u32, SpirvEmitError> {
        let member_zero = self.constant_u32(0)?;
        let array_index = self.storage_array_index(variable, index)?;
        self.emit_result(
            OP_ACCESS_CHAIN,
            self.ids.uint_pointer_type,
            &[variable, member_zero, array_index],
        )
    }

    fn load_u32_buffer(&mut self, variable: u32, index: u32) -> Result<u32, SpirvEmitError> {
        let pointer = self.access_buffer(variable, index)?;
        self.emit_result(OP_LOAD, self.ids.uint_type, &[pointer])
    }

    fn load_gpr(&mut self, register: u8) -> Result<u32, SpirvEmitError> {
        if register == 255 {
            return self.constant_f32_bits(0);
        }
        let bits = self.load_u32_buffer(self.ids.gpr_variable, u32::from(register))?;
        self.emit_result(OP_BITCAST, self.ids.float_type, &[bits])
    }

    fn load_predicate(&mut self, predicate: u8) -> Result<u32, SpirvEmitError> {
        if predicate > 6 {
            return Err(SpirvEmitError::UnsupportedOperation);
        }
        let bits = self.load_u32_buffer(self.ids.predicate_variable, u32::from(predicate))?;
        let zero = self.constant_u32(0)?;
        self.emit_result(OP_I_NOT_EQUAL, self.ids.bool_type, &[bits, zero])
    }

    fn load_cbuf(&mut self, index: u8, byte_offset: i32) -> Result<u32, SpirvEmitError> {
        if index > 31 || byte_offset % 4 != 0 {
            return Err(SpirvEmitError::ConstantBufferOutOfRange { index, byte_offset });
        }
        let word = byte_offset / 4 + 8_192;
        if !(0..16_384).contains(&word) {
            return Err(SpirvEmitError::ConstantBufferOutOfRange { index, byte_offset });
        }
        let linear = u32::from(index)
            .checked_mul(16_384)
            .and_then(|base| base.checked_add(word as u32))
            .ok_or(SpirvEmitError::ConstantBufferOutOfRange { index, byte_offset })?;
        let bits = self.load_u32_buffer(self.ids.cbuf_variable, linear)?;
        self.emit_result(OP_BITCAST, self.ids.float_type, &[bits])
    }

    fn store_gpr(&mut self, register: u8, value: u32) -> Result<(), SpirvEmitError> {
        if register == 255 {
            return Ok(());
        }
        let bits = self.emit_result(OP_BITCAST, self.ids.uint_type, &[value])?;
        let pointer = self.access_buffer(self.ids.gpr_variable, u32::from(register))?;
        Self::emit(&mut self.function_body, OP_STORE, &[pointer, bits]);
        Ok(())
    }

    fn float_abs(&mut self, value: u32) -> Result<u32, SpirvEmitError> {
        let bits = self.emit_result(OP_BITCAST, self.ids.uint_type, &[value])?;
        let mask = self.constant_u32(0x7fff_ffff)?;
        let absolute = self.emit_result(OP_BITWISE_AND, self.ids.uint_type, &[bits, mask])?;
        self.emit_result(OP_BITCAST, self.ids.float_type, &[absolute])
    }

    fn float_negate(&mut self, value: u32) -> Result<u32, SpirvEmitError> {
        let bits = self.emit_result(OP_BITCAST, self.ids.uint_type, &[value])?;
        let sign = self.constant_u32(0x8000_0000)?;
        let negated = self.emit_result(OP_BITWISE_XOR, self.ids.uint_type, &[bits, sign])?;
        self.emit_result(OP_BITCAST, self.ids.float_type, &[negated])
    }

    fn float_flush_to_zero(&mut self, value: u32) -> Result<u32, SpirvEmitError> {
        let bits = self.emit_result(OP_BITCAST, self.ids.uint_type, &[value])?;
        let magnitude_mask = self.constant_u32(0x7fff_ffff)?;
        let exponent_mask = self.constant_u32(0x7f80_0000)?;
        let mantissa_mask = self.constant_u32(0x007f_ffff)?;
        let sign_mask = self.constant_u32(0x8000_0000)?;
        let zero = self.constant_u32(0)?;
        let magnitude = self.emit_result(OP_BITWISE_AND, self.ids.uint_type, &[bits, magnitude_mask])?;
        let exponent = self.emit_result(OP_BITWISE_AND, self.ids.uint_type, &[magnitude, exponent_mask])?;
        let mantissa = self.emit_result(OP_BITWISE_AND, self.ids.uint_type, &[magnitude, mantissa_mask])?;
        let exponent_zero = self.emit_result(OP_I_EQUAL, self.ids.bool_type, &[exponent, zero])?;
        let mantissa_nonzero = self.emit_result(OP_I_NOT_EQUAL, self.ids.bool_type, &[mantissa, zero])?;
        let is_subnormal = self.emit_result(
            OP_LOGICAL_AND,
            self.ids.bool_type,
            &[exponent_zero, mantissa_nonzero],
        )?;
        let sign = self.emit_result(OP_BITWISE_AND, self.ids.uint_type, &[bits, sign_mask])?;
        let result_bits = self.emit_result(
            OP_SELECT,
            self.ids.uint_type,
            &[is_subnormal, sign, bits],
        )?;
        self.emit_result(OP_BITCAST, self.ids.float_type, &[result_bits])
    }

    fn float_saturate(&mut self, value: u32) -> Result<u32, SpirvEmitError> {
        let zero = self.constant_f32_bits(0)?;
        let one = self.constant_f32_bits(1.0f32.to_bits())?;

        // Maxwell .SAT maps NaN results to positive zero, not NaN. Test the
        // IEEE-754 exponent/fraction bits explicitly because ordered float
        // comparisons are false for NaN and would otherwise preserve it.
        let bits = self.emit_result(OP_BITCAST, self.ids.uint_type, &[value])?;
        let exponent_mask = self.constant_u32(0x7f80_0000)?;
        let fraction_mask = self.constant_u32(0x007f_ffff)?;
        let all_exponents = self.constant_u32(0x7f80_0000)?;
        let integer_zero = self.constant_u32(0)?;
        let exponent = self.emit_result(OP_BITWISE_AND, self.ids.uint_type, &[bits, exponent_mask])?;
        let fraction = self.emit_result(OP_BITWISE_AND, self.ids.uint_type, &[bits, fraction_mask])?;
        let exponent_all_ones = self.emit_result(OP_I_EQUAL, self.ids.bool_type, &[exponent, all_exponents])?;
        let fraction_nonzero = self.emit_result(OP_I_NOT_EQUAL, self.ids.bool_type, &[fraction, integer_zero])?;
        let is_nan = self.emit_result(
            OP_LOGICAL_AND,
            self.ids.bool_type,
            &[exponent_all_ones, fraction_nonzero],
        )?;

        let below_zero = self.emit_result(OP_F_ORD_LESS_THAN, self.ids.bool_type, &[value, zero])?;
        let lower_clamped = self.emit_result(
            OP_SELECT,
            self.ids.float_type,
            &[below_zero, zero, value],
        )?;
        let above_one = self.emit_result(
            OP_F_ORD_GREATER_THAN,
            self.ids.bool_type,
            &[lower_clamped, one],
        )?;
        let clamped = self.emit_result(
            OP_SELECT,
            self.ids.float_type,
            &[above_one, one, lower_clamped],
        )?;
        self.emit_result(
            OP_SELECT,
            self.ids.float_type,
            &[is_nan, zero, clamped],
        )
    }

    fn lower_unary(&mut self, op: UnaryOp, operand: u32) -> Result<u32, SpirvEmitError> {
        match op {
            UnaryOp::LogicalNot => self.emit_result(OP_LOGICAL_NOT, self.ids.bool_type, &[operand]),
            UnaryOp::FloatAbs => self.float_abs(operand),
            UnaryOp::FloatNegate => self.float_negate(operand),
            UnaryOp::FloatFlushToZero => self.float_flush_to_zero(operand),
            UnaryOp::FloatSaturate => self.float_saturate(operand),
            _ => Err(SpirvEmitError::UnsupportedOperation),
        }
    }

    fn lower_operation(
        &mut self,
        operation: &Operation,
        result_type: Option<ValueType>,
    ) -> Result<Option<u32>, SpirvEmitError> {
        match operation {
            Operation::Constant { bits } => {
                let ty = result_type.ok_or(SpirvEmitError::UnsupportedOperation)?;
                let type_id = self.type_for(ty)?;
                let id = match ty.scalar {
                    ScalarKind::Bool => self.constant_bool(bits[0] != 0)?,
                    ScalarKind::U32 => self.constant_u32(bits[0])?,
                    ScalarKind::F32 => self.constant_f32_bits(bits[0])?,
                    _ => return Err(SpirvEmitError::UnsupportedValueType(ty)),
                };
                if type_id == 0 {
                    return Err(SpirvEmitError::UnsupportedValueType(ty));
                }
                Ok(Some(id))
            }
            Operation::Unary { op, operand } => {
                let operand = self.value(*operand)?;
                Ok(Some(self.lower_unary(*op, operand)?))
            }
            Operation::Binary { op: BinaryOp::FAdd, lhs, rhs } => {
                let lhs = self.value(*lhs)?;
                let rhs = self.value(*rhs)?;
                let result = self.emit_result(OP_FADD, self.ids.float_type, &[lhs, rhs])?;
                self.fadd_results.push(result);
                Ok(Some(result))
            }
            Operation::Select { condition, on_true, on_false } => {
                let condition = self.value(*condition)?;
                let on_true = self.value(*on_true)?;
                let on_false = self.value(*on_false)?;
                let ty = self.type_for(result_type.ok_or(SpirvEmitError::UnsupportedOperation)?)?;
                Ok(Some(self.emit_result(OP_SELECT, ty, &[condition, on_true, on_false])?))
            }
            Operation::GuestRegisterLoad { register } => Ok(Some(self.load_gpr(*register)?)),
            Operation::GuestPredicateLoad { predicate } => Ok(Some(self.load_predicate(*predicate)?)),
            Operation::GuestConstantBufferLoad { index, byte_offset } => {
                Ok(Some(self.load_cbuf(*index, *byte_offset)?))
            }
            Operation::GuestRegisterStore { register, value } => {
                let value = self.value(*value)?;
                self.store_gpr(*register, value)?;
                Ok(None)
            }
            _ => Err(SpirvEmitError::UnsupportedOperation),
        }
    }
}

fn instruction(opcode: u16, operands: &[u32], target: &mut Vec<u32>) {
    target.push((((operands.len() + 1) as u32) << 16) | u32::from(opcode));
    target.extend_from_slice(operands);
}

fn encode_string(text: &str) -> Vec<u32> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    while bytes.len() % 4 != 0 {
        bytes.push(0);
    }
    bytes.chunks_exact(4)
        .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

fn create_context(batched: bool, batch_lane_count: u32) -> Result<EmitContext, SpirvEmitError> {
    if batched && batch_lane_count == 0 {
        return Err(SpirvEmitError::InvalidBatchGeometry {
            lane_count: batch_lane_count,
            local_size_x: 0,
        });
    }
    let mut next = 1u32;
    let mut allocate = || -> Result<u32, SpirvEmitError> {
        let id = next;
        next = next.checked_add(1).ok_or(SpirvEmitError::TooManyIds)?;
        Ok(id)
    };
    let ids = ModuleIds {
        void_type: allocate()?,
        bool_type: allocate()?,
        uint_type: allocate()?,
        float_type: allocate()?,
        runtime_array_type: allocate()?,
        block_type: allocate()?,
        block_pointer_type: allocate()?,
        uint_pointer_type: allocate()?,
        function_type: allocate()?,
        function: allocate()?,
        label: allocate()?,
        gpr_variable: allocate()?,
        predicate_variable: allocate()?,
        cbuf_variable: allocate()?,
        global_invocation_id_variable: if batched { Some(allocate()?) } else { None },
        uint_vec3_type: if batched { Some(allocate()?) } else { None },
        input_uint_vec3_pointer_type: if batched { Some(allocate()?) } else { None },
    };

    let mut context = EmitContext {
        next_id: next,
        ids,
        annotations: Vec::new(),
        types: Vec::new(),
        constants: Vec::new(),
        variables: Vec::new(),
        function_body: Vec::new(),
        values: BTreeMap::new(),
        constant_ids: BTreeMap::new(),
        fadd_results: Vec::new(),
        batched,
        batch_lane_count,
        cached_lane_index: None,
    };

    EmitContext::emit(&mut context.types, OP_TYPE_VOID, &[ids.void_type]);
    EmitContext::emit(&mut context.types, OP_TYPE_BOOL, &[ids.bool_type]);
    EmitContext::emit(&mut context.types, OP_TYPE_INT, &[ids.uint_type, 32, 0]);
    EmitContext::emit(&mut context.types, OP_TYPE_FLOAT, &[ids.float_type, 32]);
    EmitContext::emit(
        &mut context.types,
        OP_TYPE_RUNTIME_ARRAY,
        &[ids.runtime_array_type, ids.uint_type],
    );
    EmitContext::emit(
        &mut context.types,
        OP_TYPE_STRUCT,
        &[ids.block_type, ids.runtime_array_type],
    );
    EmitContext::emit(
        &mut context.types,
        OP_TYPE_POINTER,
        &[ids.block_pointer_type, STORAGE_BUFFER_CLASS, ids.block_type],
    );
    EmitContext::emit(
        &mut context.types,
        OP_TYPE_POINTER,
        &[ids.uint_pointer_type, STORAGE_BUFFER_CLASS, ids.uint_type],
    );
    if let (Some(vector_type), Some(pointer_type)) =
        (ids.uint_vec3_type, ids.input_uint_vec3_pointer_type)
    {
        EmitContext::emit(
            &mut context.types,
            OP_TYPE_VECTOR,
            &[vector_type, ids.uint_type, 3],
        );
        EmitContext::emit(
            &mut context.types,
            OP_TYPE_POINTER,
            &[pointer_type, STORAGE_CLASS_INPUT, vector_type],
        );
    }
    EmitContext::emit(
        &mut context.types,
        OP_TYPE_FUNCTION,
        &[ids.function_type, ids.void_type],
    );

    EmitContext::emit(
        &mut context.annotations,
        OP_DECORATE,
        &[ids.runtime_array_type, DECORATION_ARRAY_STRIDE, 4],
    );
    EmitContext::emit(
        &mut context.annotations,
        OP_DECORATE,
        &[ids.block_type, DECORATION_BLOCK],
    );
    EmitContext::emit(
        &mut context.annotations,
        OP_MEMBER_DECORATE,
        &[ids.block_type, 0, DECORATION_OFFSET, 0],
    );

    for (variable, binding) in [
        (ids.gpr_variable, 0),
        (ids.predicate_variable, 1),
        (ids.cbuf_variable, 2),
    ] {
        EmitContext::emit(
            &mut context.annotations,
            OP_DECORATE,
            &[variable, DECORATION_DESCRIPTOR_SET, 0],
        );
        EmitContext::emit(
            &mut context.annotations,
            OP_DECORATE,
            &[variable, DECORATION_BINDING, binding],
        );
        EmitContext::emit(
            &mut context.variables,
            OP_VARIABLE,
            &[ids.block_pointer_type, variable, STORAGE_BUFFER_CLASS],
        );
    }
    if let (Some(variable), Some(pointer_type)) =
        (ids.global_invocation_id_variable, ids.input_uint_vec3_pointer_type)
    {
        EmitContext::emit(
            &mut context.annotations,
            OP_DECORATE,
            &[variable, DECORATION_BUILT_IN, BUILT_IN_GLOBAL_INVOCATION_ID],
        );
        EmitContext::emit(
            &mut context.variables,
            OP_VARIABLE,
            &[pointer_type, variable, STORAGE_CLASS_INPUT],
        );
    }

    Ok(context)
}

/// Emit a one-invocation Vulkan 1.1-compatible SPIR-V 1.3 module.
pub fn emit_sm53_fadd_spirv(
    module: &ShaderModule,
) -> Result<SpirvShaderModule, SpirvEmitError> {
    emit_sm53_fadd_spirv_mode(module, 1, false, 1)
}

/// Emit a batched FADD module with one independent guest GPR/predicate state
/// per GlobalInvocationId.x. GPR and predicate storage is SoA for coalesced
/// adjacent-lane access. Constant-buffer storage is shared across the batch.
pub fn emit_sm53_fadd_spirv_batched(
    module: &ShaderModule,
    local_size_x: u32,
    lane_count: u32,
) -> Result<SpirvShaderModule, SpirvEmitError> {
    if local_size_x <= 1
        || local_size_x > SM53_BATCH_MAX_WORKGROUP_SIZE_X
        || !local_size_x.is_power_of_two()
        || lane_count == 0
        || lane_count % local_size_x != 0
    {
        return Err(SpirvEmitError::InvalidBatchGeometry {
            lane_count,
            local_size_x,
        });
    }
    emit_sm53_fadd_spirv_mode(module, local_size_x, true, lane_count)
}

fn emit_sm53_fadd_spirv_mode(
    module: &ShaderModule,
    local_size_x: u32,
    batched: bool,
    lane_count: u32,
) -> Result<SpirvShaderModule, SpirvEmitError> {
    module.validate().map_err(SpirvEmitError::InvalidIr)?;
    if module.stage != ShaderStage::Compute {
        return Err(SpirvEmitError::UnsupportedStage(module.stage));
    }
    if module.blocks.len() != 1 {
        return Err(SpirvEmitError::ExpectedSingleBlock);
    }
    let block = &module.blocks[0];
    if !block.parameters.is_empty() {
        return Err(SpirvEmitError::BlockParameters);
    }
    if !matches!(&block.terminator, Terminator::Return) {
        return Err(SpirvEmitError::UnsupportedTerminator);
    }

    let mut context = create_context(batched, lane_count)?;
    for item in &block.instructions {
        let result_type = item.result.map(|definition| definition.ty);
        let lowered = context.lower_operation(&item.operation, result_type)?;
        match (item.result, lowered) {
            (Some(definition), Some(id)) => {
                context.type_for(definition.ty)?;
                context.values.insert(definition.id, id);
            }
            (None, None) => {}
            _ => return Err(SpirvEmitError::UnsupportedOperation),
        }
    }

    for result in &context.fadd_results {
        EmitContext::emit(
            &mut context.annotations,
            OP_DECORATE,
            &[*result, DECORATION_NO_CONTRACTION],
        );
    }

    let mut words = vec![
        SPIRV_MAGIC,
        SPIRV_VERSION_1_3,
        SPIRV_GENERATOR,
        context.next_id,
        0,
    ];
    instruction(OP_CAPABILITY, &[CAPABILITY_SHADER], &mut words);
    instruction(
        OP_MEMORY_MODEL,
        &[ADDRESSING_MODEL_LOGICAL, MEMORY_MODEL_GLSL450],
        &mut words,
    );
    let mut entry = vec![EXECUTION_MODEL_GL_COMPUTE, context.ids.function];
    entry.extend(encode_string("main"));
    if let Some(interface_variable) = context.ids.global_invocation_id_variable {
        entry.push(interface_variable);
    }
    instruction(OP_ENTRY_POINT, &entry, &mut words);
    instruction(
        OP_EXECUTION_MODE,
        &[context.ids.function, EXECUTION_MODE_LOCAL_SIZE, local_size_x, 1, 1],
        &mut words,
    );
    words.extend_from_slice(&context.annotations);
    words.extend_from_slice(&context.types);
    words.extend_from_slice(&context.constants);
    words.extend_from_slice(&context.variables);
    instruction(
        OP_FUNCTION,
        &[context.ids.void_type, context.ids.function, 0, context.ids.function_type],
        &mut words,
    );
    instruction(OP_LABEL, &[context.ids.label], &mut words);
    words.extend_from_slice(&context.function_body);
    instruction(OP_RETURN, &[], &mut words);
    instruction(OP_FUNCTION_END, &[], &mut words);

    let output = SpirvShaderModule {
        words,
        batch_lane_count: batched.then_some(lane_count),
    };
    output.validate()?;
    Ok(output)
}

pub fn abi_self_check() -> bool {
    SPIRV_MAGIC == 0x0723_0203
        && SPIRV_VERSION_1_3 == 0x0001_0300
        && STORAGE_BUFFER_CLASS == 12
        && DECORATION_NO_CONTRACTION == 42
        && DECORATION_BUILT_IN == 11
        && BUILT_IN_GLOBAL_INVOCATION_ID == 28
        && SM53_BATCH_MAX_WORKGROUP_SIZE_X == 128
        && core::mem::size_of::<u32>() == 4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_module_size_before_parsing_instruction_stream() {
        let oversized = SpirvShaderModule {
            words: vec![0; MAXIMUM_SPIRV_MODULE_WORDS + 1],
            batch_lane_count: None,
        };
        assert_eq!(oversized.validate(), Err(SpirvEmitError::ModuleTooLarge));
    }
    use crate::maxwell_sm53_fadd::{
        lower_sm53_fadd_compute_program, MaxwellSm53FAddOptions,
    };

    fn fadd_module() -> ShaderModule {
        let words: [u64; 6] = [
            0xaaaa_0000_0000_0000,
            0x5c58_0000_0020_0003,
            0x4c58_0000_0400_0004,
            0x3858_0000_3f80_0005,
            0xdddd_0000_0000_0000,
            0x0800_0000_4000_0006,
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        lower_sm53_fadd_compute_program(
            &bytes,
            MaxwellSm53FAddOptions { soft_ftz_emulation: true },
        )
        .unwrap()
    }

    #[test]
    fn emits_structurally_valid_spirv_with_compute_entrypoint_and_three_bindings() {
        let output = emit_sm53_fadd_spirv(&fadd_module()).unwrap();
        output.validate().unwrap();
        assert_eq!(output.words()[0], SPIRV_MAGIC);
        assert_eq!(output.words()[1], SPIRV_VERSION_1_3);
        let bytes: Vec<u8> = output.words().iter()
            .flat_map(|word| word.to_le_bytes())
            .collect();
        assert!(bytes.windows(4).any(|window| window == b"main"));
        let mut bindings = Vec::new();
        for index in 5..output.words().len() {
            let first = output.words()[index];
            let count = (first >> 16) as usize;
            if (first & 0xffff) as u16 == OP_DECORATE
                && count == 4
                && index + 3 < output.words().len()
                && output.words()[index + 2] == DECORATION_BINDING
            {
                bindings.push(output.words()[index + 3]);
            }
        }
        bindings.sort_unstable();
        assert_eq!(bindings, [0, 1, 2]);
        assert!(output.words().windows(3).any(|window| {
            (window[0] & 0xffff) as u16 == OP_DECORATE
                && window[2] == DECORATION_NO_CONTRACTION
        }));
    }

    #[test]
    fn saturation_emission_detects_nan_and_selects_positive_zero() {
        let words: [u64; 2] = [
            0xaaaa_0000_0000_0000,
            0x5c5c_0000_0020_0003, // FADD.SAT R3, R1, R2
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let module = lower_sm53_fadd_compute_program(
            &bytes,
            MaxwellSm53FAddOptions::default(),
        ).unwrap();
        let output = emit_sm53_fadd_spirv(&module).unwrap();
        output.validate().unwrap();
        // The emitter uses integer exponent/fraction masks, IEqual/INotEqual,
        // LogicalAnd and a final Select that chooses +0 for NaN.
        assert!(output.words().contains(&0x7f80_0000));
        assert!(output.words().contains(&0x007f_ffff));
        let opcodes: Vec<u16> = {
            let mut result = Vec::new();
            let mut cursor = 5usize;
            while cursor < output.words().len() {
                let first = output.words()[cursor];
                let count = (first >> 16) as usize;
                result.push((first & 0xffff) as u16);
                cursor += count;
            }
            result
        };
        assert!(opcodes.contains(&OP_LOGICAL_AND));
        assert!(opcodes.contains(&OP_I_EQUAL));
        assert!(opcodes.contains(&OP_I_NOT_EQUAL));
        assert!(opcodes.contains(&OP_SELECT));
    }

    #[test]
    fn spirv_tools_accepts_saturated_shader_for_vulkan_11() {
        let words: [u64; 2] = [
            0xaaaa_0000_0000_0000,
            0x5c5c_0000_0020_0003,
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let module = lower_sm53_fadd_compute_program(
            &bytes,
            MaxwellSm53FAddOptions::default(),
        ).unwrap();
        let output = emit_sm53_fadd_spirv(&module).unwrap();
        output.validate_with_spirv_tools().unwrap();
    }

    #[test]
    fn spirv_tools_accepts_the_emitted_shader_for_vulkan_11() {
        let output = emit_sm53_fadd_spirv(&fadd_module()).unwrap();
        output.validate_with_spirv_tools().unwrap();
    }

    #[test]
    fn rejects_other_stages() {
        let mut module = fadd_module();
        module.stage = ShaderStage::Vertex;
        assert_eq!(
            emit_sm53_fadd_spirv(&module),
            Err(SpirvEmitError::UnsupportedStage(ShaderStage::Vertex))
        );
    }

    #[test]
    fn rejects_malformed_spirv_word_stream() {
        let output = SpirvShaderModule {
            words: vec![SPIRV_MAGIC, SPIRV_VERSION_1_3, SPIRV_GENERATOR, 1, 0, 0],
            batch_lane_count: None,
        };
        assert_eq!(
            output.validate(),
            Err(SpirvEmitError::MalformedInstruction { word_offset: 5 })
        );
    }

    #[test]
    fn abi_contract_is_stable() {
        assert!(abi_self_check());
    }
}
