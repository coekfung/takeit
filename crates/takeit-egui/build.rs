use takeit_gfx::build::{ShaderSpec, compile_shaders};

const SHADERS: &[ShaderSpec<'_>] = &[ShaderSpec {
    name: "egui",
    metal: "src/shaders/egui.metal",
    hlsl: "src/shaders/egui.hlsl",
    vs_entry: "egui_vs",
    fs_entry: "egui_fs",
}];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    compile_shaders(SHADERS);
}
