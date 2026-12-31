//! Typed, target-neutral shader IR for the future Maxwell/NVN translator.
//!
//! This module intentionally starts *after* instruction decoding. It contains
//! no guessed Maxwell opcode values or semantics. The decoder must lower only
//! instructions whose behavior has been established by source evidence and
//! regression vectors. Unsupported guest instructions must stop translation;
//! they must never be silently dropped.
//!
//! The IR uses block parameters for cross-block values. This keeps value
//! provenance explicit and makes validation independent of a complicated
//! cross-block dominance analysis.

use std::collections::{HashMap, HashSet};

pub const SHADER_IR_VERSION: u32 = 1;
pub const MAX_SHADER_BLOCKS: usize = 16_384;
pub const MAX_SHADER_INSTRUCTIONS: usize = 1_000_000;
pub const MAX_SHADER_RESOURCES: usize = 4_096;

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BlockId(pub u32);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ValueId(pub u32);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ResourceId(pub u32);

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShaderStage {
    Vertex = 0,
    TessellationControl = 1,
    TessellationEvaluation = 2,
    Geometry = 3,
    Fragment = 4,
    Compute = 5,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScalarKind {
    Bool = 0,
    I32 = 1,
    U32 = 2,
    F16 = 3,
    F32 = 4,
}

impl ScalarKind {
    fn is_integer(self) -> bool {
        matches!(self, Self::I32 | Self::U32)
    }

    fn is_float(self) -> bool {
        matches!(self, Self::F16 | Self::F32)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ValueType {
    pub scalar: ScalarKind,
    pub lanes: u8,
}

impl ValueType {
    pub const fn scalar(scalar: ScalarKind) -> Self {
        Self { scalar, lanes: 1 }
    }

    pub const fn vector(scalar: ScalarKind, lanes: u8) -> Self {
        Self { scalar, lanes }
    }

    pub fn is_valid(self) -> bool {
        (1..=4).contains(&self.lanes)
    }

    fn is_bool_scalar(self) -> bool {
        self.scalar == ScalarKind::Bool && self.lanes == 1
    }

    fn is_u32_scalar(self) -> bool {
        self.scalar == ScalarKind::U32 && self.lanes == 1
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ValueDefinition {
    pub id: ValueId,
    pub ty: ValueType,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceKind {
    UniformBuffer = 0,
    StorageBuffer = 1,
    SampledImageFloat = 2,
    SampledImageSint = 3,
    SampledImageUint = 4,
    Sampler = 5,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShaderResource {
    pub id: ResourceId,
    pub set: u16,
    pub binding: u16,
    pub kind: ResourceKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnaryOp {
    Negate,
    BitwiseNot,
    LogicalNot,
    FloatAbs,
    FloatSqrt,
    FloatReciprocal,
    FloatReciprocalSqrt,
    FloatNegate,
    FloatFlushToZero,
    FloatSaturate,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BinaryOp {
    IAdd,
    ISub,
    IMul,
    FAdd,
    FSub,
    FMul,
    FDiv,
    BitAnd,
    BitOr,
    BitXor,
    ShiftLeft,
    ShiftRightLogical,
    ShiftRightArithmetic,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompareOp {
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SampleMode {
    ImplicitLod,
    ExplicitLod(ValueId),
    Bias(ValueId),
    Gradients { dx: ValueId, dy: ValueId },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Operation {
    /// A lane-wise constant. The result type determines how each 32-bit lane
    /// is interpreted; F16 values occupy the low 16 bits of their lane.
    Constant { bits: [u32; 4] },
    Unary { op: UnaryOp, operand: ValueId },
    Binary { op: BinaryOp, lhs: ValueId, rhs: ValueId },
    Compare { op: CompareOp, lhs: ValueId, rhs: ValueId },
    Select { condition: ValueId, on_true: ValueId, on_false: ValueId },
    UniformLoad { resource: ResourceId, byte_offset: ValueId },
    TextureSample {
        texture: ResourceId,
        sampler: ResourceId,
        coordinates: ValueId,
        mode: SampleMode,
    },
    StorageStore { resource: ResourceId, byte_offset: ValueId, value: ValueId },
    /// Read a 32-bit Maxwell GPR as an IEEE-754 scalar.
    GuestRegisterLoad { register: u8 },
    /// Read one of the seven Switch predicate values (P0-P6; PT is constant true).
    GuestPredicateLoad { predicate: u8 },
    /// Read one 32-bit constant-buffer word using the decoded signed byte offset.
    GuestConstantBufferLoad { index: u8, byte_offset: i32 },
    /// Commit one scalar float result to a Maxwell GPR; RZ writes are omitted.
    GuestRegisterStore { register: u8, value: ValueId },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShaderInstruction {
    /// All operations except StorageStore and GuestRegisterStore produce one SSA value.
    pub result: Option<ValueDefinition>,
    pub operation: Operation,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Terminator {
    Branch { target: BlockId, arguments: Vec<ValueId> },
    BranchConditional {
        condition: ValueId,
        accept: BlockId,
        accept_arguments: Vec<ValueId>,
        reject: BlockId,
        reject_arguments: Vec<ValueId>,
    },
    Return,
    Discard,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BasicBlock {
    pub id: BlockId,
    /// Values supplied by predecessor edges; edge argument types must match.
    pub parameters: Vec<ValueDefinition>,
    pub instructions: Vec<ShaderInstruction>,
    pub terminator: Terminator,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShaderModule {
    pub stage: ShaderStage,
    pub entry: BlockId,
    pub resources: Vec<ShaderResource>,
    pub blocks: Vec<BasicBlock>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ValidationError {
    EmptyModule,
    TooManyBlocks,
    TooManyInstructions,
    TooManyResources,
    MissingEntryBlock,
    EntryBlockHasParameters,
    DuplicateBlock(BlockId),
    DuplicateResource(ResourceId),
    DuplicateResourceBinding { set: u16, binding: u16 },
    DuplicateValue(ValueId),
    InvalidValueType(ValueId),
    UndefinedValue(ValueId),
    MissingResource(ResourceId),
    ResourceKindMismatch(ResourceId),
    InvalidGuestRegister(u8),
    InvalidGuestPredicate(u8),
    InvalidGuestConstantBuffer { index: u8, byte_offset: i32 },
    MissingResult,
    UnexpectedResult,
    TypeMismatch,
    InvalidOperationType,
    InvalidBranchTarget(BlockId),
    BranchArgumentCount,
    BranchArgumentType,
    InvalidConditionType,
    DiscardOutsideFragment,
    AllocationFailure,
}

impl ShaderModule {
    /// Validate the semantic IR before any backend is allowed to emit code.
    /// This is structural/type validation, not proof that a guest ISA decoder
    /// has assigned correct semantics to the source instruction.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.blocks.is_empty() {
            return Err(ValidationError::EmptyModule);
        }
        if self.blocks.len() > MAX_SHADER_BLOCKS {
            return Err(ValidationError::TooManyBlocks);
        }
        if self.resources.len() > MAX_SHADER_RESOURCES {
            return Err(ValidationError::TooManyResources);
        }

        let mut blocks = HashMap::new();
        blocks.try_reserve(self.blocks.len())
            .map_err(|_| ValidationError::AllocationFailure)?;
        let mut instruction_count = 0usize;
        for block in &self.blocks {
            if blocks.insert(block.id, block).is_some() {
                return Err(ValidationError::DuplicateBlock(block.id));
            }
            instruction_count = instruction_count
                .checked_add(block.instructions.len())
                .ok_or(ValidationError::TooManyInstructions)?;
            instruction_count = instruction_count
                .checked_add(1)
                .ok_or(ValidationError::TooManyInstructions)?;
        }
        if instruction_count > MAX_SHADER_INSTRUCTIONS {
            return Err(ValidationError::TooManyInstructions);
        }
        if !blocks.contains_key(&self.entry) {
            return Err(ValidationError::MissingEntryBlock);
        }
        if !blocks[&self.entry].parameters.is_empty() {
            return Err(ValidationError::EntryBlockHasParameters);
        }

        let mut resources = HashMap::new();
        resources.try_reserve(self.resources.len())
            .map_err(|_| ValidationError::AllocationFailure)?;
        let mut bindings = HashSet::new();
        bindings.try_reserve(self.resources.len())
            .map_err(|_| ValidationError::AllocationFailure)?;
        for resource in &self.resources {
            if resources.insert(resource.id, resource).is_some() {
                return Err(ValidationError::DuplicateResource(resource.id));
            }
            if !bindings.insert((resource.set, resource.binding)) {
                return Err(ValidationError::DuplicateResourceBinding {
                    set: resource.set,
                    binding: resource.binding,
                });
            }
        }

        let value_capacity = self.blocks.iter().try_fold(0usize, |total, block| {
            total.checked_add(block.parameters.len())
                .and_then(|count| count.checked_add(block.instructions.len()))
        }).ok_or(ValidationError::AllocationFailure)?;
        let mut all_values = HashSet::new();
        all_values.try_reserve(value_capacity)
            .map_err(|_| ValidationError::AllocationFailure)?;
        for block in &self.blocks {
            let local_capacity = block.parameters.len().checked_add(block.instructions.len())
                .ok_or(ValidationError::AllocationFailure)?;
            let mut local_values = HashMap::new();
            local_values.try_reserve(local_capacity)
                .map_err(|_| ValidationError::AllocationFailure)?;
            for parameter in &block.parameters {
                register_value(*parameter, &mut all_values, &mut local_values)?;
            }

            for instruction in &block.instructions {
                validate_operation(
                    &instruction.operation,
                    instruction.result,
                    &local_values,
                    &resources,
                )?;
                if let Some(result) = instruction.result {
                    register_value(result, &mut all_values, &mut local_values)?;
                }
            }

            match &block.terminator {
                Terminator::Branch { target, arguments } => {
                    validate_edge(*target, arguments, &local_values, &blocks)?;
                }
                Terminator::BranchConditional {
                    condition,
                    accept,
                    accept_arguments,
                    reject,
                    reject_arguments,
                } => {
                    if get_type(*condition, &local_values)?.is_bool_scalar() == false {
                        return Err(ValidationError::InvalidConditionType);
                    }
                    validate_edge(*accept, accept_arguments, &local_values, &blocks)?;
                    validate_edge(*reject, reject_arguments, &local_values, &blocks)?;
                }
                Terminator::Return => {}
                Terminator::Discard if self.stage == ShaderStage::Fragment => {}
                Terminator::Discard => return Err(ValidationError::DiscardOutsideFragment),
            }
        }

        Ok(())
    }
}

fn register_value(
    definition: ValueDefinition,
    all_values: &mut HashSet<ValueId>,
    local_values: &mut HashMap<ValueId, ValueType>,
) -> Result<(), ValidationError> {
    if !definition.ty.is_valid() {
        return Err(ValidationError::InvalidValueType(definition.id));
    }
    if !all_values.insert(definition.id) {
        return Err(ValidationError::DuplicateValue(definition.id));
    }
    local_values.insert(definition.id, definition.ty);
    Ok(())
}

fn get_type(
    value: ValueId,
    values: &HashMap<ValueId, ValueType>,
) -> Result<ValueType, ValidationError> {
    values.get(&value).copied().ok_or(ValidationError::UndefinedValue(value))
}

fn get_resource<'a>(
    id: ResourceId,
    resources: &'a HashMap<ResourceId, &'a ShaderResource>,
) -> Result<&'a ShaderResource, ValidationError> {
    resources.get(&id).copied().ok_or(ValidationError::MissingResource(id))
}

fn validate_operation(
    operation: &Operation,
    result: Option<ValueDefinition>,
    values: &HashMap<ValueId, ValueType>,
    resources: &HashMap<ResourceId, &ShaderResource>,
) -> Result<(), ValidationError> {
    let result_type = match result {
        Some(definition) if definition.ty.is_valid() => definition.ty,
        Some(definition) => return Err(ValidationError::InvalidValueType(definition.id)),
        None => {
            if matches!(operation, Operation::StorageStore { .. } | Operation::GuestRegisterStore { .. }) {
                ValueType::scalar(ScalarKind::Bool) // sentinel; store is checked below
            } else {
                return Err(ValidationError::MissingResult);
            }
        }
    };

    match operation {
        Operation::Constant { .. } => {
            if result.is_none() { return Err(ValidationError::MissingResult); }
        }
        Operation::Unary { op, operand } => {
            let input = get_type(*operand, values)?;
            if result_type != input { return Err(ValidationError::TypeMismatch); }
            let valid = match op {
                UnaryOp::Negate => input.scalar.is_integer() || input.scalar.is_float(),
                UnaryOp::BitwiseNot => input.scalar.is_integer(),
                UnaryOp::LogicalNot => input.scalar == ScalarKind::Bool,
                UnaryOp::FloatAbs | UnaryOp::FloatNegate | UnaryOp::FloatFlushToZero
                | UnaryOp::FloatSaturate | UnaryOp::FloatSqrt
                | UnaryOp::FloatReciprocal | UnaryOp::FloatReciprocalSqrt => input.scalar.is_float(),
            };
            if !valid { return Err(ValidationError::InvalidOperationType); }
        }
        Operation::Binary { op, lhs, rhs } => {
            let left = get_type(*lhs, values)?;
            let right = get_type(*rhs, values)?;
            if left != right || result_type != left {
                return Err(ValidationError::TypeMismatch);
            }
            let valid = match op {
                BinaryOp::IAdd | BinaryOp::ISub | BinaryOp::IMul => left.scalar.is_integer(),
                BinaryOp::FAdd | BinaryOp::FSub | BinaryOp::FMul | BinaryOp::FDiv => left.scalar.is_float(),
                BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor
                | BinaryOp::ShiftLeft | BinaryOp::ShiftRightLogical
                | BinaryOp::ShiftRightArithmetic => left.scalar.is_integer(),
            };
            if !valid { return Err(ValidationError::InvalidOperationType); }
        }
        Operation::Compare { lhs, rhs, .. } => {
            let left = get_type(*lhs, values)?;
            let right = get_type(*rhs, values)?;
            if left != right
                || result_type != ValueType::vector(ScalarKind::Bool, left.lanes)
            {
                return Err(ValidationError::TypeMismatch);
            }
        }
        Operation::Select { condition, on_true, on_false } => {
            let condition_type = get_type(*condition, values)?;
            let true_type = get_type(*on_true, values)?;
            let false_type = get_type(*on_false, values)?;
            if true_type != false_type || result_type != true_type {
                return Err(ValidationError::TypeMismatch);
            }
            if condition_type.scalar != ScalarKind::Bool
                || !(condition_type.lanes == 1 || condition_type.lanes == result_type.lanes)
            {
                return Err(ValidationError::InvalidConditionType);
            }
        }
        Operation::UniformLoad { resource, byte_offset } => {
            if get_resource(*resource, resources)?.kind != ResourceKind::UniformBuffer {
                return Err(ValidationError::ResourceKindMismatch(*resource));
            }
            if !get_type(*byte_offset, values)?.is_u32_scalar() {
                return Err(ValidationError::InvalidOperationType);
            }
        }
        Operation::TextureSample { texture, sampler, coordinates, mode } => {
            let image_kind = get_resource(*texture, resources)?.kind;
            if !matches!(
                image_kind,
                ResourceKind::SampledImageFloat
                    | ResourceKind::SampledImageSint
                    | ResourceKind::SampledImageUint
            ) {
                return Err(ValidationError::ResourceKindMismatch(*texture));
            }
            if get_resource(*sampler, resources)?.kind != ResourceKind::Sampler {
                return Err(ValidationError::ResourceKindMismatch(*sampler));
            }
            let coordinate_type = get_type(*coordinates, values)?;
            if !coordinate_type.scalar.is_float() {
                return Err(ValidationError::InvalidOperationType);
            }
            let expected_scalar = match image_kind {
                ResourceKind::SampledImageFloat => ScalarKind::F32,
                ResourceKind::SampledImageSint => ScalarKind::I32,
                ResourceKind::SampledImageUint => ScalarKind::U32,
                _ => return Err(ValidationError::ResourceKindMismatch(*texture)),
            };
            if result_type != ValueType::vector(expected_scalar, 4) {
                return Err(ValidationError::TypeMismatch);
            }
            match mode {
                SampleMode::ImplicitLod => {}
                SampleMode::ExplicitLod(lod) | SampleMode::Bias(lod) => {
                    if !get_type(*lod, values)?.scalar.is_float()
                        || get_type(*lod, values)?.lanes != 1
                    {
                        return Err(ValidationError::InvalidOperationType);
                    }
                }
                SampleMode::Gradients { dx, dy } => {
                    if get_type(*dx, values)? != coordinate_type
                        || get_type(*dy, values)? != coordinate_type
                    {
                        return Err(ValidationError::TypeMismatch);
                    }
                }
            }
        }
        Operation::StorageStore { resource, byte_offset, value } => {
            if result.is_some() { return Err(ValidationError::UnexpectedResult); }
            if get_resource(*resource, resources)?.kind != ResourceKind::StorageBuffer {
                return Err(ValidationError::ResourceKindMismatch(*resource));
            }
            if !get_type(*byte_offset, values)?.is_u32_scalar() {
                return Err(ValidationError::InvalidOperationType);
            }
            let _ = get_type(*value, values)?;
        }
        Operation::GuestRegisterLoad { .. } => {
            if result_type != ValueType::scalar(ScalarKind::F32) {
                return Err(ValidationError::InvalidOperationType);
            }
        }
        Operation::GuestPredicateLoad { predicate } => {
            if *predicate > 6 {
                return Err(ValidationError::InvalidGuestPredicate(*predicate));
            }
            if result_type != ValueType::scalar(ScalarKind::Bool) {
                return Err(ValidationError::InvalidOperationType);
            }
        }
        Operation::GuestConstantBufferLoad { index, byte_offset } => {
            if *index > 31 || *byte_offset < -32_768 || *byte_offset > 32_764 || *byte_offset % 4 != 0 {
                return Err(ValidationError::InvalidGuestConstantBuffer {
                    index: *index,
                    byte_offset: *byte_offset,
                });
            }
            if result_type != ValueType::scalar(ScalarKind::F32) {
                return Err(ValidationError::InvalidOperationType);
            }
        }
        Operation::GuestRegisterStore { register, value } => {
            if result.is_some() { return Err(ValidationError::UnexpectedResult); }
            if *register == 255 {
                return Err(ValidationError::InvalidGuestRegister(*register));
            }
            if get_type(*value, values)? != ValueType::scalar(ScalarKind::F32) {
                return Err(ValidationError::InvalidOperationType);
            }
        }
    }
    Ok(())
}

fn validate_edge(
    target: BlockId,
    arguments: &[ValueId],
    values: &HashMap<ValueId, ValueType>,
    blocks: &HashMap<BlockId, &BasicBlock>,
) -> Result<(), ValidationError> {
    let target_block = blocks.get(&target).ok_or(ValidationError::InvalidBranchTarget(target))?;
    if arguments.len() != target_block.parameters.len() {
        return Err(ValidationError::BranchArgumentCount);
    }
    for (argument, parameter) in arguments.iter().zip(&target_block.parameters) {
        if get_type(*argument, values)? != parameter.ty {
            return Err(ValidationError::BranchArgumentType);
        }
    }
    Ok(())
}

pub fn abi_self_check() -> bool {
    SHADER_IR_VERSION == 1
        && std::mem::size_of::<BlockId>() == 4
        && std::mem::size_of::<ValueId>() == 4
        && std::mem::size_of::<ResourceId>() == 4
        && ValueType::vector(ScalarKind::F32, 4).is_valid()
        && !ValueType::vector(ScalarKind::F32, 5).is_valid()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(id: u32, scalar: ScalarKind, lanes: u8) -> ValueDefinition {
        ValueDefinition { id: ValueId(id), ty: ValueType::vector(scalar, lanes) }
    }

    fn constant(id: u32, scalar: ScalarKind, lanes: u8) -> ShaderInstruction {
        ShaderInstruction {
            result: Some(definition(id, scalar, lanes)),
            operation: Operation::Constant { bits: [0; 4] },
        }
    }

    fn empty_vertex_module() -> ShaderModule {
        ShaderModule {
            stage: ShaderStage::Vertex,
            entry: BlockId(0),
            resources: Vec::new(),
            blocks: vec![BasicBlock {
                id: BlockId(0),
                parameters: Vec::new(),
                instructions: vec![constant(0, ScalarKind::F32, 4)],
                terminator: Terminator::Return,
            }],
        }
    }

    #[test]
    fn accepts_typed_vertex_value_program() {
        let mut module = empty_vertex_module();
        module.blocks[0].instructions.push(ShaderInstruction {
            result: Some(definition(1, ScalarKind::F32, 4)),
            operation: Operation::Unary { op: UnaryOp::FloatAbs, operand: ValueId(0) },
        });
        assert_eq!(module.validate(), Ok(()));
    }

    #[test]
    fn rejects_undefined_value_and_duplicate_ssa_identifier() {
        let mut module = empty_vertex_module();
        module.blocks[0].instructions.push(ShaderInstruction {
            result: Some(definition(1, ScalarKind::F32, 4)),
            operation: Operation::Unary { op: UnaryOp::FloatAbs, operand: ValueId(99) },
        });
        assert_eq!(module.validate(), Err(ValidationError::UndefinedValue(ValueId(99))));

        module.blocks[0].instructions[1] = constant(0, ScalarKind::F32, 4);
        assert_eq!(module.validate(), Err(ValidationError::DuplicateValue(ValueId(0))));
    }

    #[test]
    fn rejects_type_confusion_and_invalid_integer_float_operation() {
        let mut module = empty_vertex_module();
        module.blocks[0].instructions.push(ShaderInstruction {
            result: Some(definition(1, ScalarKind::I32, 4)),
            operation: Operation::Binary { op: BinaryOp::FAdd, lhs: ValueId(0), rhs: ValueId(0) },
        });
        assert_eq!(module.validate(), Err(ValidationError::TypeMismatch));

        module.blocks[0].instructions[1] = ShaderInstruction {
            result: Some(definition(1, ScalarKind::F32, 4)),
            operation: Operation::Binary { op: BinaryOp::IAdd, lhs: ValueId(0), rhs: ValueId(0) },
        };
        assert_eq!(module.validate(), Err(ValidationError::InvalidOperationType));
    }

    #[test]
    fn validates_block_arguments_and_rejects_wrong_branch_types() {
        let mut module = empty_vertex_module();
        module.blocks[0].terminator = Terminator::Branch {
            target: BlockId(1),
            arguments: vec![ValueId(0)],
        };
        module.blocks.push(BasicBlock {
            id: BlockId(1),
            parameters: vec![definition(1, ScalarKind::F32, 4)],
            instructions: Vec::new(),
            terminator: Terminator::Return,
        });
        assert_eq!(module.validate(), Ok(()));

        module.blocks[0].terminator = Terminator::Branch {
            target: BlockId(1),
            arguments: Vec::new(),
        };
        assert_eq!(module.validate(), Err(ValidationError::BranchArgumentCount));
    }

    #[test]
    fn rejects_duplicate_descriptor_bindings_and_missing_resources() {
        let mut module = empty_vertex_module();
        module.resources.push(ShaderResource {
            id: ResourceId(0), set: 0, binding: 3, kind: ResourceKind::UniformBuffer,
        });
        module.resources.push(ShaderResource {
            id: ResourceId(1), set: 0, binding: 3, kind: ResourceKind::Sampler,
        });
        assert_eq!(
            module.validate(),
            Err(ValidationError::DuplicateResourceBinding { set: 0, binding: 3 })
        );

        module.resources.pop();
        module.blocks[0].instructions.push(ShaderInstruction {
            result: Some(definition(1, ScalarKind::U32, 1)),
            operation: Operation::UniformLoad {
                resource: ResourceId(9),
                byte_offset: ValueId(0),
            },
        });
        assert_eq!(module.validate(), Err(ValidationError::MissingResource(ResourceId(9))));
    }

    #[test]
    fn discard_is_fragment_only() {
        let mut module = empty_vertex_module();
        module.blocks[0].terminator = Terminator::Discard;
        assert_eq!(module.validate(), Err(ValidationError::DiscardOutsideFragment));
        module.stage = ShaderStage::Fragment;
        assert_eq!(module.validate(), Ok(()));
    }

    #[test]
    fn abi_contract_is_stable() {
        assert!(abi_self_check());
    }
}
