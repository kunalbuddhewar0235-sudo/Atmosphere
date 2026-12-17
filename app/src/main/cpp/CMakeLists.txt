cmake_minimum_required(VERSION 3.22.1)
project(peanuts_vulkan_probe LANGUAGES C CXX ASM)
add_library(peanuts_vulkan SHARED switch_pfs0_reader.cpp switch_pfs0_file_source.cpp switch_nca_header_region.cpp switch_nca_main_header.cpp switch_nca_header_crypto.cpp switch_nca_section_integrity.cpp switch_nca_header_signature.cpp switch_cnmt_reader.cpp switch_cnmt_content_verifier.cpp switch_package_inspector_jni.cpp ../../../../libraries/libvapours/source/crypto/impl/crypto_sha256_impl.arch.generic.cpp ../../../../libraries/libvapours/source/crypto/impl/crypto_bignum.cpp ../../../../libraries/libvapours/source/crypto/impl/crypto_bignum_operations.cpp ../../../../libraries/libvapours/source/crypto/crypto_memory_clear.cpp ../../../../libraries/libvapours/source/crypto/crypto_memory_compare.arch.generic.cpp vulkan_probe.cpp vulkan_render.cpp vulkan_surface.cpp vulkan_resources.cpp vulkan_device_resource_stress_test.cpp vulkan_device_resource_concurrency_test.cpp vulkan_texture_sample.cpp maxwell_decoder.cpp maxwell_command_stream.cpp maxwell_register_state.cpp maxwell_method_dispatch.cpp maxwell_b_state.cpp guest_gpu_memory.cpp guest_gpu_allocation_owner.cpp guest_gpu_buffer_snapshot.cpp guest_draw_runtime.cpp tegra_gpu_address_space.cpp tegra_gpu_buffer_validation.cpp maxwell_draw_state_validation.cpp maxwell_vulkan_draw_description.cpp maxwell_guest_command_processor.cpp maxwell_render_state_capture.cpp vulkan_pipeline_cache.cpp vulkan_device_resources.cpp vulkan_draw_recorder.cpp vulkan_guest_buffer_bridge.cpp vulkan_guest_draw_validation.cpp vulkan_guest_draw_bridge.cpp vulkan_guest_draw_submission.cpp vulkan_guest_buffer_cache.cpp vulkan_guest_buffer_cache_device_test.cpp vulkan_guest_buffer_cache_stress_test.cpp vulkan_guest_buffer_cache_capacity_test.cpp vulkan_guest_buffer_cache_concurrency_test.cpp vulkan_guest_buffer_cache_lease_test.cpp vulkan_guest_buffer_cache_draw_integration_test.cpp maxwell_decoder_jni.cpp guest_runtime_jni.cpp guest_service_ipc_integration_jni.cpp guest_svc_robustness_jni.cpp exclusive_reservation_audit_jni.cpp a64_barrier_audit_jni.cpp a64_barrier_option_matrix_jni.cpp)
target_include_directories(peanuts_vulkan PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/generated" "${CMAKE_CURRENT_SOURCE_DIR}/../../../../libraries/libvapours/include")
find_library(log-lib log)
find_library(vulkan-lib vulkan)
find_library(android-lib android)
target_compile_features(peanuts_vulkan PRIVATE cxx_std_17)
target_compile_options(peanuts_vulkan PRIVATE
    -Wall -Wextra -Werror=return-type
    # The installed/debug APK is also used for on-device validation. Keep
    # useful symbols/assertions while avoiding an -O0 interpreter hot path.
    # Do not pin -mcpu: Snapdragon 7s Gen 3 has heterogeneous CPU cores and
    # the generic arm64-v8a baseline must remain portable across them.
    $<$<CONFIG:Debug>:-O2>
)


# Phase 0.63A: production Android runtime now owns the pinned Dynarmic A64 backend.
# The controlled JNI fixture exercises the existing process executor; this is not a Horizon loader or scheduler.
include(FetchContent)

# Dynarmic's Boost dependency is header-only for this build. Android NDK
# cross-compilation must use the runner's architecture-neutral Boost headers,
# not search the Android sysroot for a separately built Boost library.
if(NOT DEFINED ENV{PEANUTS_BOOST_INCLUDE_DIR} OR
   NOT EXISTS "$ENV{PEANUTS_BOOST_INCLUDE_DIR}/boost/version.hpp")
    message(FATAL_ERROR "Isolated Boost headers missing. Set PEANUTS_BOOST_INCLUDE_DIR to a directory containing boost/.")
endif()
set(PEANUTS_BOOST_INCLUDE_DIR "$ENV{PEANUTS_BOOST_INCLUDE_DIR}")
set(Boost_INCLUDE_DIR "${PEANUTS_BOOST_INCLUDE_DIR}" CACHE PATH "Isolated Boost headers" FORCE)
set(Boost_NO_BOOST_CMAKE ON CACHE BOOL "" FORCE)

set(DYNARMIC_FRONTENDS "A64" CACHE STRING "" FORCE)
set(DYNARMIC_TESTS OFF CACHE BOOL "" FORCE)
set(DYNARMIC_TESTS_USE_UNICORN OFF CACHE BOOL "" FORCE)
set(DYNARMIC_USE_BUNDLED_EXTERNALS ON CACHE BOOL "" FORCE)
set(DYNARMIC_USE_PRECOMPILED_HEADERS OFF CACHE BOOL "" FORCE)
set(DYNARMIC_WARNINGS_AS_ERRORS OFF CACHE BOOL "" FORCE)
FetchContent_Declare(dynarmic
    GIT_REPOSITORY https://github.com/azahar-emu/dynarmic.git
    GIT_TAG a46601580d5512d324104f985b5f0209dc980ddc
    GIT_SHALLOW FALSE
    GIT_SUBMODULES_RECURSE TRUE
)
FetchContent_MakeAvailable(dynarmic)

include("${CMAKE_CURRENT_SOURCE_DIR}/../../../../cmake/ApplyDynarmicExclusiveMonitorPatch.cmake")
peanuts_apply_dynarmic_exclusive_monitor_patch("${dynarmic_SOURCE_DIR}")

# Dynarmic's target does not propagate Boost headers for this Android cross-build;
# explicitly expose the host's architecture-neutral header tree to the NDK compiler.
target_include_directories(dynarmic SYSTEM PUBLIC "${PEANUTS_BOOST_INCLUDE_DIR}")

add_library(peanuts_dynarmic_a64 STATIC dynarmic_a64_build_probe.cpp dynarmic_a64_adapter.cpp mapped_guest_address_space.cpp static_elf64_aarch64_loader.cpp guest_npdm_thread_affinity.cpp guest_npdm_authentication.cpp)
target_include_directories(peanuts_dynarmic_a64 SYSTEM PRIVATE "${PEANUTS_BOOST_INCLUDE_DIR}")
target_compile_features(peanuts_dynarmic_a64 PRIVATE cxx_std_20)
target_compile_options(peanuts_dynarmic_a64 PRIVATE
    -Wall -Wextra -Werror=return-type
    $<$<CONFIG:Debug>:-O2>
)
target_compile_options(dynarmic PRIVATE $<$<CONFIG:Debug>:-O2>)
target_link_libraries(peanuts_dynarmic_a64 PRIVATE dynarmic)
set_target_properties(peanuts_dynarmic_a64 PROPERTIES POSITION_INDEPENDENT_CODE ON)

# Compile the JNI bridge with the C++20 ABI required by the Dynarmic runtime contracts.
set_source_files_properties(switch_nca_header_crypto.cpp switch_nca_section_integrity.cpp guest_runtime_jni.cpp guest_service_ipc_integration_jni.cpp switch_nca_header_signature.cpp switch_cnmt_content_verifier.cpp ../../../../libraries/libvapours/source/crypto/impl/crypto_sha256_impl.arch.generic.cpp ../../../../libraries/libvapours/source/crypto/impl/crypto_bignum.cpp ../../../../libraries/libvapours/source/crypto/impl/crypto_bignum_operations.cpp ../../../../libraries/libvapours/source/crypto/crypto_memory_clear.cpp ../../../../libraries/libvapours/source/crypto/crypto_memory_compare.arch.generic.cpp PROPERTIES COMPILE_OPTIONS "-std=c++20")
set_source_files_properties(exclusive_reservation_audit_jni.cpp a64_barrier_audit_jni.cpp a64_barrier_option_matrix_jni.cpp PROPERTIES COMPILE_OPTIONS "-std=c++20")
target_link_libraries(peanuts_vulkan PRIVATE peanuts_dynarmic_a64 dynarmic ${log-lib} ${vulkan-lib} ${android-lib})
