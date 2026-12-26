//! Rust-owned emulator runtime foundation.
//!
//! Guest virtual memory, executable loading, and the first AArch64 interpreter
//! are Rust modules with no native implementation bridge. Remaining application
//! and upstream native components are migration work, not part of this crate's
//! completed Rust surface.
//! Rust support core for the existing Android/C++ graphics runtime.
//!
//! This crate owns bounded policies and data structures migrated from the
//! native runtime. Vulkan handles and remaining upstream compatibility
//! boundaries stay in their existing owners until migrated deliberately.

pub mod graphics_batch;
pub mod memory;
pub mod memory_pools;
pub mod layered_fs;
pub mod cheat_vm;
pub mod mounted_title_fs;
pub mod diagnostic_input;
pub mod runtime_policy;
pub mod submission_tracker;
pub mod resource_registry;
pub mod maxwell_pushbuffer;
pub mod maxwell_render_state;
pub mod maxwell_render_target;
pub mod maxwell_b_state_core;
pub mod maxwell_command_processor;
pub mod maxwell_draw_validation;
pub mod maxwell_vertex_format;
pub mod maxwell_shader_ir;
pub mod maxwell_shader_program;
pub mod maxwell_shader_state;
pub mod maxwell_pipeline_state;
pub mod maxwell_guest_shader_program;
pub mod maxwell_vulkan_draw_description;
pub mod maxwell_shader_execution_context;
pub mod maxwell_shader_instruction;
pub mod maxwell_shader_frontend;
pub mod maxwell_shader_opcode;
pub mod maxwell_shader_operand;
pub mod maxwell_sm53_fadd;
pub mod maxwell_sph;
pub mod maxwell_gm20b_graphics;
pub mod maxwell_shader_spirv;
pub mod maxwell_graphics_spirv;
pub mod maxwell_texture_desc;
pub mod maxwell_texture_upload;
pub mod maxwell_live_draw_resources;
pub mod maxwell_texture_state;
pub mod maxwell_guest_texture_resources;
pub mod maxwell_vulkan_graphics_pipeline;
pub mod maxwell_vulkan_shader;
pub mod maxwell_vulkan_shader_cache;
pub mod maxwell_vulkan_compute_pipeline;
#[cfg(target_os = "android")]
pub mod maxwell_vulkan_compute_executor;
#[cfg(target_os = "android")]
pub mod maxwell_vulkan_compute_dispatch;
#[cfg(target_os = "android")]
pub mod maxwell_vulkan_compute_batch;
pub mod parallel_runtime_contracts;
pub mod tegra_gpu_address_space;
pub mod tegra_gpu_memory;
pub mod ash_vulkan_memory;
pub mod ash_vulkan_device;
pub mod ash_vulkan_ffi;
pub mod cnmt;
pub mod cnmt_catalog;
pub mod cnmt_patch;
pub mod cnmt_extended_header;
pub mod cnmt_digest;
pub mod cnmt_title_loader;
pub mod nca_section_integrity;
pub mod nca_main_header;
pub mod nca_prod_keys;
pub mod nca_crypto;
pub mod nca_header_signature;
pub mod nca_ctr_reader;
pub mod nca_fs_header;
pub mod nca_filesystem;
pub mod nca_title_keys;
pub mod es_rsa;
pub mod ticket;
pub mod ticket_pki;
pub mod ticket_keys;
pub mod title_program_loader;
pub mod npdm;
pub mod npdm_title_loader;
pub mod nso;
pub mod nso_loader;
pub mod nso_title_loader;
pub mod nso_mod0;
pub mod mod0;
pub mod guest_memory;
pub mod guest_memory_budget;
pub mod guest_gpu_memory_map;
pub mod nvdrv;
pub mod nvhost_syncpoint;
pub mod live_gpu_frame_coordinator;
pub mod process_nvdrv_memory;
pub mod hid_input;
pub mod hid_shared_memory;
pub mod horizon_ipc;
pub mod romfs;
pub mod nca_romfs;
pub mod bktr;
pub mod horizon_fsp;
pub mod horizon_am;
pub mod horizon_vi;
pub mod horizon_nvnflinger;
pub mod horizon_audren;
pub mod audren_mixer;
pub mod horizon_sys_services;
pub mod horizon_boot_services;
pub mod elf_loader;
pub mod guest_elf_runtime;
pub mod guest_process_runtime;
pub mod authenticated_title_runtime;
pub mod a64_cpu;
pub mod a64_ext;
pub mod a64_simd_lse;
pub mod a64_fp;
pub mod a64_fp_ext;
pub mod a64_block_cache;
pub mod a64_jit_arm64;
pub mod horizon_svc;
pub mod guest_sync_abi;
pub mod guest_sync_runtime;
pub mod guest_handles;
pub mod guest_process;
pub mod guest_process_manager;
pub mod guest_process_coordinator;
pub mod guest_thread_create;
pub mod guest_thread_resources;
pub mod guest_thread_transaction;
pub mod guest_scheduler;
pub mod package;
pub mod metadata_nca_loader;
pub mod title_catalog;
pub mod nacp;
pub mod persistent_cache;
#[cfg(unix)]
pub mod android_title_session;
#[cfg(unix)]
pub mod package_fd;
mod sha256;
mod sha1;

