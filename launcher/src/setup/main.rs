//! VictoryX Setup: `VictoryX-...-Setup.exe` installs the package it carries (package.ps1
//! appends the release zip) for this Windows user, with a desktop and a Start menu shortcut
//! and an entry in Windows' Apps list; installed as `uninstall.exe --uninstall`, the same
//! program removes it again. The window is the launcher's look (theme.rs).
//!
//! Not in the window: `--quiet` installs (or with `--uninstall`, removes) without one;
//! `--dir <folder>`, `--shortcuts-dir <folder>`, `--key <name>` and `--purge` go with it, and
//! `--screenshot <png> --page install|working|done|uninstall|removed` saves a picture of a page.
#![cfg_attr(not(test), windows_subsystem = "windows")]

#[path = "../mark.rs"]
mod mark;
#[path = "../shot.rs"]
#[allow(dead_code)]
mod shot;
#[path = "../theme.rs"]
#[allow(dead_code)]
mod theme;

mod install;
mod payload;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, RichText};

use install::{Progress, Target};
use payload::Payload;
use theme::{BRAND, FAINT, GREEN, MUTED, RED, WHITE};

#[derive(Default)]
struct Args {
    uninstall: bool,
    /// Started by the launcher's Update: wait for it to close, update, start it again.
    update: bool,
    quiet: bool,
    purge: bool,
    dir: Option<PathBuf>,
    shortcuts_dir: Option<PathBuf>,
    key: Option<String>,
    screenshot: Option<PathBuf>,
    page: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |what: &str| it.next().ok_or(format!("{arg} needs {what}"));
        match arg.as_str() {
            "--uninstall" => a.uninstall = true,
            "--update" => a.update = true,
            "--quiet" => a.quiet = true,
            "--purge" => a.purge = true,
            "--dir" => a.dir = Some(PathBuf::from(value("a folder")?)),
            "--shortcuts-dir" => a.shortcuts_dir = Some(PathBuf::from(value("a folder")?)),
            "--key" => a.key = Some(value("a name")?),
            "--screenshot" => a.screenshot = Some(PathBuf::from(value("a .png path")?)),
            "--page" => a.page = Some(value("a page")?),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(a)
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            message_box(&e);
            return ExitCode::from(2);
        }
    };
    let key = args.key.clone().unwrap_or_else(|| "VictoryX".into());
    let me = std::env::current_exe().ok();
    let payload = me.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(payload::find).map(Arc::new);
    // Removing: the folder the uninstaller is in, unless named.
    let dir = match (&args.dir, args.uninstall) {
        (Some(d), _) => d.clone(),
        (None, true) => me.as_ref().and_then(|p| p.parent()).map(PathBuf::from).unwrap_or_default(),
        (None, false) => install::default_dir(&key),
    };
    let mut target = Target::new(dir);
    target.shortcuts_dir = args.shortcuts_dir.clone();
    target.key = key;
    if args.update {
        target.keep_existing_shortcuts();
    }

    if args.quiet {
        let result = if args.uninstall {
            install::uninstall(&target, args.purge).map(|busy| install::remove_self_later(&target.dir, &busy))
        } else if let Some(p) = &payload {
            install::install(p, &target, &Mutex::new(Progress::default()))
        } else {
            Err(anyhow::anyhow!("this installer carries no package"))
        };
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("victoryx-setup: {e:#}");
                ExitCode::FAILURE
            }
        };
    }

    let page = if args.uninstall {
        Page::Uninstall { purge: args.purge, error: None }
    } else if payload.is_some() {
        Page::Install { error: None }
    } else {
        Page::NoPayload
    };
    let mut app = SetupApp::new(payload, target, page);
    app.update = args.update && !args.uninstall;
    if let Some(p) = args.page.as_deref() {
        app.page = match p {
            "working" => Page::Working {
                progress: Arc::new(Mutex::new(Progress { done: 41, total: 96, current: "shader-replace/heap-2097152/a1b2.dxil".into() })),
                result: Arc::new(Mutex::new(None)),
                removing: false,
            },
            "done" => Page::Done,
            "uninstall" => Page::Uninstall { purge: false, error: None },
            "removed" => Page::Removed,
            _ => Page::Install { error: None },
        };
    }
    app.shot = args.screenshot.map(|p| (p, 0, Arc::default()));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(if args.uninstall { "Remove VictoryX" } else { "VictoryX Setup" })
            .with_icon(Arc::new(theme::window_icon(64)))
            .with_inner_size([640.0, 440.0])
            .with_resizable(false)
            .with_maximize_button(false),
        ..Default::default()
    };
    let run = eframe::run_native(
        "VictoryX Setup",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    );
    match run {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            message_box(&format!("VictoryX Setup could not open its window: {e}"));
            ExitCode::FAILURE
        }
    }
}

