//! `victory.exe` exports what the D3D12 runtime reads to load the Agility
//! SDK's `D3D12Core.dll` from `D3D12\` (src/agility.rs, build.rs): read from
//! the built exe's own export table, as Windows reads it.

#![cfg(windows)]

use victory_pe::ImageInfo;
use victory_pe::layout::{read_u32, read_u64};

#[test]
fn exe_exports_the_agility_sdk_version_and_path() {
    let data = std::fs::read(env!("CARGO_BIN_EXE_victory")).unwrap();
    let info = ImageInfo::parse(&data).unwrap();
    let rva = |name: &str| {
        info.exports
            .iter()
            .find(|e| e.name.as_deref() == Some(name))
            .and_then(|e| e.rva)
            .unwrap_or_else(|| panic!("victory.exe does not export {name}"))
    };
    let at = |rva: u32| info.rva_to_file_offset(rva).unwrap() as usize;

    let version = read_u32(&data, at(rva("D3D12SDKVersion"))).unwrap();
    let declared = include_str!("../src/agility.rs")
        .lines()
        .find_map(|l| l.strip_prefix("pub const SDK_VERSION: u32 = "))
        .and_then(|v| v.strip_suffix(';'))
        .unwrap()
        .parse::<u32>()
        .unwrap();
    assert_eq!(version, declared);

    // `const char*`: a pointer at the preferred base to a NUL-ended string.
    let pointer = read_u64(&data, at(rva("D3D12SDKPath"))).unwrap();
    let string = at(u32::try_from(pointer - info.image_base).unwrap());
    let end = data[string..].iter().position(|&b| b == 0).unwrap();
    assert_eq!(&data[string..string + end], b".\\D3D12\\");
}
