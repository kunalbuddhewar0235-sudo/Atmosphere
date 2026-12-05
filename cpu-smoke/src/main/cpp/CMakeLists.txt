cmake_minimum_required(VERSION 3.22.1)
project(peanuts_android_a64_device_smoke LANGUAGES C CXX ASM)
include(FetchContent)
find_path(PEANUTS_BOOST_INCLUDE_DIR boost/version.hpp
    PATHS /usr/include /usr/local/include
    NO_DEFAULT_PATH NO_CMAKE_FIND_ROOT_PATH REQUIRED
)
set(Boost_INCLUDE_DIR "${PEANUTS_BOOST_INCLUDE_DIR}" CACHE PATH "Boost headers" FORCE)
set(Boost_NO_BOOST_CMAKE ON CACHE BOOL "" FORCE)
# Apply Boost headers to every target, including Dynarmic internal translation units.
add_compile_options("-I${PEANUTS_BOOST_INCLUDE_DIR}")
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

# Dynarmic's own translation units include Boost headers. Propagate the
# architecture-neutral host headers to the cross-compiled Android target.
target_include_directories(dynarmic SYSTEM PUBLIC "${PEANUTS_BOOST_INCLUDE_DIR}")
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
