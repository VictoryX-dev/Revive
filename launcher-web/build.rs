//! Tauri's build step, with the executable's icon drawn here from the ReVIve emblem (as
//! launcher/build.rs does, through launcher/src/mark.rs): no icon file is committed, the
//! generated icons/icon.ico is ignored by git. Also sets `--cfg revive_web`, under which the
//! shared gamepage.rs and hud.rs leave out their egui views.

#[path = "../launcher/src/mark.rs"]
#[allow(dead_code)]
mod mark;

const SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../launcher/src/mark.rs");
    println!("cargo:rerun-if-changed=../assets/raw/revive-logo-256.rgba");
    println!("cargo:rerun-if-env-changed=VICTORYX_VERSION");
    println!("cargo:rerun-if-env-changed=VICTORYX_COMMIT");
    println!("cargo::rustc-check-cfg=cfg(revive_web)");
    println!("cargo:rustc-cfg=revive_web");
    std::fs::create_dir_all("icons").expect("icons folder");
    std::fs::write("icons/icon.ico", ico()).expect("icons/icon.ico");
    tauri_build::build();
}

/// An .ico with one 32-bit DIB image per size.
fn ico() -> Vec<u8> {
    let images: Vec<Vec<u8>> = SIZES.iter().map(|&s| dib(s)).collect();
    let mut out = Vec::new();
    out.extend(0u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend((SIZES.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * SIZES.len() as u32;
    for (img, &size) in images.iter().zip(SIZES.iter()) {
        let side = if size >= 256 { 0 } else { size as u8 };
        out.extend([side, side, 0, 0]);
        out.extend(1u16.to_le_bytes());
        out.extend(32u16.to_le_bytes());
        out.extend((img.len() as u32).to_le_bytes());
        out.extend(offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in images {
        out.extend(img);
    }
    out
}

/// One icon image: a 32-bit DIB (height doubled for the mask), bottom-up BGRA, then the mask.
fn dib(size: u32) -> Vec<u8> {
    let rgba = mark::icon_rgba(size);
    let n = size as usize;
    let mask_row = n.div_ceil(32) * 4;
    let mut d = Vec::with_capacity(40 + n * n * 4 + mask_row * n);
    for v in [40u32, size, size * 2] {
        d.extend(v.to_le_bytes());
    }
    d.extend(1u16.to_le_bytes());
    d.extend(32u16.to_le_bytes());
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
