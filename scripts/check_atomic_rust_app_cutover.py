#!/usr/bin/env python3
"""Fail-closed acceptance gate for the atomic Rust-only Android app cutover.

Run from any directory:
    python3 scripts/check_atomic_rust_app_cutover.py

This gate is intentionally expected to fail on the pre-cutover baseline. It must
be added to required CI only in the final atomic cutover change, after all Rust
replacements are present. Legacy rollback sources may remain outside active
Android source/build roots; they must never be compiled or packaged.
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
failures: list[str] = []


def fail(message: str) -> None:
    failures.append(message)


def source_files(directory: Path, suffixes: set[str]) -> list[Path]:
    if not directory.exists():
        return []
    return sorted(
        path for path in directory.rglob("*")
        if path.is_file() and path.suffix.lower() in suffixes
    )


# 1. No application C/C++ sources or JNI bridge headers in the active source tree.
native_root = ROOT / "app" / "src" / "main" / "cpp"
native_suffixes = {".c", ".cc", ".cpp", ".cxx", ".h", ".hh", ".hpp", ".s", ".asm"}
native_sources = source_files(native_root, native_suffixes)
if native_sources:
    fail(
        "active app/src/main/cpp still contains application-native sources "
        f"({len(native_sources)} files); move the untouched rollback baseline "
        "outside active Android source roots and replace it with Rust"
    )

# 2. No Kotlin/Java/AIDL application implementation remains under Android main.
java_root = ROOT / "app" / "src" / "main" / "java"
kotlin_java_suffixes = {".kt", ".kts", ".java", ".aidl"}
java_sources = source_files(java_root, kotlin_java_suffixes)
if java_sources:
    fail(
        "active app/src/main/java still contains Kotlin/Java/AIDL application "
        f"code ({len(java_sources)} files); the Rust NativeActivity must own "
        "launcher, UI, input, lifecycle and document ingress"
    )

# 3. The shipped manifest must declare NativeActivity as the actual launcher.
manifest_candidates = [
    ROOT / "app" / "src" / "main" / "AndroidManifest.xml",
    ROOT / "rust" / "peanuts-android-shell" / "AndroidManifest.xml",
    ROOT / "rust" / "peanuts-android-shell" / "android" / "AndroidManifest.xml",
]
manifest = next((p for p in manifest_candidates if p.is_file()), None)
if manifest is None:
    fail("no AndroidManifest.xml found at a supported Rust packaging location")
else:
    manifest_text = manifest.read_text(encoding="utf-8")
    activities = re.findall(r"<activity\b[\s\S]*?</activity>", manifest_text)
    launcher_blocks = [
        block for block in activities
        if "android.intent.action.MAIN" in block
        and "android.intent.category.LAUNCHER" in block
    ]
    if len(launcher_blocks) != 1:
        fail("manifest must expose exactly one MAIN/LAUNCHER activity")
    elif (
        "android.app.NativeActivity" not in launcher_blocks[0]
        or not re.search(r'android:exported\s*=\s*"true"', launcher_blocks[0])
    ):
        fail("the sole MAIN/LAUNCHER activity must be exported Rust android.app.NativeActivity")
    if re.search(r'android:name\s*=\s*"[^"]*MainActivity"', manifest_text):
        fail("legacy MainActivity must not be declared in the shipped manifest")

# 4. Rust must own the launcher, a visible UI, SAF ingress and controller/touch input.
rust_roots = [ROOT / "rust" / "peanuts-android-shell", ROOT / "rust" / "peanuts-graphics-core"]
rust_files = [
    path for root in rust_roots for path in source_files(root, {".rs"})
]
rust_text = "\n".join(path.read_text(encoding="utf-8", errors="replace") for path in rust_files)
if not rust_files:
    fail("no Rust Android runtime source found")
if "android_main" not in rust_text and "ANativeActivity_onCreate" not in rust_text:
    fail("Rust Android entrypoint android_main/ANativeActivity_onCreate is missing")
core_src = ROOT / "rust" / "peanuts-graphics-core" / "src"
required_modules = {
    "android_app_ui.rs": ("Rust-owned rendered launcher/game-library UI", "pub"),
    "android_saf.rs": ("Rust-owned SAF picker, persisted folder grants and library", "pub"),
    "android_package_intent.rs": ("Rust-owned external content-URI package ingress", "private"),
    "android_hid.rs": ("Rust-owned keyboard/gamepad/touch forwarding", "pub"),
    "android_host_profile.rs": ("Rust-owned Android host/thermal/memory observations", "pub"),
}
core_lib = core_src / "lib.rs"
core_lib_text = core_lib.read_text(encoding="utf-8") if core_lib.is_file() else ""
for filename, (description, visibility) in required_modules.items():
    module_path = core_src / filename
    module_name = filename.removesuffix(".rs")
    if not module_path.is_file():
        fail(f"{description} is missing: rust/peanuts-graphics-core/src/{filename}")
    declaration = (
        rf"(?m)^\\s*mod {re.escape(module_name)};\\s*$"
        if visibility == "private"
        else rf"(?m)^\\s*pub mod {re.escape(module_name)};\\s*$"
    )
    if not re.search(declaration, core_lib_text):
        fail(f"{description} exists but is not part of the compiled Rust core")
if not re.search(r"egui|vulkan.*ui|ui.*vulkan", rust_text, re.IGNORECASE):
    fail("Rust-rendered application UI is missing (egui or a Vulkan UI renderer)")
if not re.search(r"ACTION_OPEN_DOCUMENT|openFileDescriptor|ContentResolver", rust_text):
    fail("Rust SAF document selection and owned file-descriptor ingress are missing")
if not re.search(r"update_title_hid_key|update_title_hid_axes|update_title_hid_touch", rust_text):
    fail("Rust key/gamepad/touch forwarding to guest HID is missing")
if re.search(r"Java_org_peanuts_atmosphere_", rust_text):
    fail("legacy Java_* application JNI exports remain in Rust source")
if re.search(r'extern "C" fn peanuts_(?!android_native_activity_abi_version)', rust_text):
    fail("application-facing peanuts_* C ABI/FFI bridges remain; Rust components must call Rust components directly")

# 5. CMake and Kotlin/Java Android plugins must not remain in the active app build.
active_build_files = [
    ROOT / "app" / "build.gradle",
    ROOT / "app" / "build.gradle.kts",
    ROOT / "app" / "src" / "main" / "cpp" / "CMakeLists.txt",
    ROOT / "CMakeLists.txt",
    ROOT / "build.gradle",
    ROOT / "build.gradle.kts",
]
active_build_text = []
for path in active_build_files:
    if path.is_file():
        active_build_text.append(path.read_text(encoding="utf-8", errors="replace"))
joined_build_text = "\n".join(active_build_text)
if "externalNativeBuild" in joined_build_text or "CMakeLists.txt" in joined_build_text:
    fail("active Android build still depends on CMake/externalNativeBuild")
if "org.jetbrains.kotlin.android" in joined_build_text:
    fail("active Android build still enables the Kotlin Android plugin")

workflow_root = ROOT / ".github" / "workflows"
workflow_text = "\n".join(
    path.read_text(encoding="utf-8", errors="replace")
    for path in workflow_root.glob("*.yml")
) if workflow_root.exists() else ""
if "1.101.0" not in workflow_text and not (ROOT / "rust-toolchain.toml").is_file():
    fail("CI does not enforce the Rust 1.101.0 toolchain")
if not re.search(r"cargo\s+(?:apk|ndk|build)", workflow_text):
    fail("CI does not build the Rust Android application")

if failures:
    print("ATOMIC RUST ANDROID CUTOVER: NOT READY")
    for index, message in enumerate(failures, start=1):
        print(f"{index}. {message}")
    print(f"\n{len(failures)} acceptance gate(s) remain.")
    sys.exit(1)

print("ATOMIC RUST ANDROID CUTOVER: PASS")
print("Rust owns the shipped launcher, UI, SAF ingress, input and Android build.")
