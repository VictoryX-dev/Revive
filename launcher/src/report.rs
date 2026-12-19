//! "Zip logs for a report": the newest run logs, the game's and the launcher's settings and a
//! page about this PC and the start, in one zip in the logs folder, with the user's name and the
//! computer's name taken out.

use std::path::{Path, PathBuf};

/// What goes in: (name in the zip, its text).
fn gather(data_dir: &Path, runtime_dir: Option<&Path>, about: &str) -> Vec<(String, String)> {
    let mut out = vec![("about.txt".to_owned(), about.to_owned())];
    let logs = crate::state::logs_dir();
    let mut runs: Vec<PathBuf> = std::fs::read_dir(&logs)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("run-") && n.ends_with(".log"))
                })
                .collect()
        })
        .unwrap_or_default();
    // The stamp in the name sorts by time: the newest three.
    runs.sort();
    for p in runs.iter().rev().take(3) {
        if let (Some(n), Ok(t)) = (p.file_name(), std::fs::read(p)) {
            out.push((
                format!("logs/{}", n.to_string_lossy()),
                String::from_utf8_lossy(&t).into_owned(),
            ));
        }
    }
    let mut add = |name: &str, p: PathBuf| {
        if let Ok(t) = std::fs::read(&p) {
            out.push((name.to_owned(), String::from_utf8_lossy(&t).into_owned()));
        }
    };
    add("game/settings.ini", crate::gamesettings::settings_path(data_dir));
    add("game/menu_style.ini", crate::gamesettings::menu_path(data_dir));
    if let Some(r) = runtime_dir {
        add("game/controls.ini", r.join("controls.ini"));
    }
    add("launcher.toml", crate::settings::settings_path());
    out
}

/// `text` with the user's name and the computer's name replaced, whatever their case.
fn scrub(text: &str, names: &[(String, &str)]) -> String {
    let mut out = text.to_owned();
    for (name, with) in names {
        if name.len() < 2 {
            continue;
        }
        let lower = out.to_lowercase();
        let needle = name.to_lowercase();
        // Lower-casing keeps byte offsets only for ASCII; otherwise replace as written.
        if lower.len() != out.len() {
            out = out.replace(name.as_str(), with);
            continue;
        }
        let mut s = String::with_capacity(out.len());
        let mut at = 0;
        while let Some(i) = lower[at..].find(&needle) {
            s.push_str(&out[at..at + i]);
            s.push_str(with);
            at += i + needle.len();
        }
        s.push_str(&out[at..]);
        out = s;
    }
    out
}

fn names() -> Vec<(String, &'static str)> {
    let mut v = Vec::new();
    for (var, with) in [("USERNAME", "<user>"), ("COMPUTERNAME", "<pc>")] {
        if let Ok(n) = std::env::var(var) {
            v.push((n, with));
        }
    }
    // The profile folder's own name, when it differs from the account's.
    if let Some(p) = std::env::var_os("USERPROFILE")
        && let Some(n) = Path::new(&p).file_name()
    {
        let n = n.to_string_lossy().into_owned();
        if !v.iter().any(|(x, _)| x.eq_ignore_ascii_case(&n)) {
            v.push((n, "<user>"));
        }
    }
    v
}

/// A zip of stored (uncompressed) files.
fn zip(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let crc = crate::shot::crc32(data);
        let offset = out.len() as u32;
        let n = name.as_bytes();
        let header = |sig: u32, central: bool| {
            let mut h = Vec::new();
            h.extend_from_slice(&sig.to_le_bytes());
            if central {
                h.extend_from_slice(&20u16.to_le_bytes());
            }
            h.extend_from_slice(&20u16.to_le_bytes()); // version needed
            h.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 names
            h.extend_from_slice(&0u16.to_le_bytes()); // stored
            h.extend_from_slice(&0u16.to_le_bytes()); // time
            h.extend_from_slice(&0x21u16.to_le_bytes()); // date: 1980-01-01
            h.extend_from_slice(&crc.to_le_bytes());
            h.extend_from_slice(&(data.len() as u32).to_le_bytes());
            h.extend_from_slice(&(data.len() as u32).to_le_bytes());
            h.extend_from_slice(&(n.len() as u16).to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes()); // extra
            if central {
                h.extend_from_slice(&0u16.to_le_bytes()); // comment
                h.extend_from_slice(&0u16.to_le_bytes()); // disk
                h.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
                h.extend_from_slice(&0u32.to_le_bytes()); // external attributes
                h.extend_from_slice(&offset.to_le_bytes());
            }
            h.extend_from_slice(n);
            h
        };
        out.extend(header(0x0403_4b50, false));
        out.extend_from_slice(data);
        central.extend(header(0x0201_4b50, true));
    }
    let start = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&start.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Writes the zip into the logs folder. Ok: its path.
pub fn write(data_dir: &Path, runtime_dir: Option<&Path>, about: &str) -> std::io::Result<PathBuf> {
    let names = names();
    let files: Vec<(String, Vec<u8>)> = gather(data_dir, runtime_dir, about)
        .into_iter()
        .map(|(n, t)| (n, scrub(&t, &names).into_bytes()))
        .collect();
    let dir = crate::state::logs_dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("revive-report-{}.zip", crate::state::stamp()));
    std::fs::write(&path, zip(&files))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_go_whatever_their_case() {
        let n = vec![("Jane".to_owned(), "<user>"), ("DESK-01".to_owned(), "<pc>")];
        assert_eq!(
            scrub(r"D:\Profiles\JANE\x and D:\Profiles\jane\y on desk-01", &n),
            r"D:\Profiles\<user>\x and D:\Profiles\<user>\y on <pc>"
        );
    }

    #[test]
    fn scrub_skips_single_character_names_and_handles_non_ascii_text() {
        let n = vec![
            ("Jane".to_owned(), "<user>"),
            ("XY".to_owned(), "<x>"),
            ("A".to_owned(), "<a>"),
        ];
        assert_eq!(scrub("İstanbul and Jane", &n), "İstanbul and <user>");
        assert_eq!(scrub("A XY", &n), "A <x>");
    }

    #[test]
    fn the_zip_has_its_end_record() {
        let z = zip(&[("a.txt".into(), b"hello".to_vec())]);
        assert_eq!(&z[..4], &0x0403_4b50u32.to_le_bytes());
        let end = z.len() - 22;
        assert_eq!(&z[end..end + 4], &0x0605_4b50u32.to_le_bytes());
    }
}