const ABI_VERSION: u32 = 1;

fn package_fd_abi_self_check() -> bool {
    #[cfg(unix)]
    {
        package_fd::abi_self_check()
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn android_title_session_abi_self_check() -> bool {
    #[cfg(unix)]
    {
        android_title_session::abi_self_check()
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Returns the version of the C ABI exported by this crate.
#[no_mangle]
pub extern "C" fn peanuts_rust_core_abi_version() -> u32 {
    ABI_VERSION
}

/// Verifies the ARM64 ABI and the default memory-manager configuration.
#[no_mangle]
pub extern "C" fn peanuts_rust_core_self_check() -> i32 {
    i32::from(
        core::mem::size_of::<usize>() == core::mem::size_of::<u64>()
            && memory::abi_self_check()
            && memory_pools::abi_self_check()
            && diagnostic_input::abi_self_check()
            && guest_memory::thread_local_abi_self_check()
            && guest_memory_budget::abi_self_check()
            && guest_gpu_memory_map::abi_self_check()
            && nvdrv::abi_self_check()
            && nvhost_syncpoint::abi_self_check()
            && live_gpu_frame_coordinator::abi_self_check()
            && process_nvdrv_memory::abi_self_check()
            && hid_shared_memory::abi_self_check()
            && horizon_ipc::abi_self_check()
            && romfs::abi_self_check()
            && nca_romfs::abi_self_check()
            && bktr::abi_self_check()
            && layered_fs::abi_self_check()
            && cheat_vm::abi_self_check()
            && mounted_title_fs::abi_self_check()
            && horizon_fsp::abi_self_check()
            && horizon_am::abi_self_check()
            && horizon_vi::abi_self_check()
            && horizon_nvnflinger::abi_self_check()
            && horizon_audren::abi_self_check()
            && audren_mixer::abi_self_check()
            && horizon_sys_services::abi_self_check()
            && horizon_boot_services::abi_self_check()
            && elf_loader::abi_self_check()
            && guest_elf_runtime::abi_self_check()
            && guest_process_runtime::abi_self_check()
            && authenticated_title_runtime::AuthenticatedTitleRuntime::abi_self_check()
            && graphics_batch::abi_self_check()
            && resource_registry::abi_self_check()
            && maxwell_pushbuffer::abi_self_check()
            && maxwell_render_state::abi_self_check()
            && maxwell_render_target::abi_self_check()
            && maxwell_b_state_core::abi_self_check()
            && maxwell_command_processor::abi_self_check()
            && maxwell_draw_validation::abi_self_check()
            && maxwell_vertex_format::abi_self_check()
            && maxwell_shader_ir::abi_self_check()
            && maxwell_shader_program::abi_self_check()
            && maxwell_shader_state::abi_self_check()
            && maxwell_pipeline_state::abi_self_check()
            && maxwell_guest_shader_program::abi_self_check()
            && maxwell_vulkan_draw_description::abi_self_check()
            && maxwell_shader_execution_context::MaxwellShaderExecutionContext::abi_self_check()
            && maxwell_shader_instruction::abi_self_check()
            && maxwell_shader_frontend::abi_self_check()
            && maxwell_shader_opcode::abi_self_check()
            && maxwell_shader_operand::abi_self_check()
            && maxwell_sm53_fadd::abi_self_check()
            && maxwell_sph::abi_self_check()
            && maxwell_gm20b_graphics::abi_self_check()
            && maxwell_shader_spirv::abi_self_check()
            && maxwell_graphics_spirv::abi_self_check()
            && maxwell_texture_desc::abi_self_check()
            && maxwell_texture_upload::abi_self_check()
            && maxwell_live_draw_resources::abi_self_check()
            && maxwell_texture_state::abi_self_check()
            && maxwell_guest_texture_resources::abi_self_check()
            && maxwell_vulkan_graphics_pipeline::abi_self_check()
            && maxwell_vulkan_shader::abi_self_check()
            && maxwell_vulkan_shader_cache::abi_self_check()
            && maxwell_vulkan_compute_pipeline::abi_self_check()
            && parallel_runtime_contracts::abi_self_check()
            && tegra_gpu_address_space::TegraGpuAddressSpace::abi_self_check()
            && tegra_gpu_memory::abi_self_check()
            && ash_vulkan_memory::abi_self_check()
            && ash_vulkan_device::abi_self_check()
            && ash_vulkan_ffi::abi_self_check()
            && cnmt::abi_self_check()
            && cnmt_catalog::abi_self_check()
            && cnmt_patch::abi_self_check()
            && cnmt_extended_header::abi_self_check()
            && cnmt_digest::abi_self_check()
            && cnmt_title_loader::abi_self_check()
            && nca_section_integrity::abi_self_check()
            && nca_main_header::abi_self_check()
            && nca_prod_keys::abi_self_check()
            && nca_crypto::abi_self_check()
            && nca_header_signature::abi_self_check()
            && nca_ctr_reader::abi_self_check()
            && nca_fs_header::abi_self_check()
            && nca_filesystem::abi_self_check()
            && nca_title_keys::abi_self_check()
            && ticket::abi_self_check()
            && ticket_pki::abi_self_check()
            && ticket_keys::abi_self_check()
            && es_rsa::abi_self_check()
            && title_program_loader::abi_self_check()
            && npdm::abi_self_check()
            && npdm_title_loader::abi_self_check()
            && nso::abi_self_check()
            && nso_loader::abi_self_check()
            && nso_title_loader::abi_self_check()
            && nso_mod0::abi_self_check()
            && mod0::abi_self_check()
            && horizon_svc::abi_self_check()
            && a64_ext::abi_self_check()
            && a64_simd_lse::abi_self_check()
            && a64_fp_ext::abi_self_check()
            && a64_block_cache::abi_self_check()
            && a64_jit_arm64::abi_self_check()
            && guest_sync_abi::GuestSyncSvcAbi::abi_self_check()
            && guest_sync_runtime::GuestSyncRuntime::abi_self_check()
            && guest_handles::GuestHandleTable::abi_self_check()
            && guest_thread_create::GuestThreadCreatePlan::abi_self_check()
            && guest_thread_resources::GuestProcessorSlotPool::abi_self_check()
            && guest_thread_resources::GuestThreadLocalRegionRegistry::abi_self_check()
            && guest_thread_transaction::GuestThreadResourceManager::abi_self_check()
            && guest_process::GuestProcessSession::abi_self_check()
            && guest_process_manager::GuestProcessManager::abi_self_check()
            && guest_process_coordinator::GuestProcessSessionCoordinator::abi_self_check()
            && guest_scheduler::GuestRoundRobinScheduler::abi_self_check()
            && package_fd_abi_self_check()
            && metadata_nca_loader::abi_self_check()
            && title_catalog::abi_self_check()
            && nacp::abi_self_check()
            && persistent_cache::abi_self_check()
            && android_title_session_abi_self_check(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_expected_abi_version() {
        assert_eq!(peanuts_rust_core_abi_version(), 1);
    }

    #[test]
    fn reports_64_bit_pointer_width_and_memory_configuration() {
        assert_eq!(
            peanuts_rust_core_self_check(),
            i32::from(cfg!(target_pointer_width = "64"))
        );
    }
}
