//! Device-owned Vulkan compute-pipeline creation for the bounded Switch
//! SM53 FADD/FADD32I SPIR-V slice.
//!
//! This deliberately creates only the pipeline layout and compute pipeline
//! expected by maxwell_shader_spirv.rs: descriptor set 0 with three storage
//! buffers (GPRs, predicates and constant buffers). Descriptor allocation,
//! command recording, submission and dispatch are separate integration work.
//!
//! The Vulkan device is borrowed through ash's dispatch table. The caller must
//! keep the originating VkDevice alive and destroy this owner before it.

use crate::maxwell_shader_spirv::{SpirvEmitError, SpirvShaderModule};
use ash::{vk, Device};
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;

pub const SM53_FADD_STORAGE_BUFFER_BINDINGS: u32 = 3;
const SPIRV_OP_ENTRY_POINT: u16 = 15;
const SPIRV_OP_EXECUTION_MODE: u16 = 16;
const SPIRV_OP_TYPE_VECTOR: u16 = 23;
const SPIRV_OP_DECORATE: u16 = 71;
const SPIRV_OP_TYPE_POINTER: u16 = 32;
const SPIRV_OP_VARIABLE: u16 = 59;
const SPIRV_OP_MEMBER_DECORATE: u16 = 72;
const SPIRV_OP_TYPE_INT: u16 = 21;
const SPIRV_OP_TYPE_RUNTIME_ARRAY: u16 = 29;
const SPIRV_OP_TYPE_STRUCT: u16 = 30;
const SPIRV_DECORATION_BINDING: u32 = 33;
const SPIRV_DECORATION_DESCRIPTOR_SET: u32 = 34;
const SPIRV_DECORATION_BLOCK: u32 = 2;
const SPIRV_DECORATION_ARRAY_STRIDE: u32 = 6;
const SPIRV_DECORATION_OFFSET: u32 = 35;
const SPIRV_DECORATION_BUILT_IN: u32 = 11;
const SPIRV_BUILT_IN_GLOBAL_INVOCATION_ID: u32 = 28;
const SPIRV_EXECUTION_MODEL_COMPUTE: u32 = 5;
const SPIRV_EXECUTION_MODE_LOCAL_SIZE: u32 = 17;
const SPIRV_STORAGE_CLASS_INPUT: u32 = 1;
const SPIRV_STORAGE_CLASS_STORAGE_BUFFER: u32 = 12;
const MAX_BATCHED_LOCAL_SIZE_X: u32 = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VulkanComputePipelineError {
    InvalidSpirv(SpirvEmitError),
    UnsupportedSm53FaddComputeAbi,
    Vulkan(vk::Result),
    EmptyPipelineResult,
    AllocationFailure,
}


fn try_insert_map<K: Eq + Hash, V>(
    map: &mut HashMap<K, V>,
    key: K,
    value: V,
) -> Result<Option<V>, VulkanComputePipelineError> {
    if !map.contains_key(&key) {
        map.try_reserve(1)
            .map_err(|_| VulkanComputePipelineError::AllocationFailure)?;
    }
    Ok(map.insert(key, value))
}

fn try_insert_set<K: Eq + Hash>(
    set: &mut HashSet<K>,
    value: K,
) -> Result<bool, VulkanComputePipelineError> {
    if set.contains(&value) {
        return Ok(false);
    }
    set.try_reserve(1)
        .map_err(|_| VulkanComputePipelineError::AllocationFailure)?;
    Ok(set.insert(value))
}

