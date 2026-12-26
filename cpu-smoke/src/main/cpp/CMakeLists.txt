cmake_minimum_required(VERSION 3.22.1)
project(peanuts_android_a64_device_smoke LANGUAGES C CXX ASM)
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

include("${CMAKE_CURRENT_SOURCE_DIR}/../../../../cmake/UsePinnedDynarmic.cmake")

add_library(peanuts_cpu_smoke SHARED
    cpu_smoke_jni.cpp
    ../../../../../app/src/main/cpp/dynarmic_a64_adapter.cpp
    ../../../../app/src/main/cpp/mapped_guest_address_space.cpp
)
target_include_directories(peanuts_cpu_smoke PRIVATE
    ../../../../app/src/main/cpp "${PEANUTS_BOOST_INCLUDE_DIR}"
)
target_compile_features(peanuts_cpu_smoke PRIVATE cxx_std_20)
target_compile_options(peanuts_cpu_smoke PRIVATE -Wall -Wextra -Werror=return-type -Werror=unused-function -Werror=unused-variable)
target_link_libraries(peanuts_cpu_smoke PRIVATE dynarmic android log)
