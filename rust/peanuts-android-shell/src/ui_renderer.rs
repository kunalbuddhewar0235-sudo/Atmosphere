//! Batched 2D SDF Vulkan overlay renderer for the pure-Rust Switch UI.
//!
//! Uses a single pre-allocated, persistently mapped host-visible coherent
//! vertex buffer (`MAX_UI_VERTICES * 64 B` ≈ 1.5 MiB on Adreno 810 UMA) and
//! pure-Rust SPIR-V 1.3 shaders emitted by `switch_ui_spirv`. Zero per-frame
//! heap allocations, zero descriptor sets, zero runtime shader compilers.

use ash::{vk, Device};
use peanuts_graphics_core::switch_ui::{UiVertex, MAX_UI_VERTICES};
use peanuts_graphics_core::switch_ui_spirv::{emit_switch_ui_frag_spv, emit_switch_ui_vert_spv};
use std::sync::Arc;

pub struct SwitchUiVulkanRenderer {
    device: Arc<Device>,
    pipeline_layout: vk::PipelineLayout,
    vert_module: vk::ShaderModule,
    frag_module: vk::ShaderModule,
    pipeline: vk::Pipeline,
    pipeline_format: vk::Format,
    pipeline_render_pass: vk::RenderPass,
    vertex_buffer: vk::Buffer,
    vertex_memory: vk::DeviceMemory,
    vertex_mapped: *mut UiVertex,
    coherent: bool,
    capacity_vertices: usize,
}

impl SwitchUiVulkanRenderer {
    pub fn new(
        device: Arc<Device>,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        format: vk::Format,
        render_pass: vk::RenderPass,
    ) -> Result<Self, vk::Result> {
        let capacity_vertices = MAX_UI_VERTICES;
        let buffer_bytes = (capacity_vertices * core::mem::size_of::<UiVertex>()) as vk::DeviceSize;

        let buf_info = vk::BufferCreateInfo::default()
            .size(buffer_bytes)
            .usage(vk::BufferUsageFlags::VERTEX_BUFFER)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let vertex_buffer = unsafe { device.create_buffer(&buf_info, None)? };
        let req = unsafe { device.get_buffer_memory_requirements(vertex_buffer) };

        let preferred = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let fallback = vk::MemoryPropertyFlags::HOST_VISIBLE;
        let (mem_type_idx, coherent) = find_memory_type(&memory_properties, req.memory_type_bits, preferred)
            .map(|idx| (idx, true))
            .or_else(|| {
                find_memory_type(&memory_properties, req.memory_type_bits, fallback)
                    .map(|idx| (idx, false))
            })
            .ok_or(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)?;

        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_type_idx);
        let vertex_memory = match unsafe { device.allocate_memory(&alloc_info, None) } {
            Ok(mem) => mem,
            Err(err) => {
                unsafe { device.destroy_buffer(vertex_buffer, None) };
                return Err(err);
            }
        };
        if let Err(err) = unsafe { device.bind_buffer_memory(vertex_buffer, vertex_memory, 0) } {
            unsafe {
                device.free_memory(vertex_memory, None);
                device.destroy_buffer(vertex_buffer, None);
            }
            return Err(err);
        }
        let mapped_raw = match unsafe {
            device.map_memory(vertex_memory, 0, buffer_bytes, vk::MemoryMapFlags::empty())
        } {
            Ok(ptr) => ptr,
            Err(err) => {
                unsafe {
                    device.free_memory(vertex_memory, None);
                    device.destroy_buffer(vertex_buffer, None);
                }
                return Err(err);
            }
        };

        let layout_info = vk::PipelineLayoutCreateInfo::default();
        let pipeline_layout = match unsafe { device.create_pipeline_layout(&layout_info, None) } {
            Ok(layout) => layout,
            Err(err) => {
                unsafe {
                    device.unmap_memory(vertex_memory);
                    device.free_memory(vertex_memory, None);
                    device.destroy_buffer(vertex_buffer, None);
                }
                return Err(err);
            }
        };

