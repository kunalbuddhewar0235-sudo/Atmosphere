# Peanuts shader tool

This build-time Rust utility compiles the repository's Vulkan GLSL 450 diagnostic shaders to SPIR-V using Naga, validates each module, and emits the two C++ headers consumed by the existing Vulkan renderer.

Run from the repository root:

```sh
cargo test --manifest-path rust/peanuts-shader-tool/Cargo.toml
cargo run --manifest-path rust/peanuts-shader-tool/Cargo.toml -- \
  app/src/main/shaders app/src/main/cpp/generated
```

The tool is intentionally limited to the four checked-in shaders. Expanding shader language coverage for guest NVN/Maxwell translation requires separate conformance work; passing these tests does not establish compatibility with arbitrary game shaders.