/// A plain Windows message (no window of ours to show it in).
fn message_box(text: &str) {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        use windows::core::PCWSTR;
        let t: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let c: Vec<u16> = "VictoryX Setup".encode_utf16().chain([0]).collect();
        // SAFETY: terminated strings that outlive the call.
        unsafe { MessageBoxW(None, PCWSTR(t.as_ptr()), PCWSTR(c.as_ptr()), MB_OK | MB_ICONERROR) };
    }
    #[cfg(not(windows))]
    eprintln!("{text}");
}

/// How an install or removal ended, filled in by its thread: Ok holds the files still in use.
type Outcome = Arc<Mutex<Option<Result<Vec<PathBuf>, String>>>>;

enum Page {
    Install {
        error: Option<String>,
    },
    Working {
        progress: Arc<Mutex<Progress>>,
        result: Outcome,
        removing: bool,
    },
    Done,
    Uninstall {
        purge: bool,
        error: Option<String>,
    },
    Removed,
    NoPayload,
}

struct SetupApp {
    payload: Option<Arc<Payload>>,
    target: Target,
    /// The folder as typed or picked (the install goes to [`install::install_dir`] of it).
    picked: String,
    version: String,
    page: Page,
    /// `--screenshot`: the picture, the frames drawn, whether it was saved.
    shot: Option<(PathBuf, u32, Arc<std::sync::atomic::AtomicBool>)>,
    /// `--update`: install at once into the launcher's folder (once it has closed), then start
    /// it again and close.
    update: bool,
    update_started: bool,
}

impl SetupApp {
    fn new(payload: Option<Arc<Payload>>, target: Target, page: Page) -> Self {
        let version = payload
            .as_ref()
            .and_then(|p| payload::entries(p.zip()).ok())
            .map(|(top, _)| install::version_of(&top))
            .unwrap_or_default();
        SetupApp {
            picked: target.dir.display().to_string(),
            payload,
            target,
            version,
            page,
            shot: None,
            update: false,
            update_started: false,
        }
    }

    fn start_install(&mut self, ctx: &egui::Context) {
        let Some(payload) = self.payload.clone() else { return };
        // An update goes into the launcher's own folder as it is.
        if !self.update {
            self.target.dir = install::install_dir(&PathBuf::from(self.picked.trim()));
        }
        let (progress, result) = (Arc::new(Mutex::new(Progress::default())), Arc::new(Mutex::new(None)));
        let (p, r, t, ctx2, update) = (progress.clone(), result.clone(), self.target.clone(), ctx.clone(), self.update);
        std::thread::spawn(move || {
            if update {
                install::wait_until_closed(&t.dir, std::time::Duration::from_secs(60));
            }
            let out = install::install(&payload, &t, &p).map(|()| Vec::new()).map_err(|e| format!("{e:#}"));
            *r.lock().unwrap_or_else(|e| e.into_inner()) = Some(out);
            ctx2.request_repaint();
        });
        self.page = Page::Working { progress, result, removing: false };
    }

    fn start_uninstall(&mut self, purge: bool, ctx: &egui::Context) {
        let (progress, result) = (Arc::new(Mutex::new(Progress::default())), Arc::new(Mutex::new(None)));
        let (r, t, ctx2) = (result.clone(), self.target.clone(), ctx.clone());
        std::thread::spawn(move || {
            let out = install::uninstall(&t, purge).map_err(|e| format!("{e:#}"));
            *r.lock().unwrap_or_else(|e| e.into_inner()) = Some(out);
            ctx2.request_repaint();
        });
        self.page = Page::Working { progress, result, removing: true };
    }

