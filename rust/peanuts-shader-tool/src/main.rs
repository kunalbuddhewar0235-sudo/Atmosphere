use naga::{front::glsl, valid::{Capabilities, ValidationFlags, Validator}, ShaderStage};
use std::{env, fs, path::{Path, PathBuf}, process};

struct Shader {
    file: &'static str,
    stage: ShaderStage,
    symbol: &'static str,
}

const TRIANGLE: [Shader; 2] = [
    Shader { file: "triangle.vert", stage: ShaderStage::Vertex, symbol: "peanuts_triangle_vert_spv" },
    Shader { file: "triangle.frag", stage: ShaderStage::Fragment, symbol: "peanuts_triangle_frag_spv" },
];
const TEXTURE: [Shader; 2] = [
    Shader { file: "texture_sample.vert", stage: ShaderStage::Vertex, symbol: "peanuts_texture_vert_spv" },
    Shader { file: "texture_sample.frag", stage: ShaderStage::Fragment, symbol: "peanuts_texture_frag_spv" },
];

fn compile(source: &str, stage: ShaderStage) -> Result<Vec<u32>, String> {
    let mut frontend = glsl::Frontend::default();
    let options = glsl::Options::from(stage);
    let module = frontend.parse(&options, source)
        .map_err(|e| format!("GLSL parse failed: {e:?}"))?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .map_err(|e| format!("Naga validation failed: {e}"))?;
    let words = naga::back::spv::write_vec(&module, &info, &Default::default(), None)
        .map_err(|e| format!("SPIR-V generation failed: {e}"))?;
    if words.first().copied() != Some(0x0723_0203) {
        return Err("Naga emitted an invalid SPIR-V magic word".into());
    }
    Ok(words)
}

fn compile_shader(source_dir: &Path, shader: &Shader) -> Result<(String, Vec<u32>), String> {
    let path = source_dir.join(shader.file);
    let source = fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let words = compile(&source, shader.stage)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((shader.symbol.to_owned(), words))
}

fn render_header(entries: &[(String, Vec<u32>)]) -> String {
    let mut out = String::from("#pragma once\n#include <cstdint>\n\n");
    for (symbol, words) in entries {
        out.push_str(&format!("static const uint32_t {symbol}[] = {{\n"));
        for chunk in words.chunks(8) {
            out.push_str("  ");
            for word in chunk {
                out.push_str(&format!("0x{word:08x}u, "));
            }
            out.push('\n');
        }
        out.push_str("};\n\n");
    }
    out
}

fn generate(source_dir: &Path, output_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(output_dir).map_err(|e| format!("cannot create output directory: {e}"))?;
    for (name, shaders) in [
        ("triangle_shaders.h", &TRIANGLE[..]),
        ("texture_sample_shaders.h", &TEXTURE[..]),
    ] {
        let entries = shaders.iter()
            .map(|shader| compile_shader(source_dir, shader))
            .collect::<Result<Vec<_>, _>>()?;
        let header = render_header(&entries);
        let output = output_dir.join(name);
        fs::write(&output, header).map_err(|e| format!("cannot write {}: {e}", output.display()))?;
        println!("generated {}", output.display());
    }
    Ok(())
}

fn main() {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() != 2 {
        eprintln!("usage: peanuts-shader-tool <shader-source-dir> <generated-header-dir>");
        process::exit(2);
    }
    let source_dir = PathBuf::from(&args[0]);
    let output_dir = PathBuf::from(&args[1]);
    if let Err(error) = generate(&source_dir, &output_dir) {
        eprintln!("shader compilation failed: {error}");
        process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/src/main/shaders")
    }

    #[test]
    fn all_four_repository_glsl_shaders_compile_to_spirv() {
        for shader in TRIANGLE.iter().chain(TEXTURE.iter()) {
            let (_, words) = compile_shader(&fixture_dir(), shader).unwrap();
            assert!(words.len() > 5);
            assert_eq!(words[0], 0x0723_0203);
        }
    }

    #[test]
    fn generated_headers_are_deterministic_and_keep_renderer_symbols() {
        let entries = TRIANGLE.iter().chain(TEXTURE.iter())
            .map(|shader| compile_shader(&fixture_dir(), shader).unwrap())
            .collect::<Vec<_>>();
        let first = render_header(&entries);
        let second = render_header(&entries);
        assert_eq!(first, second);
        for symbol in ["peanuts_triangle_vert_spv", "peanuts_triangle_frag_spv",
                       "peanuts_texture_vert_spv", "peanuts_texture_frag_spv"] {
            assert!(first.contains(&format!("uint32_t {symbol}[]")));
        }
    }
}
