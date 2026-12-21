//! The settings file: an ini of `key = value` lines under `[section]`
//! headers, with `;` or `#` comments. Kept as its lines, so that a value
//! changed from the menu replaces its one line and every comment stays.

use vx_game::settings::{Page, SETTINGS, Setting, When};

pub(super) struct File {
    lines: Vec<String>,
}

/// One `key = value` line: its number (from 1), the key and the value,
/// trimmed, without an inline comment.
pub(super) struct Entry<'a> {
    pub(super) line: usize,
    pub(super) key: &'a str,
    pub(super) value: &'a str,
}

/// A line's key and value, if it is a `key = value` line.
fn entry(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with([';', '#', '[']) {
        return None;
    }
    let (key, value) = t.split_once('=')?;
    let value = value.split([';', '#']).next().unwrap_or("");
    Some((key.trim(), value.trim()))
}

/// A `key = value` line's inline comment, from its `;` or `#` on (what
/// [`entry`] leaves out of the value), trailing spaces left out.
fn inline_comment(line: &str) -> Option<&str> {
    let (_, value) = line.split_once('=')?;
    let at = value.find([';', '#'])?;
    Some(value[at..].trim_end())
}

/// The section a page's options are in.
pub(super) fn section(page: Page) -> &'static str {
    match page {
        Page::Picture => "picture",
        Page::Untested => "untested",
    }
}

impl File {
    pub(super) fn parse(text: &str) -> File {
        // A byte order mark (an editor's "UTF-8 with BOM") would otherwise
        // stay on the first line and hide its key, as `controls.ini` skips it.
        File {
            lines: text
                .trim_start_matches('\u{FEFF}')
                .lines()
                .map(|l| match entry(l).and_then(|(k, _)| vx_game::settings::renamed_key(k).map(|new| (k, new))) {
                    // An option's old key is read, and saved again, as its current one.
                    Some((old, new)) => l.replacen(old, new, 1),
                    None => l.to_owned(),
                })
                .collect(),
        }
    }

    /// Lines that are not entries, comments, blank or a section header.
    pub(super) fn strays(&self) -> impl Iterator<Item = usize> + '_ {
        self.lines.iter().enumerate().filter_map(|(i, l)| {
            let t = l.trim();
            let plain = t.is_empty()
                || t.starts_with([';', '#'])
                || (t.starts_with('[') && t.ends_with(']'));
            (!plain && entry(l).is_none()).then_some(i + 1)
        })
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = Entry<'_>> {
        self.lines.iter().enumerate().filter_map(|(i, l)| {
            entry(l).map(|(key, value)| Entry {
                line: i + 1,
                key,
                value,
            })
        })
    }

    /// `key = value` in place of the key's last line; a key the file does
    /// not have goes at the end of its section, a section it does not have
    /// at the end of the file. The replaced line's inline comment stays
    /// after the new value.
    pub(super) fn set(&mut self, key: &str, value: &str, page: Page) {
        let line = format!("{key} = {value}");
        if let Some(i) = self
            .lines
            .iter()
            .rposition(|l| entry(l).is_some_and(|(k, _)| k == key))
        {
            self.lines[i] = match inline_comment(&self.lines[i]) {
                Some(comment) => format!("{line} {comment}"),
                None => line,
            };
            return;
        }
        let header = format!("[{}]", section(page));
        match self.lines.iter().position(|l| l.trim() == header) {
            Some(start) => {
                // After the section's last entry, or its header.
                let end = self.lines[start + 1..]
                    .iter()
                    .position(|l| l.trim().starts_with('['))
                    .map_or(self.lines.len(), |n| start + 1 + n);
                let after = (start + 1..end)
                    .rev()
                    .find(|&i| entry(&self.lines[i]).is_some())
                    .unwrap_or(start);
                self.lines.insert(after + 1, line);
            }
            None => {
                self.lines.push(String::new());
                self.lines.push(header);
                self.lines.push(line);
            }
        }
    }

    pub(super) fn text(&self) -> String {
        let mut text = self.lines.join("\n");
        text.push('\n');
        text
    }
}

