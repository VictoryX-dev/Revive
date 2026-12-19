//! What the user's own game folder says about the game: its name and its splash picture, from
//! the package's MicrosoftGame.config. Read at run time from the user's copy; ReVIve ships
//! neither (and names no title in its sources).

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameInfo {
    /// `DefaultDisplayName` (or `DisplayName`).
    pub name: Option<String>,
    /// `PublisherDisplayName`.
    pub publisher: Option<String>,
    /// `SplashScreenImage`, when the file is there.
    pub splash: Option<PathBuf>,
    /// The square icon (`Square480x480Logo`, else `Square150x150Logo`), when the file is there.
    pub logo: Option<PathBuf>,
}

/// The value of `attr="..."` in `text`, if any.
fn attr(text: &str, attr: &str) -> Option<String> {
    let key = format!("{attr}=\"");
    let at = text.find(&key)? + key.len();
    let end = text[at..].find('"')?;
    let v = text[at..at + end].trim();
    (!v.is_empty()).then(|| v.replace("&amp;", "&").replace("&apos;", "'"))
}

/// The config beside the game's executable (its name's case varies).
fn config(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("MicrosoftGame.config"))
    })
}

/// What the game folder of `game_exe` says.
pub fn read(game_exe: &Path) -> GameInfo {
    let Some(dir) = game_exe.parent() else {
        return GameInfo::default();
    };
    let Some(text) = config(dir).and_then(|p| std::fs::read(p).ok()) else {
        return GameInfo::default();
    };
    let text = String::from_utf8_lossy(&text);
    GameInfo {
        name: attr(&text, "DefaultDisplayName").or_else(|| attr(&text, "DisplayName")),
        publisher: attr(&text, "PublisherDisplayName"),
        splash: attr(&text, "SplashScreenImage")
            .map(|f| dir.join(f))
            .filter(|p| p.is_file()),
        logo: ["Square480x480Logo", "Square150x150Logo"]
            .iter()
            .filter_map(|a| attr(&text, a))
            .map(|f| dir.join(f))
            .find(|p| p.is_file()),
    }
}

/// A Roman numeral's value (I to XXX), if `w` is one.
#[allow(dead_code)]
fn roman(w: &str) -> Option<u32> {
    let mut total = 0u32;
    let mut last = 0u32;
    for ch in w.chars().rev() {
        let v = match ch {
            'I' => 1,
            'V' => 5,
            'X' => 10,
            _ => return None,
        };
        if v < last {
            total = total.checked_sub(v)?;
        } else {
            total += v;
            last = v;
        }
    }
    (1..=30).contains(&total).then_some(total)
}

/// The name short, as players say it: the initials of a name of three words or more, and a
/// Roman numeral at its end as a number ("Big Space Racing Club IV" -> "BSRC 4"). A short
/// name as it is.
#[allow(dead_code)]
pub fn short_name(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let (words, number) = match words.split_last() {
        Some((last, rest)) if roman(last).is_some() => (rest.to_vec(), roman(last)),
        Some((last, rest)) if last.chars().all(|c| c.is_ascii_digit()) => (rest.to_vec(), last.parse().ok()),
        _ => (words, None),
    };
    let initials = words.len() >= 3;
    let mut out = if initials {
        words
            .iter()
            .filter_map(|w| w.chars().next())
            .collect::<String>()
            .to_uppercase()
    } else {
        words.join(" ").to_uppercase()
    };
    if let Some(n) = number {
        out.push(' ');
        out.push_str(&n.to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names() {
        assert_eq!(short_name("Big Space Racing Club IV"), "BSRC 4");
        assert_eq!(short_name("Moon Harbor Heist XII"), "MHH 12");
        assert_eq!(short_name("Lone Ranger 2"), "LONE RANGER 2");
        assert_eq!(short_name("Starfall"), "STARFALL");
    }

    #[test]
    fn reads_the_config() {
        let dir = std::env::temp_dir().join(format!("vx-gameinfo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("MicrosoftGame.Config"),
            r#"<Game><ShellVisuals DefaultDisplayName="Moon Harbor Heist XII" PublisherDisplayName="Some &amp; Co" SplashScreenImage="splash.png" Square480x480Logo="logo.png" /></Game>"#,
        )
        .unwrap();
        std::fs::write(dir.join("splash.png"), b"x").unwrap();
        std::fs::write(dir.join("logo.png"), b"x").unwrap();
        let info = read(&dir.join("game.exe"));
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(info.name.as_deref(), Some("Moon Harbor Heist XII"));
        assert_eq!(info.publisher.as_deref(), Some("Some & Co"));
        assert!(info.splash.is_some_and(|p| p.ends_with("splash.png")));
        assert!(info.logo.is_some_and(|p| p.ends_with("logo.png")));
    }

    #[test]
    fn roman_values_accept_one_to_thirty_and_reject_other_words() {
        assert_eq!(roman("I"), Some(1));
        assert_eq!(roman("IV"), Some(4));
        assert_eq!(roman("IX"), Some(9));
        assert_eq!(roman("XIV"), Some(14));
        assert_eq!(roman("XXI"), Some(21));
        assert_eq!(roman("XXX"), Some(30));
        assert_eq!(roman("XXXI"), None);
        assert_eq!(roman("XXXX"), None);
        assert_eq!(roman("iv"), None);
        assert_eq!(roman("ABC"), None);
        assert_eq!(roman(""), None);
    }

    #[test]
    fn attr_reads_trimmed_values_unescapes_entities_and_rejects_empty_or_missing() {
        let text = r#"<X DefaultDisplayName=" Moon &amp; Stars " PublisherDisplayName="" Icon="it&apos;s" Other="no close" />"#;
        assert_eq!(attr(text, "DefaultDisplayName").as_deref(), Some("Moon & Stars"));
        assert_eq!(attr(text, "PublisherDisplayName"), None);
        assert_eq!(attr(text, "Icon").as_deref(), Some("it's"));
        assert_eq!(attr(text, "Missing"), None);
        assert_eq!(attr("Broken=\"no end", "Broken"), None);
    }
}
