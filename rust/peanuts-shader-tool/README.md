# Peanuts shader tool

This build-time Rust utility owns shader orchestration, validation, SPIR-V checks and deterministic C++ header generation.

Naga 31.0.1 is the default GLSL-to-SPIR-V compiler. Its GLSL frontend currently rejects combined image-sampler declarations such as the Vulkan fixture's uniform sampler2D. For that exact parser limitation only, the tool invokes glslangValidator on the original source file. The source is not rewritten, so the existing Vulkan VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER descriptor contract remains unchanged. All unrelated Naga parsing, validation and SPIR-V errors fail closed.

Run from the repository root (with Naga's narrow glslangValidator compatibility dependency installed):

~~~sh
cargo test --manifest-path rust/peanuts-shader-tool/Cargo.toml
cargo run --manifest-path rust/peanuts-shader-tool/Cargo.toml -- \
  app/src/main/shaders app/src/main/cpp/generated
~~~

The tool is intentionally limited to the four checked-in diagnostic shaders. This migration does not implement Switch NVN shader translation, Maxwell shader ISA decoding, guest shader-language coverage or commercial-game compatibility.