/// The values an option takes, for its comment and for a warning.
pub(super) fn values(setting: &Setting) -> String {
    let numbers: Vec<Option<i64>> = setting
        .choices
        .iter()
        .map(|c| c.text.parse::<i64>().ok().filter(|&n| n as f64 == c.value))
        .collect();
    let consecutive = numbers.len() > 4
        && numbers.iter().all(Option::is_some)
        && numbers
            .windows(2)
            .all(|w| w[1].unwrap() == w[0].unwrap() + 1);
    if consecutive {
        return format!(
            "default, {} to {}",
            setting.choices[0].text,
            setting.choices[setting.choices.len() - 1].text
        );
    }
    let mut out = String::from("default");
    for c in setting.choices {
        out.push_str(", ");
        out.push_str(c.text);
    }
    out
}

/// When a change takes effect, as the file's comments say it (always English).
pub(super) fn when(when: When) -> String {
    match when {
        When::Now => "Takes effect at once.".into(),
        When::Reset => "Takes effect at once: the title makes its renderer's resources again.".into(),
        When::Start(why) => format!("Takes effect at the next start ({why})."),
    }
}

/// Localised version of [`when`] for the F10 overlay menu.
pub(super) fn when_localized(when: When) -> String {
    match when {
        When::Now => vx_core::i18n::text("menu.effect.now").to_owned(),
        When::Reset => vx_core::i18n::text("menu.effect.reset").to_owned(),
        When::Start(why) => vx_core::i18n::format("menu.effect.start", &[&localize_start_reason(why)]),
    }
}

fn localize_start_reason(why: &str) -> &str {
    let key = match why {
        "the title makes its window and back buffers at this size once, at start" => "setting.start_reason.resolution",
        "no hook of the condition of the settings manager's update" => "setting.start_reason.no_update_hook",
        "neither DLSS nor FSR is there, or no hook of the title's frame reset" => "setting.start_reason.no_upscaler_or_reset",
        _ => return why,
    };
    vx_core::i18n::text(key)
}

