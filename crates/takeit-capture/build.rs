use takeit_gfx::build::{ShaderSpec, compile_shaders};

const SHADERS: &[ShaderSpec<'_>] = &[ShaderSpec {
    name: "screenshot",
    metal: "src/render/shaders/screenshot.metal",
    hlsl: "src/render/shaders/screenshot.hlsl",
    vs_entry: "bg_vs",
    fs_entry: "bg_fs",
}];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    compile_shaders(SHADERS);
}
