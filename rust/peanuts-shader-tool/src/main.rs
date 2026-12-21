use naga::{front::glsl, valid::{Capabilities, ValidationFlags, Validator}, ShaderStage};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{self, Command},
    sync::atomic::{AtomicU64, Ordering},
};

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

const SPIRV_MAGIC: u32 = 0x0723_0203;
static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

fn verify_spirv(words: &[u32], compiler: &str) -> Result<(), String> {
    if words.first().copied() != Some(SPIRV_MAGIC) {
        return Err(format!("{compiler} emitted an invalid SPIR-V magic word"));
    }
    if words.len() < 5 {
        return Err(format!("{compiler} emitted a truncated SPIR-V module"));
    }
    Ok(())
}

fn compile_with_naga(source: &str, stage: ShaderStage) -> Result<Vec<u32>, String> {
    let mut frontend = glsl::Frontend::default();
    let options = glsl::Options::from(stage);
    let module = frontend.parse(&options, source)
        .map_err(|error| format!("GLSL parse failed: {error:?}"))?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .map_err(|error| format!("Naga validation failed: {error}"))?;
    let words = naga::back::spv::write_vec(&module, &info, &Default::default(), None)
        .map_err(|error| format!("SPIR-V generation failed: {error}"))?;
    verify_spirv(&words, "Naga")?;
    Ok(words)
}

/// Naga 31 does not parse GLSL combined image samplers in uniform declarations.
/// Restrict the compatibility path to that exact parser limitation; unrelated
/// parse and validation failures must remain hard errors.
fn needs_combined_sampler_fallback(source: &str, error: &str) -> bool {
    if !error.contains("NotImplemented(\"variable qualifier\")") {
        return false;
    }

    source.lines().any(|line| {
        let code = line.split("//").next().unwrap_or("");
        let tokens: Vec<_> = code.split_whitespace().collect();
        let Some(uniform_index) = tokens.iter().position(|token| *token == "uniform") else {
            return false;
        };
        tokens.iter().skip(uniform_index + 1)
            .any(|token| token.starts_with("sampler"))
    })
}

fn stage_argument(stage: ShaderStage) -> &'static str {
    match stage {
        ShaderStage::Vertex => "vert",
        ShaderStage::Fragment => "frag",
        _ => unreachable!("only vertex and fragment fixtures are registered"),
    }
}

fn compile_with_glslang(path: &Path, stage: ShaderStage) -> Result<Vec<u32>, String> {
    let sequence = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
    let output_path = env::temp_dir().join(format!(
        "peanuts-shader-{}-{sequence}.spv",
        process::id()
    ));

    let command = Command::new("glslangValidator")
        .arg("-V")
        .arg("-S")
        .arg(stage_argument(stage))
        .arg(path)
        .arg("-o")
        .arg(&output_path)
        .output()
        .map_err(|error| format!(
            "Naga cannot parse this combined sampler declaration and glslangValidator could not start: {error}"
        ))?;

    if !command.status.success() {
        let _ = fs::remove_file(&output_path);
        return Err(format!(
            "glslangValidator compatibility fallback failed for {}: {}{}",
            path.display(),
            String::from_utf8_lossy(&command.stdout),
            String::from_utf8_lossy(&command.stderr)
        ));
    }

    let bytes = fs::read(&output_path)
        .map_err(|error| format!("cannot read glslang SPIR-V output {}: {error}", output_path.display()));
    let _ = fs::remove_file(&output_path);
    let bytes = bytes?;
    if bytes.len() % 4 != 0 {
        return Err(format!("glslang emitted a non-word-aligned SPIR-V module for {}", path.display()));
    }

    let words: Vec<u32> = bytes.chunks_exact(4)
        .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect();
    verify_spirv(&words, "glslangValidator")?;
    Ok(words)
}

fn compile_shader(source_dir: &Path, shader: &Shader) -> Result<(String, Vec<u32>), String> {
    let path = source_dir.join(shader.file);
    let source = fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;

    let words = match compile_with_naga(&source, shader.stage) {
        Ok(words) => words,
        Err(error) if needs_combined_sampler_fallback(&source, &error) => {
            eprintln!(
                "Naga GLSL frontend lacks combined image-sampler support; preserving the source and using glslangValidator for {}",
                path.display()
            );
            compile_with_glslang(&path, shader.stage)
                .map_err(|fallback_error| format!("{}: {fallback_error}", path.display()))?
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };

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
    fs::create_dir_all(output_dir)
        .map_err(|error| format!("cannot create output directory: {error}"))?;
    for (name, shaders) in [
        ("triangle_shaders.h", &TRIANGLE[..]),
        ("texture_sample_shaders.h", &TEXTURE[..]),
    ] {
        let entries = shaders.iter()
            .map(|shader| compile_shader(source_dir, shader))
            .collect::<Result<Vec<_>, _>>()?;
        let header = render_header(&entries);
        let output = output_dir.join(name);
        fs::write(&output, header)
            .map_err(|error| format!("cannot write {}: {error}", output.display()))?;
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
    fn combined_sampler_fallback_is_narrowly_gated() {
        let naga_error = "GLSL parse failed: ParseErrors { errors: [Error { kind: NotImplemented(\"variable qualifier\") }] }";
        assert!(needs_combined_sampler_fallback(
            "layout(set=0,binding=0) uniform sampler2D sourceTexture;",
            naga_error
        ));
        assert!(needs_combined_sampler_fallback(
            "uniform highp samplerCube environmentMap;",
            naga_error
        ));
        assert!(!needs_combined_sampler_fallback(
            "layout(location=0) in vec2 uv;",
            naga_error
        ));
        assert!(!needs_combined_sampler_fallback(
            "uniform sampler2D sourceTexture;",
            "GLSL parse failed: unexpected token"
        ));
        assert!(!needs_combined_sampler_fallback(
            "uniform vec4 color;",
            naga_error
        ));
    }

    #[test]
    fn all_four_repository_glsl_shaders_compile_to_valid_spirv() {
        for shader in TRIANGLE.iter().chain(TEXTURE.iter()) {
            let (_, words) = compile_shader(&fixture_dir(), shader).unwrap();
            assert!(words.len() > 5);
            assert_eq!(words[0], SPIRV_MAGIC);
        }
    }

    #[test]
    fn combined_sampler_shader_uses_compatibility_compiler_without_source_rewrite() {
        let path = fixture_dir().join("texture_sample.frag");
        let source = fs::read_to_string(&path).unwrap();
        assert!(source.contains("uniform sampler2D sourceTexture;"));
        let (_, words) = compile_shader(&fixture_dir(), &TEXTURE[1]).unwrap();
        assert_eq!(words[0], SPIRV_MAGIC);
    }

    #[test]
    fn generated_headers_are_deterministic_and_keep_renderer_symbols() {
        let entries = TRIANGLE.iter().chain(TEXTURE.iter())
            .map(|shader| compile_shader(&fixture_dir(), shader).unwrap())
            .collect::<Vec<_>>();
        let first = render_header(&entries);
        let second = render_header(&entries);
        assert_eq!(first, second);
        for symbol in [
            "peanuts_triangle_vert_spv",
            "peanuts_triangle_frag_spv",
            "peanuts_texture_vert_spv",
            "peanuts_texture_frag_spv",
        ] {
            assert!(first.contains(&format!("uint32_t {symbol}[]")));
        }
    }
}
