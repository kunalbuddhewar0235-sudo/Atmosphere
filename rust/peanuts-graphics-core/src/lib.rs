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
pub mod elf_loader;
pub mod guest_elf_runtime;
pub mod guest_process_runtime;
pub mod authenticated_title_runtime;
pub mod a64_cpu;
pub mod a64_fp;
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
    #[cfg(test)]
    diagnose_gpu_abi_checks();
    i32::from(
        core::mem::size_of::<usize>() == core::mem::size_of::<u64>()
            && memory::abi_self_check()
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
            && elf_loader::abi_self_check()
            && guest_elf_runtime::abi_self_check()
            && guest_process_runtime::abi_self_check()
            && authenticated_title_runtime::AuthenticatedTitleRuntime::abi_self_check()
            && graphics_batch::abi_self_check()
            && resource_registry::abi_self_check()
            && maxwell_pushbuffer::abi_self_check()
            && maxwell_render_state::abi_self_check()
            && maxwell_b_state_core::abi_self_check()
            && maxwell_command_processor::abi_self_check()
            && maxwell_draw_validation::abi_self_check()
            && maxwell_vertex_format::abi_self_check()
            && maxwell_shader_ir::abi_self_check()
            && maxwell_shader_program::abi_self_check()
            && maxwell_shader_state::abi_self_check()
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
            && android_title_session_abi_self_check(),
    )
}

