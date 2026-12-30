//! Gives the program file its icon and its details, which Windows shows in Explorer,
//! in the taskbar and when it asks for administrator rights.

#[path = "src/icon.rs"]
mod icon;

use std::path::{Path, PathBuf};
use std::{env, fs, io};

/// For lists, the title bar and the taskbar, at the usual scales, and for Explorer.
const SIZES: [u32; 10] = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#;

fn main() -> io::Result<()> {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/icon.rs");
    if env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        let file = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets it")).join("icon.ico");
        fs::write(&file, ico())?;
        resources(&file)?;
    }
    Ok(())
}

fn resources(icon: &Path) -> io::Result<()> {
    let mut all = winresource::WindowsResource::new();
    all.set_icon_with_id(&icon.to_string_lossy(), "1");
    all.set_manifest(MANIFEST);
    for (key, value) in [
        ("ProductName", "Files Explorer"),
        // This is the name in the question for administrator rights.
        ("FileDescription", "Files Explorer"),
        ("InternalName", "files-explorer"),
        ("OriginalFilename", "files-explorer.exe"),
        ("LegalCopyright", "Open source, under the MIT licence"),
    ] {
        all.set(key, value);
    }
    all.compile()
}

/// All sizes in one file, each as Windows keeps them in memory.
fn ico() -> Vec<u8> {
    let images = SIZES.map(|size| (size, bitmap(size)));
    let mut file: Vec<u8> = [0_u16, 1, SIZES.len() as u16].iter().flat_map(|n| n.to_le_bytes()).collect();
    let mut at = 6 + 16 * SIZES.len();
    for (size, image) in &images {
        // 256 is written as 0.
        file.extend([*size as u8, *size as u8, 0, 0, 1, 0, 32, 0]);
        file.extend((image.len() as u32).to_le_bytes());
        file.extend((at as u32).to_le_bytes());
        at += image.len();
    }
    file.extend(images.iter().flat_map(|(_, image)| image));
    file
}

fn bitmap(size: u32) -> Vec<u8> {
    // After the colours comes a mask of one bit for each pixel, in rows of whole
    // words. All zeros, as the colours say themselves what can be seen through.
    let mask = (size.div_ceil(32) * 4 * size) as usize;
    let mut image = Vec::new();
    // The height counts the mask as well.
    for n in [40, size, size * 2, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
        image.extend(n.to_le_bytes());
    }
    // From the bottom up, and blue comes first.
    for row in icon::rgba(size).chunks_exact(size as usize * 4).rev() {
        image.extend(row.as_chunks().0.iter().flat_map(|&[r, g, b, a]| [b, g, r, a]));
    }
    image.resize(image.len() + mask, 0);
    image
}
