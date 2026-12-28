#!/usr/bin/env python3
"""Fail-closed validation for the Rust-native Android application layout.

The repository's upstream Atmosphere firmware sources remain in their original
locations. This gate checks that the retired legacy Android/Kotlin/C++ app
modules are gone and that the Rust NativeActivity package remains configured.
"""
from __future__ import annotations

import sys
from pathlib import Path

from atomic_rust_app_cutover_rules import (
    has_direct_jni_dependency,
    has_jni_rust_usage,
)

ROOT = Path(__file__).resolve().parents[1]
failures: list[str] = []


def fail(message: str) -> None:
    failures.append(message)


def read_text(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8")
    except OSError as error:
        fail(f"cannot read {path.relative_to(ROOT)}: {error}")
        return ""


# 1. Retired Android application modules must not remain in the repository.
for legacy_root in (ROOT / "app", ROOT / "cpu-smoke"):
    if legacy_root.exists():
        fail(f"legacy Android module still exists: {legacy_root.relative_to(ROOT)}")

# 2. No active Gradle/Kotlin/CMake Android build entrypoints may remain.
for legacy_build in (
    ROOT / "build.gradle",
    ROOT / "build.gradle.kts",
    ROOT / "settings.gradle",
    ROOT / "settings.gradle.kts",
    ROOT / "gradle.properties",
):
    if legacy_build.exists():
        fail(f"legacy Gradle build file remains: {legacy_build.relative_to(ROOT)}")

# 3. The Rust NativeActivity application crate must own Android packaging.
app_manifest = ROOT / "rust" / "peanuts-android-app" / "Cargo.toml"
app_source = ROOT / "rust" / "peanuts-android-app" / "src" / "lib.rs"
core_manifest = ROOT / "rust" / "peanuts-graphics-core" / "Cargo.toml"
core_src = ROOT / "rust" / "peanuts-graphics-core" / "src"
for required in (app_manifest, app_source, core_manifest, core_src / "android_native_activity.rs"):
    if not required.exists():
        fail(f"required Rust application file is missing: {required.relative_to(ROOT)}")

manifest_text = read_text(app_manifest)
core_manifest_text = read_text(core_manifest)
for expected in (
    'crate-type = ["cdylib"]',
    'package = "org.peanuts.atmosphere"',
    'name = "peanuts_android_app"',
    'name = "android.app.lib_name"',
    'value = "peanuts_android_app"',
    'android.intent.action.MAIN',
    'android.intent.category.LAUNCHER',
):
    if expected not in manifest_text:
        fail(f"Rust Android packaging metadata is missing: {expected}")

app_text = read_text(app_source)
if "android_native_activity::android_main" not in app_text:
    fail("Rust application crate does not export the NativeActivity entrypoint")
if "peanuts_android_app_abi_version" not in app_text:
    fail("Rust application ABI smoke symbol is missing")

# 4. Rust owns the runtime modules required by the launcher.
required_modules = (
    "android_app_ui.rs",
    "android_saf.rs",
    "android_package_intent.rs",
    "android_hid.rs",
    "android_title_session.rs",
)
for filename in required_modules:
    if not (core_src / filename).is_file():
        fail(f"Rust Android runtime module is missing: rust/peanuts-graphics-core/src/{filename}")

# 5. Keep the shader fixtures outside the retired Android source tree.
shader_root = ROOT / "rust" / "shaders"
for filename in ("triangle.vert", "triangle.frag", "texture_sample.vert", "texture_sample.frag"):
    if not (shader_root / filename).is_file():
        fail(f"Rust-owned shader fixture is missing: rust/shaders/{filename}")

# 6. No upstream C/C++ implementation or native build entrypoint may remain.
native_suffixes = {".c", ".cc", ".cpp", ".cxx", ".h", ".hh", ".hpp", ".hxx"}
for candidate in ROOT.rglob("*"):
    if not candidate.is_file() or ".git" in candidate.parts or "target" in candidate.parts:
        continue
    if candidate.suffix.lower() in native_suffixes:
        fail(f"non-Rust C/C++ source remains: {candidate.relative_to(ROOT)}")
    if candidate.name in {"CMakeLists.txt", "Makefile", "makefile", "GNUmakefile"}:
        fail(f"legacy native build entrypoint remains: {candidate.relative_to(ROOT)}")
    if candidate.suffix.lower() in {".cmake", ".mk"}:
        fail(f"legacy native build script remains: {candidate.relative_to(ROOT)}")

# 7. Application Rust code must not call JNI or depend on the JNI crate directly.
if has_direct_jni_dependency(core_manifest_text):
    fail("graphics-core still declares a direct jni crate dependency")
for source in (ROOT / "rust").rglob("*.rs"):
    try:
        source_text = source.read_text(encoding="utf-8")
    except OSError as error:
        fail(f"cannot inspect Rust source {source.relative_to(ROOT)}: {error}")
        continue
    if has_jni_rust_usage(source_text):
        fail(f"application Rust source still calls JNI: {source.relative_to(ROOT)}")

# 8. CI must build the Rust Android APK with the pinned toolchain.
workflow = ROOT / ".github" / "workflows" / "rust-only-android-build.yml"
workflow_text = read_text(workflow)
if "1.101.0" not in workflow_text and not (ROOT / "rust-toolchain.toml").is_file():
    fail("CI does not pin Rust 1.101.0")
if "cargo apk build" not in workflow_text:
    fail("CI does not build the Rust Android APK")
if "cargo test --manifest-path rust/peanuts-graphics-core/Cargo.toml" not in workflow_text:
    fail("CI does not run the Rust graphics-core regression suite")

if failures:
    print("RUST-NATIVE ANDROID APP LAYOUT: FAIL")
    for index, message in enumerate(failures, start=1):
        print(f"{index}. {message}")
    print(f"\n{len(failures)} validation failure(s).")
    sys.exit(1)

print("RUST-NATIVE ANDROID APP LAYOUT: PASS")
print("Rust-only Android layout PASS: legacy app/native sources are absent and Rust code has no direct JNI bindings.")
