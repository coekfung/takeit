/// Descriptor of a shader pair whose Windows HLSL is precompiled to DXBC at build time.
#[derive(Clone, Copy, Debug)]
pub struct ShaderSpec<'a> {
    pub name: &'a str,
    pub hlsl: &'a str,
    pub vs_entry: &'a str,
    pub fs_entry: &'a str,
}

/// Precompile shaders for the active target into `OUT_DIR` for `shader_program!`.
///
/// On Windows targets each HLSL file is compiled into `<name>.vs.dxbc` and `<name>.ps.dxbc`.
/// On macOS targets this is a no-op because MSL sources are embedded directly.
pub fn compile_shaders(shaders: &[ShaderSpec<'_>]) {
    #[cfg(target_os = "windows")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_fxc::compile_all(shaders);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = shaders;
}

#[cfg(target_os = "windows")]
mod windows_fxc {
    use std::ffi::CString;
    use std::path::PathBuf;
    use std::{env, fs};

    use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::core::PCSTR;

    use super::ShaderSpec;

    pub(super) fn compile_all(shaders: &[ShaderSpec<'_>]) {
        let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR missing"));
        for spec in shaders {
            println!("cargo:rerun-if-changed={}", spec.hlsl);
            let source = fs::read_to_string(spec.hlsl)
                .unwrap_or_else(|err| panic!("failed to read shader {}: {err}", spec.hlsl));
            let vs = compile(&source, spec.vs_entry, "vs_5_0", spec.hlsl);
            let ps = compile(&source, spec.fs_entry, "ps_5_0", spec.hlsl);
            fs::write(out_dir.join(format!("{}.vs.dxbc", spec.name)), vs)
                .unwrap_or_else(|err| panic!("failed to write {}.vs.dxbc: {err}", spec.name));
            fs::write(out_dir.join(format!("{}.ps.dxbc", spec.name)), ps)
                .unwrap_or_else(|err| panic!("failed to write {}.ps.dxbc: {err}", spec.name));
        }
    }

    fn compile(source: &str, entry: &str, target: &str, path: &str) -> Vec<u8> {
        let entry_c = CString::new(entry).expect("invalid shader entry name");
        let target_c = CString::new(target).expect("invalid shader target");
        let mut code = None;
        let mut err = None;
        let res = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                PCSTR::null(),
                None,
                None,
                PCSTR(entry_c.as_ptr().cast()),
                PCSTR(target_c.as_ptr().cast()),
                D3DCOMPILE_OPTIMIZATION_LEVEL3,
                0,
                &mut code,
                Some(&mut err),
            )
        };
        if let Err(hr) = res {
            let detail = err
                .map(|b| String::from_utf8_lossy(blob_slice(&b)).into_owned())
                .unwrap_or_default();
            panic!("HLSL compile failed for {path} ({entry}/{target}): {hr} {detail}");
        }
        let blob = code.expect("D3DCompile succeeded without bytecode");
        blob_slice(&blob).to_vec()
    }

    fn blob_slice(blob: &ID3DBlob) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
        }
    }
}
