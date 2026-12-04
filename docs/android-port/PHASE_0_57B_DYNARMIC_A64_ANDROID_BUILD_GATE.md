# Phase 0.57B — Dynarmic A64 Android Build Gate

## Goal

Prove that the selected Dynarmic A64 frontend can be configured and compiled by the project's Android NDK toolchain for `arm64-v8a`, without changing the existing Vulkan runtime.

## Pinned source

- Upstream: `https://github.com/azahar-emu/dynarmic`
- Immutable commit: `a46601580d5512d324104f985b5f0209dc980ddc`
- Frontend: A64 only (`DYNARMIC_FRONTENDS=A64`)
- C++ standard: C++20 for Dynarmic and the isolated compile-probe target
- Bundled upstream externals are fetched recursively from the exact gitlink revisions recorded by the pinned Dynarmic commit.
- Boost headers are supplied by the CI runner's `libboost-dev` package. CMake explicitly locates the architecture-neutral headers outside the Android sysroot and passes that include path to Dynarmic; this avoids searching for a Boost binary built for Android.

## Integration boundary

The new `peanuts_dynarmic_a64` static target compiles a small API/ABI probe and links against Dynarmic. It is deliberately **not linked into `peanuts_vulkan` or the APK's JNI library**. The existing Vulkan target and C++17 source contract remain unchanged. This gate does not add a guest process loader, guest memory manager, SVC dispatcher, Horizon services, or execution loop.

The probe requires an AArch64 Android compilation target and checks the pinned public A64 JIT API at compile time. It is not a guest instruction execution test.

## Validation required

Both Android workflows must complete successfully on the exact commit:

1. Android master pipeline — host regression suite, Gradle tests/lint, and ARM64 APK build.
2. Phase 0.45 validation — host regression suite and ARM64 APK build.

The build log must show Dynarmic and `peanuts_dynarmic_a64` compiling for `arm64-v8a`. The APK verification must continue to find `libpeanuts_vulkan.so`; the Dynarmic static archive is a build artifact only and must not be represented as part of the app runtime.

## Explicit limitations and next gates

- No game code is executed by this phase.
- No performance or latency claim is made.
- No Dynarmic code is called from MainActivity or the Vulkan renderer.
- Dynarmic remains a user-mode AArch64 execution engine; it is not Mesosphere/EL1 and does not replace Horizon kernel behavior.
- Next: host-side CPU backend adapter tests for guest memory callbacks, SVC/exception exits, code invalidation, bounded execution/tick behavior, and per-thread state; then an on-device correctness/performance benchmark before any runtime integration.
- Preserve all upstream and dependency license notices before packaging or distributing the backend.

## First CI failure and correction

The first CI attempt passed all host-native regression tests, then failed during Android CMake configuration because Dynarmic's `find_package(Boost)` searched the Android sysroot and did not see the runner's host-installed Boost headers. The failure was `Could NOT find Boost (missing: Boost_INCLUDE_DIR)`. The CMake configuration now explicitly locates `boost/version.hpp` in the runner's host include directories and supplies that header path to FindBoost. This is appropriate for this header-only dependency use; no host Boost binary is linked into the Android target. Re-run both workflows to verify the correction.

## Second CI failure and correction

The next CI attempt confirmed that `libboost-dev` was installed, but CMake's Android cross-compilation root-path policy still re-rooted the explicit host include paths under the Android sysroot. Consequently, `find_path` could not see the host's `/usr/include/boost/version.hpp`. The lookup now uses `NO_CMAKE_FIND_ROOT_PATH` in addition to `NO_DEFAULT_PATH`, allowing only the explicit host header locations to be searched. This supplies headers for configuration/compilation without linking host-architecture Boost binaries. Both workflows must be rerun on the corrected commit; this is not yet a passing build gate.
