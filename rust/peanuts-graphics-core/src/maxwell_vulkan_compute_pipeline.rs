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
use ash::{vk, vk::Handle, Device};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const SM53_FADD_STORAGE_BUFFER_BINDINGS: u32 = 3;
const SPIRV_OP_ENTRY_POINT: u16 = 15;
const SPIRV_OP_EXECUTION_MODE: u16 = 16;
const SPIRV_OP_DECORATE: u16 = 71;
const SPIRV_OP_TYPE_POINTER: u16 = 32;
const SPIRV_OP_VARIABLE: u16 = 59;
const SPIRV_DECORATION_BINDING: u32 = 33;
const SPIRV_DECORATION_DESCRIPTOR_SET: u32 = 34;
const SPIRV_EXECUTION_MODEL_COMPUTE: u32 = 5;
const SPIRV_EXECUTION_MODE_LOCAL_SIZE: u32 = 17;
const SPIRV_STORAGE_CLASS_STORAGE_BUFFER: u32 = 12;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VulkanComputePipelineError {
    InvalidSpirv(SpirvEmitError),
    UnsupportedSm53FaddComputeAbi,
    Vulkan(vk::Result),
    EmptyPipelineResult,
}

fn validate_sm53_fadd_compute_abi(
    spirv: &SpirvShaderModule,
) -> Result<(), VulkanComputePipelineError> {
    spirv
        .validate()
        .map_err(VulkanComputePipelineError::InvalidSpirv)?;

    let words = spirv.words();
    let mut cursor = 5usize;
    let mut compute_entry_id = None;
    let mut entry_count = 0usize;
    let mut local_size_count = 0usize;
    let mut descriptor_sets = BTreeMap::<u32, u32>::new();
    let mut descriptor_bindings = BTreeMap::<u32, u32>::new();
    let mut pointer_storage_classes = BTreeMap::<u32, u32>::new();
    let mut variables = BTreeMap::<u32, (u32, u32)>::new();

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
                // The supported emitter writes exactly: GLCompute, function,
                // "main\0" (two words), with no additional interface operands.
                if operands.len() == 4
                    && operands[0] == SPIRV_EXECUTION_MODEL_COMPUTE
                    && operands[2] == u32::from_le_bytes(*b"main")
                    && operands[3] == 0
                {
                    entry_count += 1;
                    compute_entry_id = Some(operands[1]);
                } else {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
            }
            SPIRV_OP_EXECUTION_MODE => {
                if operands.len() == 5
                    && Some(operands[0]) == compute_entry_id
                    && operands[1] == SPIRV_EXECUTION_MODE_LOCAL_SIZE
                    && operands[2] == 1
                    && operands[3] == 1
                    && operands[4] == 1
                {
                    local_size_count += 1;
                } else {
                    // This backend accepts only the exact one-invocation
                    // execution mode emitted for the current diagnostic slice.
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
            }
            SPIRV_OP_DECORATE => {
                if operands.len() == 3 {
                    match operands[1] {
                        SPIRV_DECORATION_DESCRIPTOR_SET => {
                            if descriptor_sets.insert(operands[0], operands[2]).is_some() {
                                return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                            }
                        }
                        SPIRV_DECORATION_BINDING => {
                            if descriptor_bindings.insert(operands[0], operands[2]).is_some() {
                                return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                            }
                        }
                        _ => {}
                    }
                }
            }
            SPIRV_OP_TYPE_POINTER => {
                if operands.len() == 3
                    && pointer_storage_classes
                        .insert(operands[0], operands[1])
                        .is_some()
                {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
            }
            SPIRV_OP_VARIABLE => {
                if operands.len() >= 3
                    && variables
                        .insert(operands[1], (operands[0], operands[2]))
                        .is_some()
                {
                    return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
                }
            }
            _ => {}
        }
        cursor = end;
    }

    if entry_count != 1 || local_size_count != 1 || variables.len() != 3
        || descriptor_sets.len() != 3 || descriptor_bindings.len() != 3
        || descriptor_sets.keys().ne(descriptor_bindings.keys())
    {
        return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
    }

    let mut bindings = Vec::with_capacity(SM53_FADD_STORAGE_BUFFER_BINDINGS as usize);
    for (variable_id, binding) in &descriptor_bindings {
        let set = descriptor_sets.get(variable_id).copied();
        let (pointer_type, storage_class) = variables.get(variable_id).copied().unwrap_or((0, 0));
        let pointer_storage = pointer_storage_classes.get(&pointer_type).copied();
        if set != Some(0)
            || storage_class != SPIRV_STORAGE_CLASS_STORAGE_BUFFER
            || pointer_storage != Some(SPIRV_STORAGE_CLASS_STORAGE_BUFFER)
        {
            return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
        }
        bindings.push(*binding);
    }
    bindings.sort_unstable();
    if bindings.as_slice() != &[0, 1, 2] {
        return Err(VulkanComputePipelineError::UnsupportedSm53FaddComputeAbi);
    }

    Ok(())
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
        validate_sm53_fadd_compute_abi(spirv)?;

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
        partial.pipeline = pipelines.pop()
            .ok_or(VulkanComputePipelineError::EmptyPipelineResult)?;

        // Vulkan permits shader modules to be destroyed after pipeline creation.
        // Release it now; only the pipeline and layout objects remain owned.
        unsafe { device.destroy_shader_module(partial.shader_module, None); }
        partial.shader_module = vk::ShaderModule::null();

        let owned = Self {
            device,
            descriptor_set_layout: partial.descriptor_set_layout,
            pipeline_layout: partial.pipeline_layout,
            pipeline: partial.pipeline,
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
