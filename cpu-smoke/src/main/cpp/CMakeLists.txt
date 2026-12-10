cmake_minimum_required(VERSION 3.22.1)
project(peanuts_android_a64_device_smoke LANGUAGES C CXX ASM)
include(FetchContent)
# Android NDK must never search the host's /usr/include tree: that tree also
# contains glibc headers which conflict with the Android sysroot. Copy only
# Boost's architecture-neutral headers into an isolated include root.
if(NOT EXISTS "/usr/include/boost/version.hpp")
    message(FATAL_ERROR "Host Boost headers not found; install libboost-dev")
endif()
file(COPY "/usr/include/boost" DESTINATION "${CMAKE_BINARY_DIR}/boost-headers")
set(PEANUTS_BOOST_INCLUDE_DIR "${CMAKE_BINARY_DIR}/boost-headers")
set(Boost_INCLUDE_DIR "${PEANUTS_BOOST_INCLUDE_DIR}" CACHE PATH "Isolated Boost headers" FORCE)
set(Boost_NO_BOOST_CMAKE ON CACHE BOOL "" FORCE)
# Propagate only the copied Boost tree to Dynarmic and its bundled targets.
include_directories(SYSTEM "${PEANUTS_BOOST_INCLUDE_DIR}")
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

# Use the same pinned Dynarmic exclusive-monitor transaction as the main app.
include("${CMAKE_CURRENT_SOURCE_DIR}/../../../../cmake/ApplyDynarmicExclusiveMonitorPatch.cmake")
peanuts_apply_dynarmic_exclusive_monitor_patch("${dynarmic_SOURCE_DIR}")

add_library(peanuts_cpu_smoke SHARED
    cpu_smoke_jni.cpp
    ../../../../../app/src/main/cpp/dynarmic_a64_adapter.cpp
    ../../../../app/src/main/cpp/mapped_guest_address_space.cpp
)
target_include_directories(peanuts_cpu_smoke PRIVATE
    ../../../../app/src/main/cpp "${PEANUTS_BOOST_INCLUDE_DIR}"
)
target_compile_features(peanuts_cpu_smoke PRIVATE cxx_std_20)
target_compile_options(peanuts_cpu_smoke PRIVATE -Wall -Wextra -Werror=return-type)
target_link_libraries(peanuts_cpu_smoke PRIVATE dynarmic android log)