    /// `--screenshot`: a few frames for the layout to settle, the picture, then close.
    fn take_shot(&mut self, ctx: &egui::Context) {
        let Some((path, frames, saved)) = &mut self.shot else { return };
        *frames += 1;
        ctx.request_repaint();
        if *frames == 20 {
            let (path, saved, wake) = (path.clone(), saved.clone(), ctx.clone());
            ctx.request_screenshot(move |img| {
                let rgba: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                let _ = shot::write_png(&path, img.size[0], img.size[1], &rgba);
                saved.store(true, std::sync::atomic::Ordering::SeqCst);
                wake.request_repaint();
            });
        }
        if saved.load(std::sync::atomic::Ordering::SeqCst) || *frames > 600 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn header(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(64.0, 32.0), egui::Sense::hover());
            theme::paint_mark(ui.painter(), rect);
            ui.add_space(6.0);
            theme::wordmark(ui, 34.0);
            ui.label(RichText::new("SETUP").font(theme::cond(34.0)).color(MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !self.version.is_empty() {
                    theme::pill(ui, &self.version, BRAND);
                }
            });
        });
        ui.add_space(10.0);
        let (line, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 2.0), egui::Sense::hover());
        ui.painter().rect_filled(line, 0.0, BRAND);
        ui.add_space(16.0);
    }

    fn install_page(&mut self, ui: &mut egui::Ui, error: Option<String>) {
        ui.label(RichText::new("INSTALL VICTORYX").font(theme::cond(26.0)).color(WHITE));
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "For this Windows user: no administrator rights needed. Your settings, saves and shader \
                 cache stay where they are.",
            )
            .color(MUTED),
        );
        ui.add_space(14.0);
        ui.label(RichText::new("INSTALL TO").font(theme::semi(12.0)).color(theme::LABEL));
        ui.horizontal(|ui| {
            let w = ui.available_width() - 110.0;
            ui.add(egui::TextEdit::singleline(&mut self.picked).desired_width(w).font(egui::FontId::proportional(14.0)));
            if ui.add(theme::button("Browse")).clicked()
                && let Some(d) = rfd::FileDialog::new().set_directory(&self.picked).pick_folder()
            {
                self.picked = install::install_dir(&d).display().to_string();
            }
        });
        let dir = install::install_dir(&PathBuf::from(self.picked.trim()));
        let update = install::installed_in(&dir);
        ui.add_space(2.0);
        ui.label(
            RichText::new(if update {
                format!("VictoryX is there already: it is updated in place ({}).", dir.display())
            } else {
                format!("Installs into {}", dir.display())
            })
            .small()
            .color(FAINT),
        );
        ui.add_space(12.0);
        ui.checkbox(&mut self.target.desktop, "Shortcut on the desktop");
        ui.checkbox(&mut self.target.start_menu, "Shortcut in the Start menu");
        if let Some(e) = &error {
            ui.add_space(8.0);
            ui.label(RichText::new(e).color(RED));
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Max), |ui| {
            let word = if update { "Update" } else { "Install" };
            if ui.add(theme::primary(word, 26.0).min_size(egui::vec2(180.0, 0.0))).clicked() {
                self.start_install(ui.ctx());
            }
        });
    }

    fn working_page(&mut self, ui: &mut egui::Ui, progress: &Mutex<Progress>, removing: bool) {
        let p = progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
        ui.label(
            RichText::new(if removing {
                "REMOVING VICTORYX…"
            } else if self.update {
                "UPDATING VICTORYX…"
            } else {
                "INSTALLING VICTORYX…"
            })
                .font(theme::cond(26.0))
                .color(WHITE),
        );
        ui.add_space(18.0);
        let fraction = if p.total == 0 { 0.0 } else { p.done as f32 / p.total as f32 };
        ui.add(
            egui::ProgressBar::new(fraction)
                .fill(BRAND)
                .corner_radius(0)
                .desired_height(20.0)
                .animate(p.total == 0),
        );
        ui.add_space(8.0);
        if p.total > 0 {
            ui.label(RichText::new(format!("{} of {} files", p.done.min(p.total), p.total)).color(MUTED));
            ui.add(egui::Label::new(RichText::new(&p.current).small().monospace().color(FAINT)).truncate());
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }

    fn done_page(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("✔  VICTORYX IS INSTALLED").font(theme::cond(26.0)).color(GREEN));
        ui.add_space(8.0);
        ui.label(RichText::new(format!("In {}", self.target.dir.display())).color(MUTED));
        let mut made = Vec::new();
        if self.target.desktop {
            made.push("on the desktop");
        }
        if self.target.start_menu {
            made.push("in the Start menu");
        }
        if !made.is_empty() {
            ui.label(RichText::new(format!("Start it from the VictoryX shortcut {}.", made.join(" and "))).color(MUTED));
        }
        ui.label(
            RichText::new("To remove it: Windows Settings > Apps > Installed apps > VictoryX.").color(MUTED),
        );
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Max), |ui| {
            ui.horizontal(|ui| {
                if ui.add(theme::primary("Start VictoryX", 26.0)).clicked() {
                    let _ = install::start(&self.target.dir);
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
                ui.add_space(8.0);
                if ui.add(theme::button("Close").min_size(egui::vec2(100.0, 40.0))).clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
    }

    fn uninstall_page(&mut self, ui: &mut egui::Ui, mut purge: bool, error: Option<String>) {
        ui.label(RichText::new("REMOVE VICTORYX").font(theme::cond(26.0)).color(WHITE));
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!(
                "Removes VictoryX from {} and its shortcuts.",
                self.target.dir.display()
            ))
            .color(MUTED),
        );
        ui.add_space(14.0);
        let data = install::data_dir().map(|d| d.display().to_string()).unwrap_or_default();
        ui.checkbox(&mut purge, "Also delete my saves, settings and shader cache");
        ui.label(
            RichText::new(if purge {
                format!("{data} will be deleted: saves cannot be brought back.")
            } else {
                format!("They stay in {data} for a later install.")
            })
            .small()
            .color(if purge { RED } else { FAINT }),
        );
        if let Some(e) = &error {
            ui.add_space(8.0);
            ui.label(RichText::new(e).color(RED));
        }
        let mut go = false;
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Max), |ui| {
            ui.horizontal(|ui| {
                go = ui.add(theme::primary("Remove", 26.0).min_size(egui::vec2(160.0, 0.0))).clicked();
                ui.add_space(8.0);
                if ui.add(theme::button("Cancel").min_size(egui::vec2(100.0, 40.0))).clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
        if go {
            self.start_uninstall(purge, ui.ctx());
        } else {
            self.page = Page::Uninstall { purge, error };
        }
    }
}

impl eframe::App for SetupApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::same(26)))
            .show(ui, |ui| {
                self.header(ui);
                if self.update && !self.update_started {
                    self.update_started = true;
                    self.start_install(ui.ctx());
                }
                // A finished install or removal moves on.
                if let Page::Working { result, removing, .. } = &self.page {
                    let done = result.lock().unwrap_or_else(|e| e.into_inner()).take();
                    let removing = *removing;
                    match (done, removing) {
                        (Some(Ok(_)), false) if self.update => {
                            let _ = install::start(&self.target.dir);
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            self.page = Page::Done;
                        }
                        (Some(Ok(_)), false) => self.page = Page::Done,
                        (Some(Ok(busy)), true) => {
                            install::remove_self_later(&self.target.dir, &busy);
                            self.page = Page::Removed;
                        }
                        (Some(Err(e)), false) => self.page = Page::Install { error: Some(e) },
                        (Some(Err(e)), true) => self.page = Page::Uninstall { purge: false, error: Some(e) },
                        (None, _) => {}
                    }
                }
                match std::mem::replace(&mut self.page, Page::Done) {
                    Page::Install { error } => {
                        self.page = Page::Install { error: error.clone() };
                        self.install_page(ui, error);
                    }
                    Page::Working { progress, result, removing } => {
                        self.working_page(ui, &progress, removing);
                        self.page = Page::Working { progress, result, removing };
                    }
                    Page::Done => self.done_page(ui),
                    Page::Uninstall { purge, error } => self.uninstall_page(ui, purge, error),
                    Page::Removed => {
                        self.page = Page::Removed;
                        ui.label(RichText::new("✔  VICTORYX IS REMOVED").font(theme::cond(26.0)).color(GREEN));
                        ui.add_space(8.0);
                        ui.label(RichText::new("Its folder goes once this window is closed.").color(MUTED));
                        ui.with_layout(egui::Layout::bottom_up(egui::Align::Max), |ui| {
                            if ui.add(theme::button("Close").min_size(egui::vec2(100.0, 40.0))).clicked() {
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        });
                    }
                    Page::NoPayload => {
                        self.page = Page::NoPayload;
                        ui.label(RichText::new("NOTHING TO INSTALL").font(theme::cond(26.0)).color(Color32::from_rgb(246, 140, 60)));
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(
                                "This is the installer program without the VictoryX package it installs. \
                                 Download VictoryX-…-Setup.exe from the releases page.",
                            )
                            .color(MUTED),
                        );
                    }
                }
            });
        self.take_shot(ui.ctx());
    }
}
