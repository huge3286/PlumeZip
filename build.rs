use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-env-changed=PLUME_VENDOR");
    println!("cargo:rerun-if-changed=assets");
    println!("cargo:rerun-if-changed=ui");
    let dir = env::var_os("PLUME_VENDOR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("vendor"));
    for (name, hash) in [
        (
            "7z.exe",
            "bb01856d2733130c4ab11c24b102963f18c55d8da331cba117e2b46255f6d99f",
        ),
        (
            "7z.dll",
            "aa5c209fe2eb088dc13532fa81b0c8e5d3837343a67688c9e5ff00b640e130d2",
        ),
        (
            "License.txt",
            "519ac0a4bded9c18ea02e0afb71f663d8c47373bd9facd3ac96a79f51d77765d",
        ),
    ] {
        let src = dir.join(name);
        println!("cargo:rerun-if-changed={}", src.display());
        let data = fs::read(&src).expect("Run scripts/prepare.ps1 first");
        assert_eq!(
            format!("{:x}", Sha256::digest(&data)),
            hash,
            "unexpected content in {name}"
        );
        fs::write(out.join(name), data).unwrap();
    }
    let icon = out.join("PlumeZip.ico");
    make_icon(&icon);
    let mut res = winresource::WindowsResource::new();
    res.set_icon(icon.to_str().unwrap())
       .set("ProductName","PlumeZip").set("FileDescription","PlumeZip")
       .set("OriginalFilename","PlumeZip.exe").set("ProductVersion","261231")
       .set("FileVersion","26.12.31.0")
       .set_manifest(r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
         <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security></trustInfo>
         <application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings><dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness><longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware></windowsSettings></application>
         </assembly>"#).compile().unwrap();
    slint_build::compile_with_config(
        "ui/main.slint",
        slint_build::CompilerConfiguration::new().with_style("fluent".into()),
    )
    .unwrap();
}

fn make_icon(target: &Path) {
    let svg = fs::read("assets/logo.svg").unwrap();
    let tree = resvg::usvg::Tree::from_data(&svg, &Default::default()).unwrap();
    let sizes = [16u32, 24, 32, 48, 64, 128, 256];
    let mut data = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut offset = 6 + 16 * sizes.len() as u32;
    let mut payload = Vec::new();
    for size in sizes {
        let mut pixmap = tiny_skia::Pixmap::new(size, size).unwrap();
        let scale = size as f32 / tree.size().width();
        resvg::render(
            &tree,
            tiny_skia::Transform::from_scale(scale, scale),
            &mut pixmap.as_mut(),
        );
        let bytes = pixmap.encode_png().unwrap();
        data.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        data.extend((bytes.len() as u32).to_le_bytes());
        data.extend(offset.to_le_bytes());
        offset += bytes.len() as u32;
        payload.extend(bytes);
    }
    data.extend(payload);
    fs::write(target, data).unwrap();
}
