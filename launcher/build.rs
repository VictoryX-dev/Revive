//! The executables' icon (the VictoryX mark, rendered from src/mark.rs) and, for the
//! installer, a manifest that runs it as the user: written as compiled Windows resources
//! (.res) that the MSVC linker takes as they are. No resource compiler and no committed
//! picture: the icon is drawn here from the same polygons the launcher draws.

#[path = "src/mark.rs"]
#[allow(dead_code)]
mod mark;

use std::path::{Path, PathBuf};

/// The icon's sizes, as Explorer, the taskbar and shortcuts ask for them.
const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_MANIFEST: u16 = 24;

/// Without a manifest, Windows takes an executable named like an installer ("setup") as one
/// that needs an administrator; the installer writes only to the user's own folders.
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/mark.rs");
    // settings::build_text and the update check read them (package.ps1 sets them).
    println!("cargo:rerun-if-env-changed=VICTORYX_VERSION");
    println!("cargo:rerun-if-env-changed=VICTORYX_COMMIT");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if !(windows && msvc) {
        return;
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let icons: Vec<(u16, Vec<u8>)> = SIZES.iter().enumerate().map(|(i, &s)| (i as u16 + 1, icon_image(s))).collect();
    let launcher = write_res(&out.join("victoryx.res"), &icons, None);
    let setup = write_res(&out.join("victoryx-setup.res"), &icons, Some(MANIFEST));
    println!("cargo:rustc-link-arg-bin=victoryx={}", launcher.display());
    println!("cargo:rustc-link-arg-bin=victoryx-setup={}", setup.display());
}

/// One icon image as an icon resource holds it: a 32-bit DIB (height doubled for the mask),
/// bottom-up BGRA, then the 1-bit mask (set where the picture is fully transparent).
fn icon_image(size: u32) -> Vec<u8> {
    let rgba = mark::icon_rgba(size);
    let n = size as usize;
    let mask_row = n.div_ceil(32) * 4;
    let mut d = Vec::with_capacity(40 + n * n * 4 + mask_row * n);
    for v in [40u32, size, size * 2] {
        d.extend(v.to_le_bytes());
    }
    d.extend(1u16.to_le_bytes()); // planes
    d.extend(32u16.to_le_bytes()); // bits per pixel
    for v in [0u32, (n * n * 4 + mask_row * n) as u32, 0, 0, 0, 0] {
        d.extend(v.to_le_bytes());
    }
    for y in (0..n).rev() {
        for x in 0..n {
            let p = &rgba[(y * n + x) * 4..][..4];
            d.extend([p[2], p[1], p[0], p[3]]);
        }
    }
    for y in (0..n).rev() {
        let mut row = vec![0u8; mask_row];
        for x in 0..n {
            if rgba[(y * n + x) * 4 + 3] == 0 {
                row[x / 8] |= 0x80 >> (x % 8);
            }
        }
        d.extend(row);
    }
    d
}

/// A .res file: the empty first entry, one RT_ICON per image, the RT_GROUP_ICON that lists
/// them (id 1: the executable's icon), and the manifest (id 1) when given.
fn write_res(path: &Path, icons: &[(u16, Vec<u8>)], manifest: Option<&str>) -> PathBuf {
    let mut res = Vec::new();
    entry(&mut res, 0, 0, 0, 0, &[]);
    for (id, data) in icons {
        entry(&mut res, RT_ICON, *id, 0x1010, 0x0409, data);
    }
    let mut group = Vec::new();
    for v in [0u16, 1, icons.len() as u16] {
        group.extend(v.to_le_bytes());
    }
    for ((id, data), &size) in icons.iter().zip(SIZES.iter()) {
        let side = if size >= 256 { 0 } else { size as u8 };
        group.extend([side, side, 0, 0]);
        group.extend(1u16.to_le_bytes());
        group.extend(32u16.to_le_bytes());
        group.extend((data.len() as u32).to_le_bytes());
        group.extend(id.to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, 1, 0x1030, 0x0409, &group);
    if let Some(m) = manifest {
        entry(&mut res, RT_MANIFEST, 1, 0x1030, 0x0409, m.as_bytes());
    }
    std::fs::write(path, res).expect("write the .res");
    path.to_path_buf()
}

/// One resource: its 32-byte header (numeric type and name), then its data padded to 4 bytes.
fn entry(res: &mut Vec<u8>, kind: u16, name: u16, flags: u16, language: u16, data: &[u8]) {
    res.extend((data.len() as u32).to_le_bytes());
    res.extend(32u32.to_le_bytes());
    res.extend([0xFFFFu16, kind, 0xFFFF, name].iter().flat_map(|v| v.to_le_bytes()));
    res.extend(0u32.to_le_bytes()); // data version
    res.extend(flags.to_le_bytes());
    res.extend(language.to_le_bytes());
    res.extend(0u32.to_le_bytes()); // version
    res.extend(0u32.to_le_bytes()); // characteristics
    res.extend_from_slice(data);
    while !res.len().is_multiple_of(4) {
        res.push(0);
    }
}
