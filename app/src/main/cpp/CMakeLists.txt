cmake_minimum_required(VERSION 3.22.1)
project(peanuts_vulkan_probe LANGUAGES C CXX ASM)

# App-local custom Turnip loading. Android system Vulkan HAL discovery remains untouched.
include(FetchContent)
FetchContent_Declare(adrenotools
    GIT_REPOSITORY https://github.com/bylaws/libadrenotools.git
    GIT_TAG 8fae8ce254dfc1344527e05301e43f37dea2df80
    GIT_SHALLOW FALSE
    GIT_SUBMODULES_RECURSE TRUE
)
FetchContent_MakeAvailable(adrenotools)
add_library(peanuts_vulkan SHARED switch_pfs0_reader.cpp switch_pfs0_file_source.cpp switch_hfs0_reader.cpp switch_xci_reader.cpp switch_package_nca_source.cpp switch_nca_header_region.cpp switch_nca_main_header.cpp switch_nca_header_crypto.cpp switch_nca_section_integrity.cpp switch_nca_meta_reader.cpp switch_nca_header_signature.cpp switch_cnmt_reader.cpp switch_cnmt_extended_header.cpp switch_cnmt_patch_extended_data.cpp switch_cnmt_digest_verifier.cpp switch_cnmt_sha256_backend.cpp switch_cnmt_content_verifier.cpp switch_cnmt_package_catalog_verifier.cpp authenticated_title_session_jni.cpp switch_package_inspector_jni.cpp ../../../../libraries/libvapours/source/crypto/impl/crypto_sha256_impl.arch.generic.cpp ../../../../libraries/libvapours/source/crypto/impl/crypto_bignum.cpp ../../../../libraries/libvapours/source/crypto/impl/crypto_bignum_operations.cpp ../../../../libraries/libvapours/source/crypto/crypto_memory_clear.cpp ../../../../libraries/libvapours/source/crypto/crypto_memory_compare.arch.generic.cpp vulkan_probe.cpp vulkan_render.cpp vulkan_surface.cpp vulkan_resources.cpp vulkan_device_resource_stress_test.cpp vulkan_device_resource_concurrency_test.cpp vulkan_texture_sample.cpp maxwell_decoder.cpp maxwell_command_stream.cpp maxwell_register_state.cpp maxwell_method_dispatch.cpp maxwell_b_state.cpp guest_gpu_memory.cpp guest_gpu_allocation_owner.cpp guest_gpu_buffer_snapshot.cpp guest_draw_runtime.cpp tegra_gpu_address_space.cpp tegra_gpu_buffer_validation.cpp maxwell_draw_state_validation.cpp maxwell_vulkan_draw_description.cpp maxwell_guest_command_processor.cpp maxwell_render_state_capture.cpp vulkan_pipeline_cache.cpp vulkan_device_resources.cpp vulkan_draw_recorder.cpp vulkan_guest_buffer_bridge.cpp vulkan_guest_draw_validation.cpp vulkan_guest_draw_bridge.cpp vulkan_guest_draw_submission.cpp vulkan_guest_buffer_cache.cpp vulkan_guest_buffer_cache_device_test.cpp vulkan_guest_buffer_cache_stress_test.cpp vulkan_guest_buffer_cache_capacity_test.cpp vulkan_guest_buffer_cache_concurrency_test.cpp vulkan_guest_buffer_cache_lease_test.cpp vulkan_guest_buffer_cache_draw_integration_test.cpp maxwell_decoder_jni.cpp guest_runtime_jni.cpp guest_service_ipc_integration_jni.cpp guest_svc_robustness_jni.cpp exclusive_reservation_audit_jni.cpp a64_barrier_audit_jni.cpp a64_barrier_option_matrix_jni.cpp rust_core_bridge.cpp memory_compression_ffi.cpp ../../../../libraries/libstratosphere/source/util/lz4.c)
target_include_directories(peanuts_vulkan PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/generated" "${CMAKE_CURRENT_SOURCE_DIR}/../../../../libraries/libvapours/include" "${CMAKE_CURRENT_SOURCE_DIR}/../../../../rust/peanuts-graphics-core/include" "${CMAKE_CURRENT_SOURCE_DIR}/../../../../libraries/libstratosphere/source/util")
find_library(log-lib log)
find_library(vulkan-lib vulkan)
find_library(android-lib android)

# Rust graphics core integration.
# Keep the first Rust boundary small and link it statically into the existing
# JNI/Vulkan library; no renderer, Horizon, or guest-memory code is replaced.
if(NOT ANDROID_ABI STREQUAL "arm64-v8a")
    message(FATAL_ERROR "Peanuts Rust graphics core currently supports arm64-v8a only; got ${ANDROID_ABI}")
endif()

find_program(PEANUTS_CARGO_EXECUTABLE cargo REQUIRED)
set(PEANUTS_RUST_CRATE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../../../../rust/peanuts-graphics-core")
set(PEANUTS_RUST_TARGET_DIR "${CMAKE_CURRENT_BINARY_DIR}/rust-target")

# Match the app's minSdkVersion. cargo-ndk 3.3.0 accepts --platform as a
# command-line option; its environment variable interface was added later.
set(PEANUTS_ANDROID_API_LEVEL "28")

set(PEANUTS_RUST_PROFILE "debug")
set(PEANUTS_RUST_PROFILE_ARGS)
if(CMAKE_BUILD_TYPE MATCHES "^(Release|RelWithDebInfo|MinSizeRel)$")
    set(PEANUTS_RUST_PROFILE "release")
    list(APPEND PEANUTS_RUST_PROFILE_ARGS --release)
endif()

set(PEANUTS_RUST_STATIC_LIBRARY
    "${PEANUTS_RUST_TARGET_DIR}/aarch64-linux-android/${PEANUTS_RUST_PROFILE}/libpeanuts_graphics_core.a")
file(GLOB_RECURSE PEANUTS_RUST_INPUTS CONFIGURE_DEPENDS
    "${PEANUTS_RUST_CRATE_DIR}/Cargo.toml"
    "${PEANUTS_RUST_CRATE_DIR}/Cargo.lock"
    "${PEANUTS_RUST_CRATE_DIR}/src/*.rs")

set(PEANUTS_RUST_NDK_ENV
    "CARGO_TARGET_DIR=${PEANUTS_RUST_TARGET_DIR}")
if(ANDROID_NDK)
    # Keep cargo-ndk NDK selectors consistent when Gradle also exports ANDROID_NDK_ROOT.
    list(APPEND PEANUTS_RUST_NDK_ENV
        "ANDROID_NDK_HOME=${ANDROID_NDK}"
        "ANDROID_NDK_ROOT=${ANDROID_NDK}")
endif()

add_custom_command(
    OUTPUT "${PEANUTS_RUST_STATIC_LIBRARY}"
    COMMAND ${CMAKE_COMMAND} -E env ${PEANUTS_RUST_NDK_ENV}
        "${PEANUTS_CARGO_EXECUTABLE}" ndk -t "${ANDROID_ABI}"
        --platform "${PEANUTS_ANDROID_API_LEVEL}" build
        ${PEANUTS_RUST_PROFILE_ARGS}
        --locked
    DEPENDS ${PEANUTS_RUST_INPUTS}
    WORKING_DIRECTORY "${PEANUTS_RUST_CRATE_DIR}"
    COMMENT "Building Peanuts Rust graphics core for ${ANDROID_ABI}"
    VERBATIM)

add_custom_target(peanuts_rust_core_build
    DEPENDS "${PEANUTS_RUST_STATIC_LIBRARY}")
add_library(peanuts_rust_graphics_core STATIC IMPORTED GLOBAL)
set_target_properties(peanuts_rust_graphics_core PROPERTIES
    IMPORTED_LOCATION "${PEANUTS_RUST_STATIC_LIBRARY}")

# Experimental Rust-only NativeActivity shell. Keep it separate from the
# production Kotlin launcher while ensuring its cdylib is packaged in the APK.
set(PEANUTS_RUST_SHELL_CRATE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../../../../rust/peanuts-android-shell")
set(PEANUTS_RUST_SHELL_TARGET_DIR "${CMAKE_CURRENT_BINARY_DIR}/rust-shell-target")
set(PEANUTS_RUST_SHELL_JNI_LIBS "${CMAKE_CURRENT_BINARY_DIR}/rust-shell-jniLibs")
set(PEANUTS_RUST_SHELL_SHARED_LIBRARY
    "${PEANUTS_RUST_SHELL_JNI_LIBS}/arm64-v8a/libpeanuts_android_shell.so")
file(GLOB_RECURSE PEANUTS_RUST_SHELL_INPUTS CONFIGURE_DEPENDS
    "${PEANUTS_RUST_SHELL_CRATE_DIR}/Cargo.toml"
    "${PEANUTS_RUST_SHELL_CRATE_DIR}/Cargo.lock"
    "${PEANUTS_RUST_SHELL_CRATE_DIR}/src/*.rs")
set(PEANUTS_RUST_SHELL_NDK_ENV
    "CARGO_TARGET_DIR=${PEANUTS_RUST_SHELL_TARGET_DIR}")
if(ANDROID_NDK)
    list(APPEND PEANUTS_RUST_SHELL_NDK_ENV
        "ANDROID_NDK_HOME=${ANDROID_NDK}"
        "ANDROID_NDK_ROOT=${ANDROID_NDK}")
endif()
# The production JNI library links this experimental shell only so Gradle
# packages it as a sibling APK DSO. Give it a stable SONAME: without one,
# lld records the absolute imported-library path in libpeanuts_vulkan.so's
# DT_NEEDED entry, which Android's linker cannot resolve at runtime.
list(APPEND PEANUTS_RUST_SHELL_NDK_ENV
    "RUSTFLAGS=-C link-arg=-Wl,-soname,libpeanuts_android_shell.so")

add_custom_command(
    OUTPUT "${PEANUTS_RUST_SHELL_SHARED_LIBRARY}"
    COMMAND ${CMAKE_COMMAND} -E env ${PEANUTS_RUST_SHELL_NDK_ENV}
        "${PEANUTS_CARGO_EXECUTABLE}" ndk -t "arm64-v8a"
        --platform "${PEANUTS_ANDROID_API_LEVEL}"
        -o "${PEANUTS_RUST_SHELL_JNI_LIBS}" build
        ${PEANUTS_RUST_PROFILE_ARGS}
        --locked
    DEPENDS ${PEANUTS_RUST_SHELL_INPUTS}
    WORKING_DIRECTORY "${PEANUTS_RUST_SHELL_CRATE_DIR}"
    COMMENT "Building Rust NativeActivity shell for arm64-v8a"
    VERBATIM)

add_custom_target(peanuts_rust_android_shell_build
    DEPENDS "${PEANUTS_RUST_SHELL_SHARED_LIBRARY}")
add_library(peanuts_rust_android_shell SHARED IMPORTED GLOBAL)
set_target_properties(peanuts_rust_android_shell PROPERTIES
    IMPORTED_LOCATION "${PEANUTS_RUST_SHELL_SHARED_LIBRARY}")

target_compile_features(peanuts_vulkan PRIVATE cxx_std_20)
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
set_source_files_properties(switch_cnmt_extended_header.cpp switch_cnmt_patch_extended_data.cpp switch_nca_header_crypto.cpp switch_nca_section_integrity.cpp switch_nca_meta_reader.cpp switch_cnmt_digest_verifier.cpp guest_runtime_jni.cpp guest_service_ipc_integration_jni.cpp switch_nca_header_signature.cpp switch_cnmt_content_verifier.cpp ../../../../libraries/libvapours/source/crypto/impl/crypto_sha256_impl.arch.generic.cpp ../../../../libraries/libvapours/source/crypto/impl/crypto_bignum.cpp ../../../../libraries/libvapours/source/crypto/impl/crypto_bignum_operations.cpp ../../../../libraries/libvapours/source/crypto/crypto_memory_clear.cpp ../../../../libraries/libvapours/source/crypto/crypto_memory_compare.arch.generic.cpp PROPERTIES COMPILE_OPTIONS "-std=c++20")
set_source_files_properties(exclusive_reservation_audit_jni.cpp a64_barrier_audit_jni.cpp a64_barrier_option_matrix_jni.cpp PROPERTIES COMPILE_OPTIONS "-std=c++20")
add_dependencies(peanuts_vulkan
    peanuts_rust_core_build
    peanuts_rust_android_shell_build)
target_link_libraries(peanuts_vulkan PRIVATE
    # The ELF adapter lives in this static archive and calls the Rust planner;
    # keep the Rust static library after it for deterministic archive resolution.
    peanuts_dynarmic_a64
    dynarmic
    adrenotools
    peanuts_rust_android_shell
    peanuts_rust_graphics_core
    ${log-lib}
    ${vulkan-lib}
    ${android-lib})