fn validate_sm53_fadd_compute_abi(
    spirv: &SpirvShaderModule,
) -> Result<(u32, Option<u32>), VulkanComputePipelineError> {
    spirv
        .validate()
        .map_err(VulkanComputePipelineError::InvalidSpirv)?;

    let words = spirv.words();
    let mut cursor = 5usize;
    let mut compute_entry_id = None;
    let mut entry_count = 0usize;
    let mut entry_interfaces = HashSet::<u32>::new();
    let mut local_size_count = 0usize;
    let mut local_size_x = None;
    let mut descriptor_sets = HashMap::<u32, u32>::new();
    let mut descriptor_bindings = HashMap::<u32, u32>::new();
    let mut pointer_types = HashMap::<u32, (u32, u32)>::new();
    let mut vector_types = HashMap::<u32, (u32, u32)>::new();
    let mut builtins = HashMap::<u32, u32>::new();
    let mut structure_members = HashMap::<u32, Vec<u32>>::new();
    let mut runtime_array_elements = HashMap::<u32, u32>::new();
    let mut array_strides = HashMap::<u32, u32>::new();
    let mut member_offsets = HashMap::<(u32, u32), u32>::new();
    let mut unsigned_u32_types = HashSet::<u32>::new();
    let mut block_structs = HashSet::<u32>::new();
    let mut variables = HashMap::<u32, (u32, u32)>::new();

    while cursor < words.len() {
        let first = words[cursor];
        let word_count = (first >> 16) as usize;
        let opcode = (first & 0xffff) as u16;
        let end = cursor
            .checked_add(word_count)
            .ok_or(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi)?;
        if word_count == 0 || end > words.len() {
            return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
        }
        let operands = &words[cursor + 1..end];

        match opcode {
            SPIRV_OP_ENTRY_POINT => {
                // Serial shaders have no interface variables. Batched shaders
                // expose exactly one GlobalInvocationId input variable.
                if (operands.len() == 4 || operands.len() == 5)
                    && operands[0] == SPIRV_EXECUTION_MODEL_COMPUTE
                    && operands[2] == u32::from_le_bytes(*b"main")
                    && operands[3] == 0
                {
                    entry_count += 1;
                    compute_entry_id = Some(operands[1]);
                    if operands.len() == 5 && !try_insert_set(&mut entry_interfaces, operands[4])? {
                        return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                    }
                } else {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
            }
            SPIRV_OP_EXECUTION_MODE => {
                if operands.len() == 5
                    && Some(operands[0]) == compute_entry_id
                    && operands[1] == SPIRV_EXECUTION_MODE_LOCAL_SIZE
                    && operands[2] > 0
                    && operands[2] <= MAX_BATCHED_LOCAL_SIZE_X
                    && (operands[2] == 1 || operands[2].is_power_of_two())
                    && operands[3] == 1
                    && operands[4] == 1
                {
                    local_size_count += 1;
                    local_size_x = Some(operands[2]);
                } else {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
            }
            SPIRV_OP_DECORATE => {
                if operands.len() < 2 {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
                match operands[1] {
                    SPIRV_DECORATION_DESCRIPTOR_SET => {
                        if operands.len() != 3
                            || try_insert_map(&mut descriptor_sets, operands[0], operands[2])?.is_some()
                        {
                            return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                        }
                    }
                    SPIRV_DECORATION_BINDING => {
                        if operands.len() != 3
                            || try_insert_map(&mut descriptor_bindings, operands[0], operands[2])?.is_some()
                        {
                            return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                        }
                    }
                    SPIRV_DECORATION_BLOCK => {
                        if operands.len() != 2 || !try_insert_set(&mut block_structs, operands[0])? {
                            return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                        }
                    }
                    SPIRV_DECORATION_ARRAY_STRIDE => {
                        if operands.len() != 3
                            || try_insert_map(&mut array_strides, operands[0], operands[2])?.is_some()
                        {
                            return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                        }
                    }
                    SPIRV_DECORATION_BUILT_IN => {
                        if operands.len() != 3
                            || try_insert_map(&mut builtins, operands[0], operands[2])?.is_some()
                        {
                            return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                        }
                    }
                    _ => {}
                }
            }
            SPIRV_OP_MEMBER_DECORATE => {
                if operands.len() < 3 {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
                if operands[2] == SPIRV_DECORATION_OFFSET {
                    if operands.len() != 4
                        || try_insert_map(
                            &mut member_offsets,
                            (operands[0], operands[1]),
                            operands[3],
                        )?.is_some()
                    {
                        return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                    }
                }
            }
            SPIRV_OP_TYPE_INT => {
                if operands.len() != 3 {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
                if operands[1] == 32 && operands[2] == 0 {
                    try_insert_set(&mut unsigned_u32_types, operands[0])?;
                }
            }
            SPIRV_OP_TYPE_VECTOR => {
                if operands.len() != 3
                    || try_insert_map(&mut vector_types, operands[0], (operands[1], operands[2]))?.is_some()
                {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
            }
            SPIRV_OP_TYPE_RUNTIME_ARRAY => {
                if operands.len() != 2
                    || try_insert_map(&mut runtime_array_elements, operands[0], operands[1])?.is_some()
                {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
            }
            SPIRV_OP_TYPE_STRUCT => {
                if operands.len() < 2 {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
                let mut members = Vec::new();
                members.try_reserve_exact(operands.len() - 1)
                    .map_err(|_| VulkanComputePipelineError::AllocationFailure)?;
                members.extend_from_slice(&operands[1..]);
                if try_insert_map(&mut structure_members, operands[0], members)?.is_some() {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
            }
            SPIRV_OP_TYPE_POINTER => {
                if operands.len() != 3
                    || try_insert_map(&mut pointer_types, operands[0], (operands[1], operands[2]))?.is_some()
                {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
            }
            SPIRV_OP_VARIABLE => {
                if (operands.len() != 3 && operands.len() != 4)
                    || try_insert_map(&mut variables, operands[1], (operands[0], operands[2]))?.is_some()
                {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
            }
            _ => {}
        }
        cursor = end;
    }

    let batched = !builtins.is_empty();
    let batch_lane_count = spirv.batch_lane_count;
    if batched != batch_lane_count.is_some()
        || batch_lane_count.is_some_and(|count| {
            count == 0 || local_size_x.map_or(true, |size| size == 0 || count % size != 0)
        })
        || entry_count != 1
        || local_size_count != 1
        || descriptor_sets.len() != 3
        || descriptor_bindings.len() != 3
        || descriptor_sets.len() != descriptor_bindings.len()
        || descriptor_sets.keys().any(|key| !descriptor_bindings.contains_key(key))
        || builtins.len() > 1
        || entry_interfaces.len() != builtins.len()
        || entry_interfaces.iter().any(|id| !builtins.contains_key(id))
        || variables.len() != 3 + builtins.len()
        || (batched && local_size_x.unwrap_or(0) <= 1)
        || (!batched && local_size_x != Some(1))
    {
        return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
    }

    if let Some((&variable_id, &builtin)) = builtins.iter().next() {
        if builtin != SPIRV_BUILT_IN_GLOBAL_INVOCATION_ID {
            return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
        }
        let (pointer_type, storage_class) =
            variables.get(&variable_id).copied().unwrap_or((0, 0));
        let (pointer_storage, vector_type) =
            pointer_types.get(&pointer_type).copied().unwrap_or((0, 0));
        let (component_type, component_count) =
            vector_types.get(&vector_type).copied().unwrap_or((0, 0));
        if storage_class != SPIRV_STORAGE_CLASS_INPUT
            || pointer_storage != SPIRV_STORAGE_CLASS_INPUT
            || !unsigned_u32_types.contains(&component_type)
            || component_count != 3
        {
            return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
        }
    }

    let mut bindings = Vec::new();
    bindings.try_reserve_exact(SM53_FADD_STORAGE_BUFFER_BINDINGS as usize)
        .map_err(|_| VulkanComputePipelineError::AllocationFailure)?;
    let mut shared_block_type = None;
    for (variable_id, binding) in &descriptor_bindings {
        let set = descriptor_sets.get(variable_id).copied();
        let (pointer_type, storage_class) =
            variables.get(variable_id).copied().unwrap_or((0, 0));
        let (pointer_storage, pointee_type) =
            pointer_types.get(&pointer_type).copied().unwrap_or((0, 0));
        let members = structure_members.get(&pointee_type);
        let storage_array = members.and_then(|members| {
            if members.len() == 1 {
                runtime_array_elements.get(&members[0]).copied().map(|element| (members[0], element))
            } else {
                None
            }
        });
        let Some((array_type, element_type)) = storage_array else {
            return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
        };
        if set != Some(0)
            || storage_class != SPIRV_STORAGE_CLASS_STORAGE_BUFFER
            || pointer_storage != SPIRV_STORAGE_CLASS_STORAGE_BUFFER
            || !block_structs.contains(&pointee_type)
            || array_strides.get(&array_type) != Some(&4)
            || member_offsets.get(&(pointee_type, 0)) != Some(&0)
            || !unsigned_u32_types.contains(&element_type)
            || shared_block_type.is_some_and(|existing| existing != pointee_type)
        {
            return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
        }
        shared_block_type = Some(pointee_type);
        bindings.push(*binding);
    }
    bindings.sort_unstable();
    if bindings.as_slice() != &[0, 1, 2] {
        return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
    }

    Ok((local_size_x.unwrap_or(0), batch_lane_count))
}

struct PartialComputePipeline {
    device: Arc<Device>,
    shader_module: vk::ShaderModule,
    descriptor_set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
}

impl PartialComputePipeline {
    fn new(device: Arc<Device>) -> Self {
        Self {
            device,
            shader_module: vk::ShaderModule::null(),
            descriptor_set_layout: vk::DescriptorSetLayout::null(),
            pipeline_layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
        }
    }
}

impl Drop for PartialComputePipeline {
    fn drop(&mut self) {
        unsafe {
            if self.pipeline != vk::Pipeline::null() {
                self.device.destroy_pipeline(self.pipeline, None);
            }
            if self.pipeline_layout != vk::PipelineLayout::null() {
                self.device.destroy_pipeline_layout(self.pipeline_layout, None);
            }
            if self.descriptor_set_layout != vk::DescriptorSetLayout::null() {
                self.device.destroy_descriptor_set_layout(self.descriptor_set_layout, None);
            }
            if self.shader_module != vk::ShaderModule::null() {
                self.device.destroy_shader_module(self.shader_module, None);
            }
        }
    }
}

/// Owns the exact descriptor-set layout, pipeline layout and compute pipeline
/// required by the current three-storage-buffer SM53 FADD shader ABI.
///
/// This does not allocate descriptors or submit work. The retained ash Device
/// keeps dispatch pointers alive, but does not extend the lifetime of VkDevice.
pub struct OwnedVulkanComputePipeline<'device> {
    device: &'device Arc<Device>,
    descriptor_set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    local_size_x: u32,
    batch_lane_count: Option<u32>,
    _not_send_or_sync: core::marker::PhantomData<*mut ()>,
}

impl<'device> OwnedVulkanComputePipeline<'device> {
    /// Create a compute pipeline from the project's validated FADD SPIR-V.
    ///
    /// The function rejects modules that do not have the exact compute entry
    /// point, local size and descriptor ABI emitted by maxwell_shader_spirv.
    pub fn create(
        device: &'device Arc<Device>,
        spirv: &SpirvShaderModule,
    ) -> Result<Self, VulkanComputePipelineError> {
        let (local_size_x, batch_lane_count) = validate_sm53_fadd_compute_abi(spirv)?;

        let mut partial = PartialComputePipeline::new(Arc::clone(&device));
        let shader_info = vk::ShaderModuleCreateInfo::default().code(spirv.words());
        partial.shader_module = unsafe {
            device.create_shader_module(&shader_info, None)
                .map_err(VulkanComputePipelineError::Vulkan)?
        };

        let bindings = [
            vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
            vk::DescriptorSetLayoutBinding::default()
                .binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
            vk::DescriptorSetLayoutBinding::default()
                .binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
        ];
        let descriptor_info = vk::DescriptorSetLayoutCreateInfo::default()
            .bindings(&bindings);
        partial.descriptor_set_layout = unsafe {
            device.create_descriptor_set_layout(&descriptor_info, None)
                .map_err(VulkanComputePipelineError::Vulkan)?
        };

        let set_layouts = [partial.descriptor_set_layout];
        let layout_info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&set_layouts);
        partial.pipeline_layout = unsafe {
            device.create_pipeline_layout(&layout_info, None)
                .map_err(VulkanComputePipelineError::Vulkan)?
        };

        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(partial.shader_module)
            .name(c"main");
        let pipeline_info = vk::ComputePipelineCreateInfo::default()
            .stage(stage)
            .layout(partial.pipeline_layout)
            .base_pipeline_index(-1);
        let mut pipelines = match unsafe {
            device.create_compute_pipelines(vk::PipelineCache::null(), &[pipeline_info], None)
        } {
            Ok(pipelines) => pipelines,
            Err((created, error)) => {
                for pipeline in created {
                    if pipeline != vk::Pipeline::null() {
                        unsafe { device.destroy_pipeline(pipeline, None); }
                    }
                }
                return Err(VulkanComputePipelineError::Vulkan(error));
            }
        };
        let Some(pipeline) = pipelines.pop() else {
            return Err(VulkanComputePipelineError::EmptyPipelineResult);
        };
        for extra in pipelines {
            if extra != vk::Pipeline::null() {
                unsafe { device.destroy_pipeline(extra, None); }
            }
        }
        partial.pipeline = pipeline;

        // Vulkan permits shader modules to be destroyed after pipeline creation.
        // Release it now; only the pipeline and layout objects remain owned.
        unsafe { device.destroy_shader_module(partial.shader_module, None); }
        partial.shader_module = vk::ShaderModule::null();

        let owned = Self {
            device,
            descriptor_set_layout: partial.descriptor_set_layout,
            pipeline_layout: partial.pipeline_layout,
            pipeline: partial.pipeline,
            local_size_x,
            batch_lane_count,
            _not_send_or_sync: core::marker::PhantomData,
        };
        partial.descriptor_set_layout = vk::DescriptorSetLayout::null();
        partial.pipeline_layout = vk::PipelineLayout::null();
        partial.pipeline = vk::Pipeline::null();
        Ok(owned)
    }

    pub fn pipeline(&self) -> vk::Pipeline {
        self.pipeline
    }

    pub fn pipeline_layout(&self) -> vk::PipelineLayout {
        self.pipeline_layout
    }

    pub fn descriptor_set_layout(&self) -> vk::DescriptorSetLayout {
        self.descriptor_set_layout
    }

    pub const fn descriptor_binding_count(&self) -> u32 {
        SM53_FADD_STORAGE_BUFFER_BINDINGS
    }

    /// Validated LocalSize.x declared by the owned SPIR-V compute module.
    pub const fn local_size_x(&self) -> u32 {
        self.local_size_x
    }

    /// Lane stride embedded in the batched shader, or None for the serial ABI.
    pub const fn batch_lane_count(&self) -> Option<u32> {
        self.batch_lane_count
    }
}

impl Drop for OwnedVulkanComputePipeline<'_> {
    fn drop(&mut self) {
        unsafe {
            if self.pipeline != vk::Pipeline::null() {
                self.device.destroy_pipeline(self.pipeline, None);
                self.pipeline = vk::Pipeline::null();
            }
            if self.pipeline_layout != vk::PipelineLayout::null() {
                self.device.destroy_pipeline_layout(self.pipeline_layout, None);
                self.pipeline_layout = vk::PipelineLayout::null();
            }
            if self.descriptor_set_layout != vk::DescriptorSetLayout::null() {
                self.device.destroy_descriptor_set_layout(self.descriptor_set_layout, None);
                self.descriptor_set_layout = vk::DescriptorSetLayout::null();
            }
        }
    }
}

pub fn abi_self_check() -> bool {
    SM53_FADD_STORAGE_BUFFER_BINDINGS == 3
        && vk::DescriptorType::STORAGE_BUFFER.as_raw() == 7
        && vk::ShaderStageFlags::COMPUTE.as_raw() == 0x20
}
