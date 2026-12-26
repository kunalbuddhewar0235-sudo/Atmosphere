# Shared, pinned Dynarmic configuration for Android and host regression targets.
# Keep frontend selection, bundled dependencies, and the exclusive-monitor patch
# identical so the two smoke environments cannot silently drift apart.
include(FetchContent)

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

include("${CMAKE_CURRENT_LIST_DIR}/ApplyDynarmicExclusiveMonitorPatch.cmake")
peanuts_apply_dynarmic_exclusive_monitor_patch("${dynarmic_SOURCE_DIR}")
