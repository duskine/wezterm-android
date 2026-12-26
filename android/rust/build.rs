// Build-time shader compiler: GLSL -> SPIR-V for Vulkan (precompiled, no runtime
// shader compiler on device) and GLSL ES 3.00 sources for the GLES fallback.
//
// glslang is a build-dependency and is compiled for the host; only the generated
// SPIR-V binaries and GLSL ES sources are embedded in the Android cdylib.

use std::env;
use std::fs;
use std::path::PathBuf;

use glslang::{CompilerOptions, ShaderInput, ShaderSource, ShaderStage};

const VULKAN_VERSION: &str = "#version 450";
const GLES_VERSION: &str = "#version 300 es";
const FRAGMENT_OUT: &str = "layout(location = 0) out vec4 fragColor;";
const GLES_FRAGMENT_OUT: &str = "out vec4 fragColor;";

fn compile_stage(source: &str, stage: ShaderStage) -> Vec<u32> {
    let compiler = glslang::Compiler::acquire().expect("glslang init");
    let source = ShaderSource::from(source.to_string());
    let input = ShaderInput::new(
        &source,
        stage,
        &CompilerOptions::default(),
        None,
        None,
    )
    .expect("shader input");
    let shader = glslang::Shader::new(&compiler, input).parse().expect("shader parse");

    let mut program = compiler.create_program();
    program.add_shader(&shader);
    program.compile(stage).expect("SPIR-V compile")
}

fn write_spv(path: &PathBuf, words: &[u32]) {
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    fs::write(path, bytes).expect("write spir-v");
}

fn main() {
    let manifest = env::var("CARGO_MANIFEST_DIR").expect("manifest dir");
    let out = PathBuf::from(env::var("OUT_DIR").expect("out dir"));

    let vert_path = PathBuf::from(&manifest).join("shaders/vertex.glsl");
    let frag_path = PathBuf::from(&manifest).join("shaders/fragment.glsl");
    let vert = fs::read_to_string(&vert_path).expect("read vertex shader");
    let frag = fs::read_to_string(&frag_path).expect("read fragment shader");

    // Vulkan GLSL names the vertex built-in gl_VertexIndex; GLSL ES 3.00
    // calls it gl_VertexID. Generate both from one body.
    let vert_gles = vert
        .replacen(VULKAN_VERSION, GLES_VERSION, 1)
        .replace("gl_VertexIndex", "gl_VertexID");
    let frag_gles = frag
        .replacen(VULKAN_VERSION, GLES_VERSION, 1)
        .replacen(FRAGMENT_OUT, GLES_FRAGMENT_OUT, 1);

    let vert_spv = compile_stage(&vert, ShaderStage::Vertex);
    let frag_spv = compile_stage(&frag, ShaderStage::Fragment);

    let vert_spv_path = out.join("vertex.spv");
    let frag_spv_path = out.join("fragment.spv");
    let vert_gles_path = out.join("vertex_gles.glsl");
    let frag_gles_path = out.join("fragment_gles.glsl");

    write_spv(&vert_spv_path, &vert_spv);
    write_spv(&frag_spv_path, &frag_spv);
    fs::write(&vert_gles_path, vert_gles).expect("write gles vertex shader");
    fs::write(&frag_gles_path, frag_gles).expect("write gles fragment shader");

    let shaders_rs = format!(
        "pub const VERTEX_SPV: &[u8] = include_bytes!({vertex:?});\n\
         pub const FRAGMENT_SPV: &[u8] = include_bytes!({frag:?});\n\
         pub const VERTEX_GLSL: &str = include_str!({vert_gles:?});\n\
         pub const FRAGMENT_GLSL: &str = include_str!({frag_gles:?});\n",
        vertex = vert_spv_path.display().to_string(),
        frag = frag_spv_path.display().to_string(),
        vert_gles = vert_gles_path.display().to_string(),
        frag_gles = frag_gles_path.display().to_string(),
    );
    fs::write(out.join("shaders.rs"), shaders_rs).expect("write shaders module");
}