        let vert_words = emit_switch_ui_vert_spv();
        let frag_words = emit_switch_ui_frag_spv();
        let vert_module = match create_shader_module(&device, &vert_words) {
            Ok(m) => m,
            Err(err) => {
                unsafe {
                    device.destroy_pipeline_layout(pipeline_layout, None);
                    device.unmap_memory(vertex_memory);
                    device.free_memory(vertex_memory, None);
                    device.destroy_buffer(vertex_buffer, None);
                }
                return Err(err);
            }
        };
        let frag_module = match create_shader_module(&device, &frag_words) {
            Ok(m) => m,
            Err(err) => {
                unsafe {
                    device.destroy_shader_module(vert_module, None);
                    device.destroy_pipeline_layout(pipeline_layout, None);
                    device.unmap_memory(vertex_memory);
                    device.free_memory(vertex_memory, None);
                    device.destroy_buffer(vertex_buffer, None);
                }
                return Err(err);
            }
        };

        let pipeline = match create_ui_pipeline(&device, pipeline_layout, vert_module, frag_module, render_pass) {
            Ok(p) => p,
            Err(err) => {
                unsafe {
                    device.destroy_shader_module(frag_module, None);
                    device.destroy_shader_module(vert_module, None);
                    device.destroy_pipeline_layout(pipeline_layout, None);
                    device.unmap_memory(vertex_memory);
                    device.free_memory(vertex_memory, None);
                    device.destroy_buffer(vertex_buffer, None);
                }
                return Err(err);
            }
        };

        Ok(Self {
            device,
            pipeline_layout,
            vert_module,
            frag_module,
            pipeline,
            pipeline_format: format,
            pipeline_render_pass: render_pass,
            vertex_buffer,
            vertex_memory,
            vertex_mapped: mapped_raw.cast::<UiVertex>(),
            coherent,
            capacity_vertices,
        })
    }

    pub fn ensure_pipeline(
        &mut self,
        format: vk::Format,
        render_pass: vk::RenderPass,
    ) -> Result<(), vk::Result> {
        if self.pipeline_format == format && self.pipeline_render_pass == render_pass {
            return Ok(());
        }
        let next = create_ui_pipeline(
            &self.device,
            self.pipeline_layout,
            self.vert_module,
            self.frag_module,
            render_pass,
        )?;
        unsafe {
            self.device.destroy_pipeline(self.pipeline, None);
        }
        self.pipeline = next;
        self.pipeline_format = format;
        self.pipeline_render_pass = render_pass;
        Ok(())
    }

    /// Upload and record a batched SDF frame inside an active render pass.
    pub fn record_draw(
        &mut self,
        cmd: vk::CommandBuffer,
        format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        vertices: &[UiVertex],
    ) -> Result<(), vk::Result> {
        let count = vertices.len().min(self.capacity_vertices);
        if count == 0 || extent.width == 0 || extent.height == 0 {
            return Ok(());
        }
        self.ensure_pipeline(format, render_pass)?;
        unsafe {
            core::ptr::copy_nonoverlapping(vertices.as_ptr(), self.vertex_mapped, count);
            if !self.coherent {
                let bytes = (count * core::mem::size_of::<UiVertex>()) as vk::DeviceSize;
                let range = [vk::MappedMemoryRange::default()
                    .memory(self.vertex_memory)
                    .offset(0)
                    .size(bytes)];
                self.device.flush_mapped_memory_ranges(&range)?;
            }
            self.device
                .cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
            let viewport = vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: extent.width as f32,
                height: extent.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            };
            let scissor = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent,
            };
            self.device.cmd_set_viewport(cmd, 0, &[viewport]);
            self.device.cmd_set_scissor(cmd, 0, &[scissor]);
            self.device
                .cmd_bind_vertex_buffers(cmd, 0, &[self.vertex_buffer], &[0]);
            self.device.cmd_draw(cmd, count as u32, 1, 0, 0);
        }
        Ok(())
    }
}

