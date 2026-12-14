cmake_minimum_required(VERSION 3.22)
project(peanuts_dynarmic_a64_smoke LANGUAGES C CXX)

include(FetchContent)
find_package(Threads REQUIRED)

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

include("${CMAKE_CURRENT_SOURCE_DIR}/../../cmake/ApplyDynarmicExclusiveMonitorPatch.cmake")
peanuts_apply_dynarmic_exclusive_monitor_patch("${dynarmic_SOURCE_DIR}")

add_executable(dynarmic_a64_execution_smoke
    ../../app/src/test/cpp/dynarmic_a64_execution_smoke_test.cpp
    ../../app/src/main/cpp/dynarmic_a64_adapter.cpp
    ../../app/src/main/cpp/mapped_guest_address_space.cpp
    ../../app/src/main/cpp/static_elf64_aarch64_loader.cpp
    ../../app/src/main/cpp/guest_npdm_thread_affinity.cpp
    ../../app/src/main/cpp/guest_npdm_authentication.cpp
)
target_include_directories(dynarmic_a64_execution_smoke PRIVATE
    ../../app/src/main/cpp
    # The IR-level audit deliberately includes Dynarmic's A64 IREmitter API.
    # That public header directly includes MCL's stdint wrapper; the host smoke
    # target must expose the pinned submodule include path explicitly.
    "${dynarmic_SOURCE_DIR}/externals/mcl/include"
    # a64_location_descriptor.h includes fmt/format.h through the public
    # A64 IREmitter headers used by the IR preservation regression.
    "${dynarmic_SOURCE_DIR}/externals/fmt/include"
)
target_compile_features(dynarmic_a64_execution_smoke PRIVATE cxx_std_20)
target_compile_definitions(dynarmic_a64_execution_smoke PRIVATE PEANUTS_NPDM_TESTING=1)
# The smoke test uses assert() as its check mechanism; keep checks active in Release CI.
target_compile_options(dynarmic_a64_execution_smoke PRIVATE
    -Wall -Wextra -Werror=return-type -UNDEBUG
)
target_link_libraries(dynarmic_a64_execution_smoke PRIVATE dynarmic Threads::Threads)

# Exercise the actual production GuestProcessExecutor ownership path. This
# target shares the exact pinned Dynarmic backend as the CPU smoke test and
# checks adapter/JIT, exclusive-monitor, processor-slot, TLS and handle teardown.
add_executable(guest_executor_resource_teardown_stress
    ../../app/src/test/cpp/guest_thread_lifecycle_stress_test.cpp
    ../../app/src/main/cpp/dynarmic_a64_adapter.cpp
    ../../app/src/main/cpp/mapped_guest_address_space.cpp
    ../../app/src/main/cpp/guest_npdm_thread_affinity.cpp
    ../../app/src/main/cpp/guest_npdm_authentication.cpp
)
target_include_directories(guest_executor_resource_teardown_stress PRIVATE
    ../../app/src/main/cpp
    "${dynarmic_SOURCE_DIR}/externals/mcl/include"
    "${dynarmic_SOURCE_DIR}/externals/fmt/include"
)
target_compile_features(guest_executor_resource_teardown_stress PRIVATE cxx_std_20)
target_compile_definitions(guest_executor_resource_teardown_stress PRIVATE
    PEANUTS_NPDM_TESTING=1
)
target_compile_options(guest_executor_resource_teardown_stress PRIVATE
    -Wall -Wextra -Werror=return-type -UNDEBUG
)
target_link_libraries(guest_executor_resource_teardown_stress PRIVATE
    dynarmic Threads::Threads
)

enable_testing()
add_test(NAME dynarmic_a64_execution_smoke COMMAND dynarmic_a64_execution_smoke)
add_test(NAME guest_executor_resource_teardown_stress
         COMMAND guest_executor_resource_teardown_stress)