/// The file as it is written when there is none: every option at its
/// default, which leaves the title's own values.
pub(super) fn default_text() -> String {
    let mut out = String::from(
        "; The compatibility layer's settings for this title: the title's graphics settings, which the
; console build has no menu for, and the layer's own options.
;
; `default` leaves the title's own value (the layer's, for one of the layer's options): with every key at
; default this file changes nothing. The menu over the game (F10) shows the same options and writes
; each change here at once, keeping these comments. An environment variable that sets the same thing
; (each option's comment names it) wins over this file. Unknown keys and values not listed are
; reported in the log and ignored.
",
    );
    for page in [Page::Picture, Page::Untested] {
        out.push('\n');
        match page {
            Page::Picture => out.push_str("; Settings whose effect was read in the title's code.\n"),
            Page::Untested => out.push_str(
                "; Untested: settings the title reads whose effect on this host is not known. Quality levels:\n\
                 ; low, medium, high, ultra.\n",
            ),
        }
        out.push_str(&format!("[{}]\n", section(page)));
        for s in SETTINGS.iter().filter(|s| s.page == page) {
            out.push('\n');
            out.push_str(&format!("; {}. {}\n", s.label, s.about));
            let mut tail = format!("Values: {}. {}", values(s), when(s.when));
            if let Some(var) = s.env {
                tail.push_str(&format!(" {var} wins over it."));
            }
            out.push_str(&format!("; {tail}\n"));
            out.push_str(&format!("{} = default\n", s.key));
        }
    }
    // The layer's own keys (`super::LAYER_KEYS`), not in the menu.
    out.push_str(
        "\n; Layer settings read at startup.\n\
         [layer]\n\
         \n\
         ; Pipeline cache folder. Where compiled pipelines (the driver's blobs) and the lists of the title's\n\
         ; pipelines are kept, in place of the `pipelines` folder of the cache. A path with `;` or `#` in it\n\
         ; cannot be written here (the variable takes any).\n\
         ; Values: default, a folder's path. Takes effect at the next start. VICTORYX_PIPELINE_CACHE_DIR wins over it.\n\
         pipeline_cache_dir = default\n\
         \n\
         ; Keep warmed graphics pipelines resident in system RAM. Enable only on PCs with 64 GB\n\
         ; or more of installed system RAM and sufficient commit headroom.\n\
         ; Values: default (off), off, on. Takes effect at the next start. VICTORYX_KEEP_GRAPHICS_PIPELINES wins.\n\
         keep_graphics_pipelines = default\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use vx_game::settings::Choice;

    #[test]
    fn a_byte_order_mark_does_not_hide_the_first_line() {
        // Notepad's "UTF-8 with BOM" and PowerShell 5's `-Encoding UTF8`
        // start the file with U+FEFF.
        let file = File::parse("\u{FEFF}upscaler = fsr ; comment\n[picture]\nreflex = on\n");
        let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
        assert_eq!(entries, [("upscaler", "fsr"), ("reflex", "on")]);
        assert_eq!(file.strays().count(), 0);

        let commented = File::parse("\u{FEFF}; The settings\n[picture]\n");
        assert_eq!(commented.strays().count(), 0);
    }

    #[test]
    fn an_old_key_is_read_and_saved_as_the_current_one() {
        let mut file = File::parse("[untested]\ntex_lod_scale_buildings = 0.75 ; mine\nlod_scale = 2\n");
        let keys: Vec<(String, String)> = file.entries().map(|e| (e.key.to_owned(), e.value.to_owned())).collect();
        assert_eq!(keys[0], ("texture_distance_buildings".to_owned(), "0.75".to_owned()));
        assert_eq!(keys[1], ("object_detail_distance".to_owned(), "2".to_owned()));
        file.set("texture_distance_buildings", "1", Page::Untested);
        assert_eq!(
            file.text(),
            "[untested]\ntexture_distance_buildings = 1 ; mine\nobject_detail_distance = 2\n"
        );
    }

    #[test]
    fn a_value_changed_from_the_menu_keeps_its_lines_comment() {
        let mut file = File::parse("[picture]\nupscaler = fsr ; best on my card\nreflex = on # boost stutters\nsharpening = 0.5\n");
        file.set("upscaler", "dlss", Page::Picture);
        file.set("reflex", "off", Page::Picture);
        file.set("sharpening", "0.2", Page::Picture);
        assert_eq!(
            file.text(),
            "[picture]\nupscaler = dlss ; best on my card\nreflex = off # boost stutters\nsharpening = 0.2\n"
        );
        let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
        assert_eq!(entries, [("upscaler", "dlss"), ("reflex", "off"), ("sharpening", "0.2")]);
    }

    fn setting(choices: &'static [Choice]) -> Setting {
        Setting {
            key: "k",
            page: Page::Picture,
            label: "L",
            about: "A",
            target: vx_game::settings::Target::Reflex,
            choices,
            when: When::Now,
            env: None,
        }
    }

    #[test]
    fn entries_skip_blank_comments_headers_and_lines_without_a_value() {
        let file = File::parse(
            "\n; comment = no\n# other = no\n[picture]\n  key = value  \nkey2=value2 ; note\nkey3 = a#b\nnovalue\n= blank key\nkey4 = ; empty\n",
        );
        let entries: Vec<(usize, &str, &str)> =
            file.entries().map(|e| (e.line, e.key, e.value)).collect();
        assert_eq!(
            entries,
            [
                (5, "key", "value"),
                (6, "key2", "value2"),
                (7, "key3", "a"),
                (9, "", "blank key"),
                (10, "key4", ""),
            ]
        );
        assert_eq!(entry("  a = b ; c"), Some(("a", "b")));
        assert_eq!(entry("[picture]"), None);
        assert_eq!(entry("  "), None);
        assert_eq!(entry("a = 1 # c"), Some(("a", "1")));
        assert_eq!(inline_comment("a = 1 ; c  "), Some("; c"));
        assert_eq!(inline_comment("a = 1"), None);
        assert_eq!(inline_comment("; whole line ; c"), None);
    }

    #[test]
    fn strays_are_the_lines_that_are_not_entries_comments_blanks_or_headers() {
        let file = File::parse(
            "[picture]\na = 1\n; comment\n# comment\n\nnot an entry\n[unclosed\n[two] words\na = 1\nb\n",
        );
        let strays: Vec<usize> = file.strays().collect();
        assert_eq!(strays, [6, 7, 8, 10]);
        assert_eq!(File::parse("").strays().count(), 0);
        assert_eq!(
            File::parse("[picture]\n; only comments\n").strays().count(),
            0
        );
    }

    #[test]
    fn text_normalises_line_endings_and_ends_with_one_newline() {
        assert_eq!(File::parse("a = 1\r\nb = 2\r\n").text(), "a = 1\nb = 2\n");
        assert_eq!(File::parse("a = 1\n\n\n").text(), "a = 1\n\n\n");
        assert_eq!(File::parse("").text(), "\n");
        assert_eq!(section(Page::Picture), "picture");
        assert_eq!(section(Page::Untested), "untested");
    }

    #[test]
    fn set_inserts_a_new_key_after_the_last_entry_of_its_section() {
        let mut file = File::parse("[picture]\na = 1\n; trailing note\n\n[untested]\nb = 2\n");
        file.set("c", "3", Page::Picture);
        assert_eq!(
            file.text(),
            "[picture]\na = 1\nc = 3\n; trailing note\n\n[untested]\nb = 2\n"
        );

        let mut empty = File::parse("[picture]\n[untested]\nb = 2\n");
        empty.set("c", "3", Page::Picture);
        assert_eq!(empty.text(), "[picture]\nc = 3\n[untested]\nb = 2\n");

        let mut last = File::parse("[picture]\na = 1\n\n[untested]\nb = 2\n; note\n");
        last.set("c", "3", Page::Untested);
        assert_eq!(
            last.text(),
            "[picture]\na = 1\n\n[untested]\nb = 2\nc = 3\n; note\n"
        );

        // A section header is matched without surrounding spaces.
        let mut spaced = File::parse("[picture]\n  [untested]  \n");
        spaced.set("c", "3", Page::Untested);
        assert_eq!(spaced.text(), "[picture]\n  [untested]  \nc = 3\n");
    }

    #[test]
    fn set_appends_a_missing_section_at_the_end() {
        let mut file = File::parse("[picture]\na = 1\n");
        file.set("x", "1", Page::Untested);
        assert_eq!(file.text(), "[picture]\na = 1\n\n[untested]\nx = 1\n");

        let mut blank = File::parse("");
        blank.set("x", "1", Page::Picture);
        assert_eq!(blank.text(), "\n[picture]\nx = 1\n");

        // A section name inside a comment or another header is not the section.
        let mut commented = File::parse("; [untested]\n[other]\ny = 2\n");
        commented.set("x", "1", Page::Untested);
        assert_eq!(
            commented.text(),
            "; [untested]\n[other]\ny = 2\n\n[untested]\nx = 1\n"
        );
    }

    #[test]
    fn set_replaces_the_last_of_duplicate_keys_and_keeps_its_comment() {
        let mut file = File::parse("a = 1\na = 2 # second  \n");
        file.set("a", "3", Page::Picture);
        assert_eq!(file.text(), "a = 1\na = 3 # second\n");
        let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
        assert_eq!(entries, [("a", "1"), ("a", "3")]);

        let mut bare = File::parse("a = 1 ; note\n");
        bare.set("a", "2", Page::Picture);
        assert_eq!(bare.text(), "a = 2 ; note\n");
    }

    #[test]
    fn values_names_a_range_only_for_five_or_more_consecutive_numbers() {
        static RANGE: &[Choice] = &[
            Choice {
                text: "10",
                value: 10.0,
            },
            Choice {
                text: "11",
                value: 11.0,
            },
            Choice {
                text: "12",
                value: 12.0,
            },
            Choice {
                text: "13",
                value: 13.0,
            },
            Choice {
                text: "14",
                value: 14.0,
            },
        ];
        static FOUR: &[Choice] = &[
            Choice {
                text: "1",
                value: 1.0,
            },
            Choice {
                text: "2",
                value: 2.0,
            },
            Choice {
                text: "3",
                value: 3.0,
            },
            Choice {
                text: "4",
                value: 4.0,
            },
        ];
        static GAP: &[Choice] = &[
            Choice {
                text: "1",
                value: 1.0,
            },
            Choice {
                text: "2",
                value: 2.0,
            },
            Choice {
                text: "3",
                value: 3.0,
            },
            Choice {
                text: "5",
                value: 5.0,
            },
            Choice {
                text: "6",
                value: 6.0,
            },
        ];
        static REVERSED: &[Choice] = &[
            Choice {
                text: "5",
                value: 5.0,
            },
            Choice {
                text: "4",
                value: 4.0,
            },
            Choice {
                text: "3",
                value: 3.0,
            },
            Choice {
                text: "2",
                value: 2.0,
            },
            Choice {
                text: "1",
                value: 1.0,
            },
        ];
        static MIXED: &[Choice] = &[
            Choice {
                text: "a",
                value: 0.0,
            },
            Choice {
                text: "1",
                value: 1.0,
            },
            Choice {
                text: "2",
                value: 2.0,
            },
            Choice {
                text: "3",
                value: 3.0,
            },
            Choice {
                text: "4",
                value: 4.0,
            },
        ];
        static WRONG_NUMBER: &[Choice] = &[
            Choice {
                text: "1",
                value: 1.0,
            },
            Choice {
                text: "2",
                value: 2.0,
            },
            Choice {
                text: "3",
                value: 3.0,
            },
            Choice {
                text: "4",
                value: 4.0,
            },
            Choice {
                text: "5",
                value: 6.0,
            },
        ];
        static FRACTIONAL: &[Choice] = &[
            Choice {
                text: "1",
                value: 1.5,
            },
            Choice {
                text: "2",
                value: 2.5,
            },
            Choice {
                text: "3",
                value: 3.5,
            },
            Choice {
                text: "4",
                value: 4.5,
            },
            Choice {
                text: "5",
                value: 5.5,
            },
        ];
        assert_eq!(values(&setting(RANGE)), "default, 10 to 14");
        assert_eq!(values(&setting(FOUR)), "default, 1, 2, 3, 4");
        assert_eq!(values(&setting(GAP)), "default, 1, 2, 3, 5, 6");
        assert_eq!(values(&setting(REVERSED)), "default, 5, 4, 3, 2, 1");
        assert_eq!(values(&setting(MIXED)), "default, a, 1, 2, 3, 4");
        assert_eq!(values(&setting(WRONG_NUMBER)), "default, 1, 2, 3, 4, 5");
        assert_eq!(values(&setting(FRACTIONAL)), "default, 1, 2, 3, 4, 5");
        assert_eq!(values(&setting(&[])), "default");
    }

    #[test]
    fn when_strings_and_the_localised_menu_forms() {
        assert_eq!(when(When::Now), "Takes effect at once.");
        assert_eq!(
            when(When::Reset),
            "Takes effect at once: the title makes its renderer's resources again."
        );
        assert_eq!(
            when(When::Start("why")),
            "Takes effect at the next start (why)."
        );

        assert_eq!(
            when_localized(When::Now),
            vx_core::i18n::text("menu.effect.now")
        );
        assert_eq!(
            when_localized(When::Reset),
            vx_core::i18n::text("menu.effect.reset")
        );
        let resolution = "the title makes its window and back buffers at this size once, at start";
        assert_eq!(
            localize_start_reason(resolution),
            vx_core::i18n::text("setting.start_reason.resolution")
        );
        assert_eq!(
            localize_start_reason("no hook of the condition of the settings manager's update"),
            vx_core::i18n::text("setting.start_reason.no_update_hook")
        );
        assert_eq!(
            localize_start_reason(
                "neither DLSS nor FSR is there, or no hook of the title's frame reset"
            ),
            vx_core::i18n::text("setting.start_reason.no_upscaler_or_reset")
        );
        assert_eq!(
            localize_start_reason("some other reason"),
            "some other reason"
        );
        assert_eq!(
            when_localized(When::Start("some other reason")),
            vx_core::i18n::format("menu.effect.start", &[&"some other reason"])
        );
        assert_eq!(
            when_localized(When::Start(resolution)),
            vx_core::i18n::format("menu.effect.start", &[&localize_start_reason(resolution)])
        );
    }

    #[test]
    fn the_default_file_parses_cleanly_and_round_trips() {
        let text = default_text();
        let file = File::parse(&text);
        assert_eq!(file.strays().count(), 0);
        assert_eq!(file.text(), text);

        let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
        let mut expected: Vec<&str> = SETTINGS
            .iter()
            .filter(|s| s.page == Page::Picture)
            .map(|s| s.key)
            .collect();
        expected.extend(
            SETTINGS
                .iter()
                .filter(|s| s.page == Page::Untested)
                .map(|s| s.key),
        );
        expected.extend(super::super::LAYER_KEYS.iter().copied());
        let keys: Vec<&str> = entries.iter().map(|&(k, _)| k).collect();
        assert_eq!(keys, expected);
        assert!(entries.iter().all(|&(_, v)| v == "default"));
        assert!(
            text.contains("[picture]\n")
                && text.contains("\n[untested]\n")
                && text.contains("\n[layer]\n")
        );
    }
}