#[cfg(test)]
fn diagnose_gpu_abi_checks() {
    eprintln!("ABI maxwell_render_state={}", maxwell_render_state::abi_self_check());
    eprintln!("ABI maxwell_command_processor={}", maxwell_command_processor::abi_self_check());
    eprintln!("ABI maxwell_vulkan_draw_description={}", maxwell_vulkan_draw_description::abi_self_check());
    eprintln!("ABI maxwell_vulkan_graphics_pipeline={}", maxwell_vulkan_graphics_pipeline::abi_self_check());
    eprintln!("ABI maxwell_gm20b_graphics={}", maxwell_gm20b_graphics::abi_self_check());
    eprintln!("ABI maxwell_graphics_spirv={}", maxwell_graphics_spirv::abi_self_check());
    eprintln!("ABI tegra_gpu_memory={}", tegra_gpu_memory::abi_self_check());
    eprintln!("ABI authenticated_title_runtime={}", authenticated_title_runtime::AuthenticatedTitleRuntime::abi_self_check());
    eprintln!("ABI memory={}", memory::abi_self_check());
    eprintln!("ABI diagnostic_input={}", diagnostic_input::abi_self_check());
    eprintln!("ABI guest_memory={}", guest_memory::thread_local_abi_self_check());
    eprintln!("ABI guest_memory_budget={}", guest_memory_budget::abi_self_check());
    eprintln!("ABI guest_gpu_memory_map={}", guest_gpu_memory_map::abi_self_check());
    eprintln!("ABI nvdrv={}", nvdrv::abi_self_check());
    eprintln!("ABI nvhost_syncpoint={}", nvhost_syncpoint::abi_self_check());
    eprintln!("ABI live_gpu_frame_coordinator={}", live_gpu_frame_coordinator::abi_self_check());
    eprintln!("ABI process_nvdrv_memory={}", process_nvdrv_memory::abi_self_check());
    eprintln!("ABI hid_shared_memory={}", hid_shared_memory::abi_self_check());
    eprintln!("ABI horizon_ipc={}", horizon_ipc::abi_self_check());
    eprintln!("ABI elf_loader={}", elf_loader::abi_self_check());
    eprintln!("ABI guest_elf_runtime={}", guest_elf_runtime::abi_self_check());
    eprintln!("ABI guest_process_runtime={}", guest_process_runtime::abi_self_check());
    eprintln!("ABI graphics_batch={}", graphics_batch::abi_self_check());
    eprintln!("ABI resource_registry={}", resource_registry::abi_self_check());
    eprintln!("ABI maxwell_pushbuffer={}", maxwell_pushbuffer::abi_self_check());
    eprintln!("ABI maxwell_b_state_core={}", maxwell_b_state_core::abi_self_check());
    eprintln!("ABI maxwell_draw_validation={}", maxwell_draw_validation::abi_self_check());
    eprintln!("ABI maxwell_vertex_format={}", maxwell_vertex_format::abi_self_check());
    eprintln!("ABI maxwell_shader_ir={}", maxwell_shader_ir::abi_self_check());
    eprintln!("ABI maxwell_shader_program={}", maxwell_shader_program::abi_self_check());
    eprintln!("ABI maxwell_shader_state={}", maxwell_shader_state::abi_self_check());
    eprintln!("ABI maxwell_guest_shader_program={}", maxwell_guest_shader_program::abi_self_check());
    eprintln!("ABI maxwell_shader_execution_context={}", maxwell_shader_execution_context::MaxwellShaderExecutionContext::abi_self_check());
    eprintln!("ABI maxwell_shader_instruction={}", maxwell_shader_instruction::abi_self_check());
    eprintln!("ABI maxwell_shader_frontend={}", maxwell_shader_frontend::abi_self_check());
    eprintln!("ABI maxwell_shader_opcode={}", maxwell_shader_opcode::abi_self_check());
    eprintln!("ABI maxwell_shader_operand={}", maxwell_shader_operand::abi_self_check());
    eprintln!("ABI maxwell_sm53_fadd={}", maxwell_sm53_fadd::abi_self_check());
    eprintln!("ABI maxwell_sph={}", maxwell_sph::abi_self_check());
    eprintln!("ABI maxwell_shader_spirv={}", maxwell_shader_spirv::abi_self_check());
    eprintln!("ABI maxwell_texture_desc={}", maxwell_texture_desc::abi_self_check());
    eprintln!("ABI maxwell_texture_upload={}", maxwell_texture_upload::abi_self_check());
    eprintln!("ABI maxwell_vulkan_shader={}", maxwell_vulkan_shader::abi_self_check());
    eprintln!("ABI maxwell_vulkan_shader_cache={}", maxwell_vulkan_shader_cache::abi_self_check());
    eprintln!("ABI maxwell_vulkan_compute_pipeline={}", maxwell_vulkan_compute_pipeline::abi_self_check());
    eprintln!("ABI parallel_runtime_contracts={}", parallel_runtime_contracts::abi_self_check());
    eprintln!("ABI tegra_gpu_address_space={}", tegra_gpu_address_space::TegraGpuAddressSpace::abi_self_check());
    eprintln!("ABI ash_vulkan_memory={}", ash_vulkan_memory::abi_self_check());
    eprintln!("ABI ash_vulkan_device={}", ash_vulkan_device::abi_self_check());
    eprintln!("ABI ash_vulkan_ffi={}", ash_vulkan_ffi::abi_self_check());
    eprintln!("ABI cnmt={}", cnmt::abi_self_check());
    eprintln!("ABI cnmt_catalog={}", cnmt_catalog::abi_self_check());
    eprintln!("ABI cnmt_patch={}", cnmt_patch::abi_self_check());
    eprintln!("ABI cnmt_extended_header={}", cnmt_extended_header::abi_self_check());
    eprintln!("ABI cnmt_digest={}", cnmt_digest::abi_self_check());
    eprintln!("ABI cnmt_title_loader={}", cnmt_title_loader::abi_self_check());
    eprintln!("ABI nca_section_integrity={}", nca_section_integrity::abi_self_check());
    eprintln!("ABI nca_main_header={}", nca_main_header::abi_self_check());
    eprintln!("ABI nca_prod_keys={}", nca_prod_keys::abi_self_check());
    eprintln!("ABI nca_crypto={}", nca_crypto::abi_self_check());
    eprintln!("ABI nca_header_signature={}", nca_header_signature::abi_self_check());
    eprintln!("ABI nca_ctr_reader={}", nca_ctr_reader::abi_self_check());
    eprintln!("ABI nca_fs_header={}", nca_fs_header::abi_self_check());
    eprintln!("ABI nca_filesystem={}", nca_filesystem::abi_self_check());
    eprintln!("ABI nca_title_keys={}", nca_title_keys::abi_self_check());
    eprintln!("ABI ticket={}", ticket::abi_self_check());
    eprintln!("ABI ticket_pki={}", ticket_pki::abi_self_check());
    eprintln!("ABI ticket_keys={}", ticket_keys::abi_self_check());
    eprintln!("ABI es_rsa={}", es_rsa::abi_self_check());
    eprintln!("ABI title_program_loader={}", title_program_loader::abi_self_check());
    eprintln!("ABI npdm={}", npdm::abi_self_check());
    eprintln!("ABI npdm_title_loader={}", npdm_title_loader::abi_self_check());
    eprintln!("ABI nso={}", nso::abi_self_check());
    eprintln!("ABI nso_loader={}", nso_loader::abi_self_check());
    eprintln!("ABI nso_title_loader={}", nso_title_loader::abi_self_check());
    eprintln!("ABI nso_mod0={}", nso_mod0::abi_self_check());
    eprintln!("ABI mod0={}", mod0::abi_self_check());
    eprintln!("ABI horizon_svc={}", horizon_svc::abi_self_check());
    eprintln!("ABI guest_sync_abi={}", guest_sync_abi::GuestSyncSvcAbi::abi_self_check());
    eprintln!("ABI guest_sync_runtime={}", guest_sync_runtime::GuestSyncRuntime::abi_self_check());
    eprintln!("ABI guest_handles={}", guest_handles::GuestHandleTable::abi_self_check());
    eprintln!("ABI guest_thread_create={}", guest_thread_create::GuestThreadCreatePlan::abi_self_check());
    eprintln!("ABI guest_thread_resources_slot={}", guest_thread_resources::GuestProcessorSlotPool::abi_self_check());
    eprintln!("ABI guest_thread_resources_tls={}", guest_thread_resources::GuestThreadLocalRegionRegistry::abi_self_check());
    eprintln!("ABI guest_thread_transaction={}", guest_thread_transaction::GuestThreadResourceManager::abi_self_check());
    eprintln!("ABI guest_process={}", guest_process::GuestProcessSession::abi_self_check());
    eprintln!("ABI guest_process_manager={}", guest_process_manager::GuestProcessManager::abi_self_check());
    eprintln!("ABI guest_process_coordinator={}", guest_process_coordinator::GuestProcessSessionCoordinator::abi_self_check());
    eprintln!("ABI guest_scheduler={}", guest_scheduler::GuestRoundRobinScheduler::abi_self_check());
    eprintln!("ABI package_fd={}", package_fd_abi_self_check());
    eprintln!("ABI metadata_nca_loader={}", metadata_nca_loader::abi_self_check());
    eprintln!("ABI android_title_session={}", android_title_session_abi_self_check());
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
