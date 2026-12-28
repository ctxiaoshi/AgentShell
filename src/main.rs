#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod ai;
mod commands;
mod completion;
mod dialogs;
mod editor;
mod files;
mod host;
mod icons;
mod markdown;
mod panels;
mod prompt;
mod remote;
mod settings;
mod terminal;
use settings::{Page, Settings};
mod vault;
use ai::Route;
use eframe::egui::*;
use files::{Change, Document, Job, Listing};
use remote::{Connection, Event as Message, Request, Stats};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use terminal::{Action, Terminal};
use tokio::sync::oneshot;
use vault::{Host, Model, Vault};
use zeroize::Zeroize;

const ACCENT: Color32 = Color32::from_rgb(139, 181, 244);
const INK: Color32 = Color32::from_rgb(224, 226, 230);
const BG: Color32 = Color32::from_rgb(25, 26, 29);
const PANEL: Color32 = Color32::from_rgb(32, 34, 38);
const BORDER: Color32 = Color32::from_rgb(54, 57, 63);
const MUTED: Color32 = Color32::from_rgb(159, 165, 176);
const WARN: Color32 = Color32::from_rgb(236, 177, 116);
const SELECTED: Color32 = Color32::from_rgb(46, 59, 78);
fn theme(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let face = "JetBrains Mono";
    fonts.font_data.insert(
        face.into(),
        FontData::from_static(include_bytes!("../assets/fonts/JetBrainsMono-Latin.ttf")).into(),
    );
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, face.into());
    for (key, paths) in [
        (
            "cjk",
            &[
                "C:/Windows/Fonts/msyh.ttc",
                "C:/Windows/Fonts/simhei.ttf",
                "/System/Library/Fonts/PingFang.ttc",
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            ][..],
        ),
        ("icons", &["C:/Windows/Fonts/segmdl2.ttf"][..]),
    ] {
        if let Some(data) = paths.iter().find_map(|path| std::fs::read(path).ok()) {
            fonts
                .font_data
                .insert(key.into(), FontData::from_owned(data).into());
            for names in fonts.families.values_mut() {
                names.push(key.into());
            }
        }
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(Theme::Dark);
    ctx.set_visuals(Visuals::dark());
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = vec2(8., 8.);
        s.spacing.button_padding = vec2(11., 7.);
        s.spacing.interact_size.y = 28.;
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(14.));
        s.text_styles
            .insert(TextStyle::Button, FontId::proportional(14.));
        s.text_styles
            .insert(TextStyle::Monospace, FontId::monospace(14.));
        s.visuals.weak_text_color = Some(MUTED);
        s.visuals.override_text_color = Some(INK);
        s.visuals.panel_fill = PANEL;
        s.visuals.window_fill = PANEL;
        s.visuals.extreme_bg_color = BG;
        s.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1., BORDER);
        for state in [
            &mut s.visuals.widgets.inactive,
            &mut s.visuals.widgets.hovered,
            &mut s.visuals.widgets.active,
        ] {
            state.corner_radius = CornerRadius::same(4);
        }
        s.visuals.widgets.inactive.weak_bg_fill = BORDER;
        s.visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(62, 66, 74);
        s.visuals.selection.bg_fill = SELECTED;
        s.visuals.selection.stroke = Stroke::new(1., ACCENT);
    });
}

