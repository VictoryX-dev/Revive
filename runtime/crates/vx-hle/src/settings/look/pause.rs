//! Controller entry over pause or map. The home list uses exactly the same
//! filtered tabs and current selection as the settings pages.
use super::*;
use vx_gpu::overlay;

pub(in crate::settings) fn entry(visible: bool) {
    overlay::pause_entry(visible.then(|| {
        let ps = crate::modules::gameinput::playstation_connected();
        Arc::new(move |w, h| card(w, h, &[], 0, ps)) as overlay::Painter
    }));
}

fn pages(s: &State) -> (Vec<&'static str>, usize) {
    if menu::classic(s) {
        (menu::page_names().to_vec(), s.menu.page)
    } else {
        (
            tabs(s).iter().map(|tab| t(tab.name)).collect(),
            s.menu.look.tab,
        )
    }
}

pub(in crate::settings) fn select(s: &mut State, act: u32) -> bool {
    let (names, at) = pages(s);
    let n = names.len();
    if n == 0 {
        return false;
    }
    let at = at.min(n - 1);
    let pick = if act & (UP | LEFT | PREV_PAGE) != 0 {
        (at + n - 1) % n
    } else if act & (DOWN | RIGHT | NEXT_PAGE) != 0 {
        (at + 1) % n
    } else {
        at
    };
    if menu::classic(s) {
        s.menu.page = pick;
    } else {
        s.menu.look.tab = pick;
    }
    act & CONFIRM != 0
}

pub(in crate::settings) fn show(s: &State) {
    let (names, at) = pages(s);
    let ps = crate::modules::gameinput::playstation_connected();
    overlay::show_painted(Arc::new(move |w, h| card(w, h, &names, at, ps)));
}

// Empty list is the entry button, a populated list the category selector.
// The overlay caches the pixels between input or output-size changes.
fn card(w: u32, h: u32, items: &[&str], at: usize, ps: bool) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    let button = items.is_empty();
    let (width, height) = if button {
        (276.0, 60.0)
    } else {
        (432.0, 125.0 + 43.0 * items.len() as f32)
    };
    let u = (h as f32 / 950.0)
        .min(w as f32 * 0.9 / width)
        .min(h as f32 * 0.9 / height);
    if u <= 0.0 {
        return None;
    }
    let (cw, ch) = ((width * u).ceil() as u32, (height * u).ceil() as u32);
    let mut c = Canvas::new(cw, ch, vx_core::i18n::language().starts_with("zh"))?;
    let font = |px: f32| (SEMI_FACE, (px * u).round().max(8.0) as u32, 600);
    let shadow = 5.0 * u;
    c.glass_ground(
        (shadow, shadow, (width - 5.0) * u, (height - 5.0) * u),
        10.0 * u,
        u,
        0.94,
        shadow,
    );
    let mid = if button { 30.0 * u } else { 39.0 * u };
    c.emblem(21.0 * u, mid, 21.0 * u);
    c.text(
        62.0 * u,
        mid,
        if button { "ReVIve" } else { t("menu.title") },
        font(19.0),
        white(),
    );
    if button {
        for (x, label) in [
            (154.0, if ps { "L3" } else { "LS" }),
            (218.0, if ps { "R3" } else { "RS" }),
        ] {
            c.rounded(
                (x * u, mid - 13.0 * u, (x + 36.0) * u, mid + 13.0 * u),
                6.0 * u,
                white(),
                1.0,
            );
            let f = font(15.0);
            let tw = c.width(label, f);
            c.text((x + 18.0) * u - tw / 2.0, mid, label, f, INK);
        }
        c.text(198.0 * u, mid, "+", font(16.0), soft());
    } else {
        let right = (width - 26.0) * u;
        c.text_right(
            right,
            mid,
            &format!("{} / {}", at + 1, items.len()),
            font(14.0),
            soft(),
        );
        for (i, label) in items.iter().enumerate() {
            let y = (88.0 + 43.0 * i as f32) * u;
            let active = at == i;
            if active {
                c.rounded(
                    (17.0 * u, y - 20.0 * u, right + 9.0 * u, y + 20.0 * u),
                    6.0 * u,
                    pill(),
                    1.0,
                );
                c.rounded(
                    (17.0 * u, y - 12.0 * u, 21.0 * u, y + 12.0 * u),
                    2.0 * u,
                    accent(),
                    1.0,
                );
            }
            let f = font(17.0);
            let text = c.fitted(label, f, right - 70.0 * u);
            c.text(34.0 * u, y, &text, f, if active { white() } else { soft() });
            c.text_right(
                right - 6.0 * u,
                y,
                "›",
                font(23.0),
                if active { white() } else { dim_text() },
            );
        }
        let (select, back) = if ps { ("×", "○") } else { ("A", "B") };
        let help = format!(
            "{select}   {}          {back}   {}",
            t("look.foot.select"),
            t("look.foot.back")
        );
        let help = c.fitted(&help, font(14.0), right - 34.0 * u);
        c.text_right(right, (height - 31.0) * u, &help, font(14.0), white());
    }
    Some((cw, ch, c.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pause_entry_and_categories_fit_the_output() {
        for (w, h) in [(1280, 720), (2560, 1440), (3840, 2160)] {
            for rows in [
                &[][..],
                &["Display", "Controls", "Frames", "HUD and stats"][..],
            ] {
                let (pw, ph, pixels) = card(w, h, rows, 1, true).unwrap();
                assert!(pw <= w && ph <= h);
                assert_eq!(pixels.len(), (pw * ph) as usize);
                assert!(pixels.iter().any(|pixel| pixel[3] != 0));
            }
        }
    }
}
