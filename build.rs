use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::core::PCSTR;

fn main() {
    println!("cargo:rerun-if-changed=assets");
    println!("cargo:rerun-if-changed=src/nv12.hlsl");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico")
        .set_manifest_file("assets/app.manifest")
        .set("ProductName", "UMT Recorder")
        .set("FileDescription", "UMT Recorder");
    if let Err(e) = res.compile() {
        panic!("could not embed the Windows resources: {e}");
    }
    shader("corner", "vs_4_0");
    shader("luma", "ps_4_0");
    shader("chroma", "ps_4_0");
}

/// Compiles one function of `nv12.hlsl` to `$OUT_DIR/<name>.cso`.
fn shader(name: &str, target: &str) {
    let source = std::fs::read("src/nv12.hlsl").expect("src/nv12.hlsl");
    let zero = |s: &str| format!("{s}\0");
    let (entry, target) = (zero(name), zero(target));
    let (mut code, mut errors) = (None, None);
    // SAFETY: the strings end with a zero and outlive the call; the blobs own
    // the memory that is read from them.
    unsafe {
        let result = D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr()),
            PCSTR(target.as_ptr()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        );
        if let Err(e) = result {
            let text = errors.map(|b| {
                let bytes =
                    std::slice::from_raw_parts(b.GetBufferPointer().cast(), b.GetBufferSize());
                String::from_utf8_lossy(bytes).into_owned()
            });
            panic!("{name}: {e} {}", text.unwrap_or_default());
        }
        let code = code.expect("compiled shader");
        let bytes =
            std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let out = std::path::Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR"))
            .join(format!("{name}.cso"));
        std::fs::write(out, bytes).expect("write shader");
    }
}