trait PasteTarget {
    fn paste_on_right_click(self) -> Self;
}
impl PasteTarget for Response {
    fn paste_on_right_click(self) -> Self {
        if self.secondary_clicked() {
            self.request_focus();
            self.ctx.send_viewport_cmd(ViewportCommand::RequestPaste);
        }
        self
    }
}
enum Dialog {
    Host(Box<host::Form>),
    Settings(Box<Settings>),
    Delete(usize),
    Trust(String, oneshot::Sender<bool>),
    Document(Document),
    Folder(String),
    Switch(usize),
}
#[derive(Default)]
struct Session {
    conn: Option<Connection>,
    host: Option<usize>,
    ready: bool,
    term: Terminal,
    stats: Option<Stats>,
    files: Option<Listing>,
    picker: Option<Listing>,
    path: String,
    editing_path: bool,
    address: completion::Completer,
    usage: Option<remote::Usage>,
    measuring: bool,
    waiting: std::collections::VecDeque<Dialog>,
    question: String,
    working: bool,
}
struct App {
    store: PathBuf,
    vault: Option<Vault>,
    password: String,
    unlock_failed: bool,
    sess: Session,
    dialog: Option<Dialog>,
    notice: String,
    search_active: bool,
    last: Instant,
    draft: Host,
    auth: usize,
    filter: String,
    hide_files: bool,
    hide_hosts: bool,
}
impl App {
    fn new(store: PathBuf) -> Self {
        let (vault, notice) = match Vault::load(&store, None) {
            Ok(v) => (v, String::new()),
            Err(e) => (None, format!("{e:#}")),
        };
        Self {
            store,
            vault,
            password: String::new(),
            unlock_failed: !notice.is_empty(),
            sess: Session::default(),
            dialog: None,
            notice,
            search_active: false,
            last: Instant::now(),
            draft: {
                let mut h = Host::default();
                h.port = 22;
                h
            },
            auth: 0,
            filter: String::new(),
            hide_files: true,
            hide_hosts: false,
        }
    }
    fn lock(&mut self, ctx: &Context) {
        if !self.vault.as_ref().is_some_and(Vault::protected) {
            return;
        }
        self.vault = None;
        self.password.zeroize();
        self.unlock_failed = false;
        self.notice.clear();
        ctx.memory_mut(|m| m.data.clear());
        ctx.request_repaint();
    }
    fn connect(&mut self, id: usize) {
        let h = self.vault.as_ref().unwrap().config.hosts[id].clone();
        let term = if self.sess.host == Some(id) {
            std::mem::take(&mut self.sess.term)
        } else {
            Terminal::default()
        };
        self.sess = Session {
            host: Some(id),
            term,
            conn: Some(Connection::new(h)),
            ..Default::default()
        };
        self.notice.clear();
        self.dialog = None;
    }
    fn disconnected(&mut self) {
        let mut term = std::mem::take(&mut self.sess.term);
        term.disconnected();
        self.sess = Session {
            term,
            host: self.sess.host,
            ..Default::default()
        };
    }
    fn request(&self, req: Request) {
        if let Some(c) = &self.sess.conn {
            let _ = c.send.send(req);
        }
    }
    fn job(&mut self, job: Job) {
        if self.sess.working {
            self.notice = "请等待当前文件操作完成".into();
            return;
        }
        if !self.sess.ready {
            return;
        }
        self.sess.working = true;
        self.request(Request::Files(job));
    }
    fn refresh(&mut self) {
        let p = self
            .sess
            .files
            .as_ref()
            .map_or(".", |l| l.path.as_str())
            .to_string();
        self.job(Job::List(p, false));
    }
    fn pump(&mut self) {
        for _ in 0..128 {
            let Some(c) = &mut self.sess.conn else { break };
            let Ok(msg) = c.events.try_recv() else { break };
            match msg {
                Message::Trust(fp, reply) => self.sess.waiting.push_back(Dialog::Trust(fp, reply)),
                Message::Ready => {
                    self.sess.ready = true;
                    let (r, c) = self.sess.term.dimensions();
                    self.request(Request::Resize(c, r));
                    if !self.hide_files {
                        self.refresh()
                    }
                }
                Message::Commands(names) => self.sess.term.commands = names,
                Message::Project(id, info) => self.sess.term.decoration.receive(id, info),
                Message::Output(b) => self.sess.term.output(&b),
                Message::Stats(v) => self.sess.stats = Some(v),
                Message::Candidates(dir, terminal, entries) => {
                    let menu = if terminal {
                        &mut self.sess.term.paths
                    } else {
                        &mut self.sess.address
                    };
                    menu.receive(dir, entries);
                }
                Message::Usage(path, usage) => {
                    if self.sess.files.as_ref().is_some_and(|l| l.path == path) {
                        self.sess.usage = usage;
                        self.sess.measuring = false;
                    }
                }
                Message::End(msg) => {
                    self.notice = msg;
                    self.disconnected();
                    if !matches!(
                        self.dialog,
                        Some(Dialog::Document(_) | Dialog::Settings(..) | Dialog::Host(..))
                    ) {
                        self.dialog = None
                    }
                }
                Message::Error(msg) => {
                    self.sess.working = false;
                    self.notice = msg;
                }
                Message::Answer(a) => {
                    if self.sess.term.busy {
                        self.sess.term.answer(&self.sess.question, &a)
                    }
                }
                Message::Proposal(cmd, auto, reply) => {
                    if self.sess.term.busy {
                        self.sess.term.propose(
                            &std::mem::take(&mut self.sess.question),
                            cmd,
                            auto,
                            reply,
                        );
                    }
                }
                Message::Files(event) => {
                    self.sess.working = false;
                    match event {
                        Change::Listed(l, true) => self.sess.picker = Some(l),
                        Change::Listed(l, false) => {
                            self.sess.path = l.path.clone();
                            self.sess.address.reset();
                            self.sess.usage = None;
                            self.sess.measuring = true;
                            self.request(Request::Usage(l.path.clone()));
                            self.sess.files = Some(l)
                        }
                        Change::Opened(doc) => {
                            self.notice.clear();
                            self.sess.waiting.push_back(Dialog::Document(doc));
                        }
                        Change::Saved => {
                            if matches!(self.dialog, Some(Dialog::Document(_))) {
                                self.dialog = None;
                            }
                            self.sess.term.focus = true;
                            self.notice = "已保存".into();
                            self.refresh();
                        }
                        Change::Done(s) => {
                            self.notice = s;
                            self.refresh();
                        }
                    }
                }
            }
        }
    }
    fn action(&mut self, act: Action) {
        match act {
            Action::Pick => {
                if let Some(l) = &self.sess.files {
                    self.sess.picker = Some(Listing {
                        path: l.path.clone(),
                        entries: l.entries.clone(),
                    });
                } else {
                    self.job(Job::List(".".into(), true));
                }
            }
            Action::Submit(Route::Shell) => {
                if let Some(c) = &self.sess.conn {
                    self.sess.term.execute(&c.send);
                }
            }
            Action::Submit(Route::Ask) => {
                let m = &self.vault.as_ref().unwrap().config.model;
                if ai::endpoint(m).is_err() {
                    self.settings(Page::Model);
                    self.notice = "请先设置模型地址和名称".into();
                    return;
                }
                let Some(conn) = self.sess.conn.as_ref() else {
                    return;
                };
                let t = &mut self.sess.term;
                if t.busy || !self.sess.ready {
                    return;
                }
                let request = Request::Ask {
                    model: m.clone(),
                    question: t.line.clone(),
                    history: t.context(usize::MAX),
                    paths: t.refs.clone(),
                };
                if conn.send.send(request).is_err() {
                    self.notice = "连接已关闭，提问未发送".into();
                    return;
                }
                self.sess.question = t.line.clone();
                t.busy = true;
                t.reset_line();
            }
        }
    }
    fn settings(&mut self, page: Page) {
        let cfg = &self.vault.as_ref().unwrap().config;
        self.notice.clear();
        self.dialog = Some(Dialog::Settings(Box::new(Settings::new(page, cfg))));
    }
}
impl eframe::App for App {
    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        if let Some(v) = &self.vault {
            let mins = v.config.idle_minutes;
            if mins > 0 && self.last.elapsed() >= Duration::from_secs(mins as u64 * 60) {
                self.lock(ctx);
                return;
            }
            if ctx.input(|i| {
                i.focused
                    && i.events.iter().any(|e| {
                        matches!(
                            e,
                            Event::Key { .. }
                                | Event::Text(_)
                                | Event::PointerButton { .. }
                                | Event::PointerMoved(_)
                                | Event::MouseWheel { .. }
                                | Event::Paste(_)
                        )
                    })
            }) {
                self.last = Instant::now()
            }
            if mins > 0 {
                ctx.request_repaint_after(Duration::from_secs(1));
            }
        }
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.pump();
        if self.dialog.is_none() {
            self.dialog = self.sess.waiting.pop_front();
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::L)) {
            self.lock(ui.ctx());
        }
        if self.vault.is_none() {
            if self.sess.conn.is_some() {
                ui.ctx().request_repaint_after(Duration::from_millis(150))
            }
            self.unlock_ui(ui);
            return;
        }
        if self.sess.conn.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(32))
        }
        let cfg = &self.vault.as_ref().unwrap().config;
        self.sess.term.size = cfg.terminal_size() as f32;
        self.sess.term.options = cfg.prompt;
        self.panels(ui);
        if self.vault.is_some() {
            self.modal(ui.ctx());
        }
    }
}
fn main() -> eframe::Result {
    let rt = tokio::runtime::Runtime::new().expect("无法启动异步运行时");
    let _enter = rt.enter();
    let store = dirs::config_local_dir()
        .expect("找不到配置目录")
        .join("AgentShell")
        .join("vault.json");
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_icon(icons::app_icon())
            .with_drag_and_drop(true)
            .with_inner_size([1320., 820.])
            .with_min_inner_size([990., 660.]),
        ..Default::default()
    };
    eframe::run_native(
        "AgentShell",
        options,
        Box::new(move |cc| {
            // eframe keeps the root window hidden until the first frame is painted.
            #[cfg(windows)]
            if let Some(window) = cc.winit_window() {
                use winit::platform::windows::{Color, WindowExtWindows};
                window.set_theme(Some(winit::window::Theme::Dark));
                window.set_title_background_color(Some(Color::from_rgb(
                    PANEL.r(),
                    PANEL.g(),
                    PANEL.b(),
                )));
                window.set_title_text_color(Color::from_rgb(INK.r(), INK.g(), INK.b()));
            }
            theme(&cc.egui_ctx);
            Ok(Box::new(App::new(store)))
        }),
    )
}

#[cfg(test)]
mod loopback;
