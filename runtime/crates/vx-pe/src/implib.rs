//! COFF import libraries (`.lib`).
//!
//! An umbrella import library tells us which DLL provides each API that a
//! console title may link against. That is the map the runtime needs to
//! decide which of our implementations answers which import.

use object::read::archive::ArchiveFile;
use object::read::coff::{ImportFile, ImportName, ImportType};

use crate::{ImportSymbol, PeError};

/// One `dll!export` pair described by an import library.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct LibImport {
    pub dll: String,
    pub export: ImportSymbol,
    pub kind: LibImportKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LibImportKind {
    Code,
    Data,
    Const,
}

/// Result of reading an import library.
#[derive(Debug, Default)]
pub struct ImportLibrary {
    pub imports: Vec<LibImport>,
    /// Members that are not short-format import objects (regular objects,
    /// long-format import descriptors). Reported so nothing is silently lost.
    pub other_members: usize,
}

impl ImportLibrary {
    pub fn parse(data: &[u8]) -> Result<Self, PeError> {
        let archive = ArchiveFile::parse(data)?;
        let mut lib = ImportLibrary::default();
        for member in archive.members() {
            let member = member?;
            let bytes = member.data(data)?;
            match ImportFile::parse(bytes) {
                Ok(import) => lib.imports.push(LibImport {
                    dll: String::from_utf8_lossy(import.dll()).into_owned(),
                    export: match import.import() {
                        ImportName::Name(name) => ImportSymbol::Name {
                            hint: 0,
                            name: String::from_utf8_lossy(name).into_owned(),
                        },
                        ImportName::Ordinal(o) => ImportSymbol::Ordinal(o),
                    },
                    kind: match import.import_type() {
                        ImportType::Code => LibImportKind::Code,
                        ImportType::Data => LibImportKind::Data,
                        ImportType::Const => LibImportKind::Const,
                    },
                }),
                Err(_) => lib.other_members += 1,
            }
        }
        lib.imports.sort();
        lib.imports.dedup();
        Ok(lib)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: u16 = 0;
    const DATA: u16 = 1;
    const CONST: u16 = 2;
    const ORDINAL: u16 = 0;
    const NAME: u16 = 1;
    const NAME_NO_PREFIX: u16 = 2;
    const NAME_UNDECORATE: u16 = 3;
    const NAME_EXPORTAS: u16 = 4;

    /// A short-format COFF import object: symbol, DLL, optional export name.
    fn import_object(
        dll: &[u8],
        symbol: &[u8],
        export: Option<&[u8]>,
        kind: u16,
        name_type: u16,
        ordinal: u16,
    ) -> Vec<u8> {
        let mut strings = Vec::new();
        strings.extend_from_slice(symbol);
        strings.push(0);
        strings.extend_from_slice(dll);
        strings.push(0);
        if let Some(export) = export {
            strings.extend_from_slice(export);
            strings.push(0);
        }
        let mut out = vec![0u8; 20];
        out[0..2].copy_from_slice(&0u16.to_le_bytes());
        out[2..4].copy_from_slice(&0xFFFFu16.to_le_bytes());
        out[4..6].copy_from_slice(&0u16.to_le_bytes());
        out[6..8].copy_from_slice(&0x8664u16.to_le_bytes());
        out[8..12].copy_from_slice(&0u32.to_le_bytes());
        out[12..16].copy_from_slice(&(strings.len() as u32).to_le_bytes());
        out[16..18].copy_from_slice(&ordinal.to_le_bytes());
        out[18..20].copy_from_slice(&(kind | (name_type << 2)).to_le_bytes());
        out.extend_from_slice(&strings);
        out
    }

    fn archive(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = b"!<arch>\n".to_vec();
        for (name, data) in members {
            let mut header = [b' '; 60];
            header[..name.len()].copy_from_slice(name.as_bytes());
            let size = format!("{:<10}", data.len());
            header[48..58].copy_from_slice(&size.as_bytes()[..10]);
            header[58..60].copy_from_slice(b"`\n");
            out.extend_from_slice(&header);
            out.extend_from_slice(data);
            if data.len() % 2 == 1 {
                out.push(b'\n');
            }
        }
        out
    }

    #[test]
    fn parse_reads_kinds_names_ordinals_and_drops_duplicates() {
        let plain_code = import_object(b"kernel32.dll", b"CreateFileW", None, CODE, NAME, 7);
        let data = import_object(b"GAME.DLL", b"_reset", None, DATA, NAME_NO_PREFIX, 0);
        let constant = import_object(b"x.dll", b"?thing@8", None, CONST, NAME_UNDECORATE, 0);
        let ordinal = import_object(b"d3d12.dll", b"Ignored", None, CODE, ORDINAL, 0x1234);
        let export = import_object(
            b"f.dll",
            b"internal",
            Some(b"Exported"),
            DATA,
            NAME_EXPORTAS,
            0,
        );
        let other = b"not an import object at all....";
        let bad_kind = import_object(b"bad.dll", b"bad", None, 3, NAME, 0);
        let bytes = archive(&[
            ("a.obj/", &plain_code),
            ("b.obj/", &data),
            ("c.obj/", &constant),
            ("d.obj/", &ordinal),
            ("e.obj/", &export),
            ("f.obj/", &plain_code),
            ("g.obj/", other),
            ("h.obj/", &bad_kind),
        ]);
        let lib = ImportLibrary::parse(&bytes).expect("archive parses");
        assert_eq!(lib.other_members, 2);
        assert_eq!(
            lib.imports,
            vec![
                LibImport {
                    dll: "GAME.DLL".into(),
                    export: ImportSymbol::Name {
                        hint: 0,
                        name: "reset".into()
                    },
                    kind: LibImportKind::Data,
                },
                LibImport {
                    dll: "d3d12.dll".into(),
                    export: ImportSymbol::Ordinal(0x1234),
                    kind: LibImportKind::Code,
                },
                LibImport {
                    dll: "f.dll".into(),
                    export: ImportSymbol::Name {
                        hint: 0,
                        name: "Exported".into()
                    },
                    kind: LibImportKind::Data,
                },
                LibImport {
                    dll: "kernel32.dll".into(),
                    export: ImportSymbol::Name {
                        hint: 0,
                        name: "CreateFileW".into()
                    },
                    kind: LibImportKind::Code,
                },
                LibImport {
                    dll: "x.dll".into(),
                    export: ImportSymbol::Name {
                        hint: 0,
                        name: "thing".into()
                    },
                    kind: LibImportKind::Const,
                },
            ]
        );
    }

    #[test]
    fn parse_decodes_lossy_utf8_and_ignores_the_ordinal_for_names() {
        let member = import_object(b"a\xFFb.dll", b"sym\xFE", None, CODE, NAME, 99);
        let lib = ImportLibrary::parse(&archive(&[("a.obj/", &member)])).expect("archive parses");
        assert_eq!(lib.other_members, 0);
        assert_eq!(
            lib.imports,
            vec![LibImport {
                dll: "a\u{FFFD}b.dll".into(),
                export: ImportSymbol::Name {
                    hint: 0,
                    name: "sym\u{FFFD}".into()
                },
                kind: LibImportKind::Code,
            }]
        );
        let empty = ImportLibrary::parse(b"!<arch>\n").expect("empty archive");
        assert!(empty.imports.is_empty());
        assert_eq!(empty.other_members, 0);
    }

    #[test]
    fn parse_rejects_bad_archives_and_truncated_members() {
        assert!(matches!(
            ImportLibrary::parse(b""),
            Err(PeError::Malformed(_))
        ));
        assert!(matches!(
            ImportLibrary::parse(b"!<arch>"),
            Err(PeError::Malformed(_))
        ));
        assert!(matches!(
            ImportLibrary::parse(b"not an archive at all"),
            Err(PeError::Malformed(_))
        ));
        // A member whose 60-byte header has no terminator.
        let mut bad = b"!<arch>\n".to_vec();
        bad.extend_from_slice(&[b' '; 60]);
        assert!(matches!(
            ImportLibrary::parse(&bad),
            Err(PeError::Malformed(_))
        ));
        // A member whose declared size runs past the archive end.
        let member = import_object(b"d.dll", b"s", None, CODE, NAME, 0);
        let mut truncated = archive(&[("a.obj/", &member)]);
        truncated.pop();
        assert!(matches!(
            ImportLibrary::parse(&truncated),
            Err(PeError::Malformed(_))
        ));
    }
}