impl Drop for SwitchUiVulkanRenderer {
    fn drop(&mut self) {
        unsafe {
            let _ = self.device.device_wait_idle();
            if self.pipeline != vk::Pipeline::null() {
                self.device.destroy_pipeline(self.pipeline, None);
            }
            if self.frag_module != vk::ShaderModule::null() {
                self.device.destroy_shader_module(self.frag_module, None);
            }
            if self.vert_module != vk::ShaderModule::null() {
                self.device.destroy_shader_module(self.vert_module, None);
            }
            if self.pipeline_layout != vk::PipelineLayout::null() {
                self.device.destroy_pipeline_layout(self.pipeline_layout, None);
            }
            if !self.vertex_mapped.is_null() {
                self.device.unmap_memory(self.vertex_memory);
            }
            if self.vertex_buffer != vk::Buffer::null() {
                self.device.destroy_buffer(self.vertex_buffer, None);
            }
            if self.vertex_memory != vk::DeviceMemory::null() {
                self.device.free_memory(self.vertex_memory, None);
            }
        }
    }
}

fn find_memory_type(
    props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    required: vk::MemoryPropertyFlags,
) -> Option<u32> {
    for i in 0..props.memory_type_count {
        if (type_bits & (1 << i)) != 0
            && props.memory_types[i as usize]
                .property_flags
                .contains(required)
        {
            return Some(i);
        }
    }
    None
}

fn create_shader_module(device: &Device, words: &[u32]) -> Result<vk::ShaderModule, vk::Result> {
    let info = vk::ShaderModuleCreateInfo::default().code(words);
    unsafe { device.create_shader_module(&info, None) }
}

fn create_ui_pipeline(
    device: &Device,
    layout: vk::PipelineLayout,
    vert_module: vk::ShaderModule,
    frag_module: vk::ShaderModule,
    render_pass: vk::RenderPass,
) -> Result<vk::Pipeline, vk::Result> {
    let entry = c"main";
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vert_module)
            .name(entry),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(frag_module)
            .name(entry),
    ];

    let binding = [vk::VertexInputBindingDescription {
        binding: 0,
        stride: core::mem::size_of::<UiVertex>() as u32,
        input_rate: vk::VertexInputRate::VERTEX,
    }];
    let attributes = [
        vk::VertexInputAttributeDescription {
            location: 0,
            binding: 0,
            format: vk::Format::R32G32_SFLOAT,
            offset: 0,
        },
        vk::VertexInputAttributeDescription {
            location: 1,
            binding: 0,
            format: vk::Format::R32G32_SFLOAT,
            offset: 8,
        },
        vk::VertexInputAttributeDescription {
            location: 2,
            binding: 0,
            format: vk::Format::R32G32B32A32_SFLOAT,
            offset: 16,
        },
        vk::VertexInputAttributeDescription {
            location: 3,
            binding: 0,
            format: vk::Format::R32G32B32A32_SFLOAT,
            offset: 32,
        },
        vk::VertexInputAttributeDescription {
            location: 4,
            binding: 0,
            format: vk::Format::R32G32B32A32_SFLOAT,
            offset: 48,
        },
    ];
    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
        .vertex_binding_descriptions(&binding)
        .vertex_attribute_descriptions(&attributes);

    let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);

    let viewport_state = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);

    let rasterizer = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::CLOCKWISE)
        .line_width(1.0);

    let multisampling = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);

    let depth_stencil = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(false)
        .depth_write_enable(false);

    let blend_attachment = [vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(true)
        .src_color_blend_factor(vk::BlendFactor::SRC_ALPHA)
        .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .color_blend_op(vk::BlendOp::ADD)
        .src_alpha_blend_factor(vk::BlendFactor::ONE)
        .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .alpha_blend_op(vk::BlendOp::ADD)
        .color_write_mask(vk::ColorComponentFlags::RGBA)];
    let color_blending = vk::PipelineColorBlendStateCreateInfo::default()
        .attachments(&blend_attachment);

    let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic_state =
        vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

    let info = [vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&input_assembly)
        .viewport_state(&viewport_state)
        .rasterization_state(&rasterizer)
        .multisample_state(&multisampling)
        .depth_stencil_state(&depth_stencil)
        .color_blend_state(&color_blending)
        .dynamic_state(&dynamic_state)
        .layout(layout)
        .render_pass(render_pass)
        .subpass(0)];

    let created = unsafe {
        device.create_graphics_pipelines(vk::PipelineCache::null(), &info, None)
    };
    match created {
        Ok(pipes) => Ok(pipes[0]),
        Err((_pipes, err)) => Err(err),
    }
}
