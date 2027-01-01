#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod ai;
mod commands;
mod completion;
mod dialogs;
mod editor;
mod files;
mod host;
mod icons;
mod local;
mod local_stats;
mod markdown;
mod mcp;
mod notifications;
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
    CloseTab(u64),
}
#[derive(Default)]
struct Session {
    tab: u64,
    instance: usize,
    files_open: bool,
    open_requested: Option<Instant>,
    dialog: Option<Dialog>,
    notices: std::collections::VecDeque<(String, bool)>,
    transfer: Option<tokio::sync::watch::Receiver<files::Progress>>,
    conn: Option<Connection>,
    host: Option<usize>,
    local: Option<String>,
    ready: bool,
    term: Terminal,
    stats: Option<Stats>,
    files: Option<Listing>,
    picker: Option<panels::AttachmentPicker>,
    path: String,
    editing_path: bool,
    address: completion::Completer,
    usage: Option<remote::Usage>,
    measuring: bool,
    waiting: std::collections::VecDeque<Dialog>,
    working: bool,
}
impl Session {
    fn has_tab(&self) -> bool {
        self.host.is_some() || self.local.is_some()
    }
    fn title(&self, hosts: &[Host]) -> String {
        let name = self.host.map_or("本地终端", |i| hosts[i].name.as_str());
        if self.instance > 1 {
            format!("{name} #{}", self.instance)
        } else {
            name.into()
        }
    }
    fn reconnect(&mut self, host: Option<Host>) {
        if self.conn.is_some() {
            self.disconnected();
        }
        self.conn = Some(if let Some(h) = host {
            Connection::new(h)
        } else {
            self.local = Some("本地终端".into());
            Connection::local()
        });
        self.term.focus = true;
    }
    fn disconnected(&mut self) {
        self.term.disconnected();
        let dialog = match self.dialog.take() {
            Some(Dialog::Trust(..) | Dialog::Folder(_)) => None,
            other => other,
        };
        *self = Session {
            tab: self.tab,
            instance: self.instance,
            host: self.host,
            local: self.local.take(),
            term: std::mem::take(&mut self.term),
            files_open: self.files_open,
            notices: std::mem::take(&mut self.notices),
            dialog,
            ..Default::default()
        };
    }
    fn request(&self, req: Request) {
        if let Some(c) = &self.conn {
            let _ = c.send.send(req);
        }
    }
    fn job(&mut self, job: Job) {
        if self.working {
            self.warn("请等待当前文件操作完成");
            return;
        }
        if !self.ready {
            return;
        }
        self.working = true;
        self.request(Request::Files(job));
    }
    fn refresh(&mut self) {
        let p = self
            .files
            .as_ref()
            .map_or(".", |l| l.path.as_str())
            .to_string();
        self.job(Job::List(p, false));
    }
    fn set_files_open(&mut self, open: bool) {
        self.files_open = open;
        self.open_requested = open.then(Instant::now);
        self.try_open_directory();
    }
    fn try_open_directory(&mut self) {
        let Some(since) = self.open_requested else {
            return;
        };
        if !self.ready || self.working {
            return;
        }
        // Ready can arrive before the first prompt, or the user may have just
        // submitted cd. Never wait indefinitely for a nonstandard shell.
        if self.term.direct() && since.elapsed() < Duration::from_millis(750) {
            return;
        }
        self.open_requested = None;
        if let Some(dir) = self.term.directory() {
            self.job(Job::List(dir.to_owned(), false));
        } else {
            self.refresh();
        }
    }
    fn pump(&mut self) -> bool {
        for _ in 0..64 {
            let Some(c) = &mut self.conn else { break };
            let Ok(msg) = c.events.try_recv() else { break };
            match msg {
                Message::Trust(fp, reply) => self.waiting.push_back(Dialog::Trust(fp, reply)),
                Message::LocalShell(name) => self.local = Some(name),
                Message::Ready => {
                    self.ready = true;
                    let (r, c) = self.term.dimensions();
                    self.request(Request::Resize(c, r));
                    if self.files_open {
                        self.open_requested = Some(Instant::now());
                    }
                }
                Message::Commands(names) => self.term.commands = names,
                Message::Project(id, info) => self.term.decoration.receive(id, info),
                Message::Output(b) => {
                    self.term.output(&b);
                    if self.local.is_some()
                        && let Some(reply) = self.term.cursor_report()
                    {
                        self.request(Request::Data(reply));
                    }
                }
                Message::Stats(v) => self.stats = Some(v),
                Message::Candidates(dir, terminal, entries) => {
                    let menu = if terminal {
                        &mut self.term.paths
                    } else {
                        &mut self.address
                    };
                    menu.receive(dir, entries);
                }
                Message::Usage(path, usage) => {
                    if self.files.as_ref().is_some_and(|l| l.path == path) {
                        self.usage = usage;
                        self.measuring = false;
                    }
                }
                Message::McpTransfer(Ok(text)) => self.success(text),
                Message::McpTransfer(Err(text)) => self.warn(text),
                Message::Transfer(progress) => self.transfer = Some(progress),
                Message::Closed if self.term.user_exit => return true,
                Message::Closed => {
                    self.warn("连接已关闭");
                    self.disconnected();
                }
                Message::End(msg) => {
                    self.warn(msg);
                    self.disconnected();
                }
                Message::Error(msg) => {
                    self.working = false;
                    if self.picker.is_none() {
                        self.term.picking = false;
                    }
                    self.warn(msg);
                }
                Message::Delta(chunk) => {
                    if self.term.busy {
                        self.term.append_answer(&chunk);
                    }
                }
                Message::AgentError(reason) => {
                    if self.term.busy {
                        self.term.stop();
                        self.term.focus = true;
                        self.warn(format!("AI · {reason}"));
                    }
                }
                Message::Answer(a) => {
                    if self.term.busy {
                        self.term.answer(&a)
                    }
                }
                Message::Proposal(cmd, auto, reply) => {
                    if self.term.busy {
                        self.term.propose(cmd, auto, reply);
                    }
                }
                Message::Files(event) => {
                    self.working = false;
                    match event {
                        Change::Listed(l, true) => self.picker_loaded(l),
                        Change::Listed(l, false) => {
                            self.path = l.path.clone();
                            self.address.reset();
                            self.usage = None;
                            self.measuring = self.local.is_none();
                            if self.measuring {
                                self.request(Request::Usage(l.path.clone()));
                            }
                            self.files = Some(l)
                        }
                        Change::Opened(doc) => {
                            self.waiting.push_back(Dialog::Document(doc));
                        }
                        Change::Saved => {
                            if matches!(self.dialog, Some(Dialog::Document(_))) {
                                self.dialog = None;
                            }
                            self.term.focus = true;
                            self.success("已保存");
                            self.refresh();
                        }
                        Change::Partial(s) => {
                            self.warn(s);
                            self.refresh();
                        }
                        Change::Done(s) => {
                            self.success(s);
                            self.refresh();
                        }
                    }
                }
            }
        }
        if self
            .transfer
            .as_ref()
            .is_some_and(|rx| rx.has_changed().is_err())
        {
            self.transfer = None;
        }
        self.term.tick();
        self.try_open_directory();
        false
    }
}
struct App {
    toasts: notifications::Center,
    mcp: mcp::Bridge,
    store: PathBuf,
    vault: Option<Vault>,
    password: String,
    unlock_failed: bool,
    sess: Session,
    background: Vec<Session>,
    next_tab: u64,
    started: bool,
    local_stats: Option<tokio::sync::watch::Receiver<Option<Stats>>>,
    search_active: bool,
    last: Instant,
    draft: Host,
    auth: usize,
    filter: String,
    hide_hosts: bool,
}
impl App {
    fn new(store: PathBuf) -> Self {
        let (vault, notice) = match Vault::load(&store, None) {
            Ok(v) => (v, String::new()),
            Err(e) => (None, format!("{e:#}")),
        };
        Self {
            mcp: Default::default(),
            store,
            vault,
            password: String::new(),
            unlock_failed: !notice.is_empty(),
            toasts: notifications::Center::new(&notice),
            sess: Session::default(),
            background: vec![],
            next_tab: 0,
            started: false,
            local_stats: None,
            search_active: false,
            last: Instant::now(),
            draft: {
                let mut h = Host::default();
                h.port = 22;
                h
            },
            auth: 0,
            filter: String::new(),
            hide_hosts: false,
        }
    }
    fn lock(&mut self, ctx: &Context) {
        if !self.vault.as_ref().is_some_and(Vault::protected) {
            return;
        }
        self.vault = None;
        self.mcp = Default::default();
        self.password.zeroize();
        self.unlock_failed = false;
        self.toasts = Default::default();
        ctx.memory_mut(|m| m.data.clear());
        ctx.request_repaint();
    }
    fn sessions(&self) -> impl Iterator<Item = &Session> {
        std::iter::once(&self.sess).chain(&self.background)
    }
    fn session(&self, tab: u64) -> Option<&Session> {
        self.sessions().find(|s| s.tab == tab)
    }
    fn session_mut(&mut self, tab: u64) -> Option<&mut Session> {
        std::iter::once(&mut self.sess)
            .chain(&mut self.background)
            .find(|s| s.tab == tab)
    }
    fn select(&mut self, tab: u64) {
        if let Some(index) = self.background.iter().position(|s| s.tab == tab) {
            std::mem::swap(&mut self.sess, &mut self.background[index]);
            self.sess.term.focus = true;
        }
    }
    fn connect(&mut self, id: usize) {
        let tab = self
            .sessions()
            .filter(|s| s.host == Some(id))
            .max_by_key(|s| (s.ready, s.conn.is_some(), s.tab == self.sess.tab, s.tab))
            .map(|s| s.tab);
        let Some(tab) = tab else {
            return self.open_tab(Some(id));
        };
        self.select(tab);
        if self.sess.conn.is_none() {
            self.reconnect(tab);
        }
    }
    fn start_local(&mut self) {
        if self.vault.is_some() && !self.started {
            self.started = true;
            self.local_stats = local_stats::monitor();
            if !self.sess.has_tab() {
                self.open_tab(None);
            }
        }
    }
    fn open_tab(&mut self, host: Option<usize>) {
        let instance = self
            .sessions()
            .filter(|s| s.has_tab() && s.host == host)
            .map(|s| s.instance)
            .max()
            .unwrap_or(0)
            + 1;
        self.next_tab += 1;
        let fresh = Session {
            tab: self.next_tab,
            instance,
            host,
            files_open: !self.sess.has_tab() && self.sess.files_open,
            ..Default::default()
        };
        let old = std::mem::replace(&mut self.sess, fresh);
        if old.has_tab() {
            self.background.push(old);
        }
        self.reconnect(self.sess.tab);
    }
    fn reconnect(&mut self, tab: u64) {
        if let Some(session) = self.session(tab) {
            let host = session
                .host
                .map(|id| self.vault.as_ref().unwrap().config.hosts[id].clone());
            self.session_mut(tab).unwrap().reconnect(host);
        }
    }
    fn close_tab(&mut self, tab: u64) {
        if self.sess.tab == tab {
            // Select the adjacent tab in opening order, preferring the one on the right.
            let current = self.sess.tab;
            let next = self
                .background
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| (s.tab < current, s.tab.abs_diff(current)))
                .map(|(i, _)| i);
            self.sess = next
                .map(|i| self.background.swap_remove(i))
                .unwrap_or_default();
            self.sess.term.focus = true;
        } else {
            self.background.retain(|s| s.tab != tab);
        }
    }
    fn close_host_tabs(&mut self, host: usize) {
        self.background.retain(|s| s.host != Some(host));
        if self.sess.host == Some(host) {
            self.close_tab(self.sess.tab);
        }
    }
    fn host_removed(&mut self, index: usize) {
        self.close_host_tabs(index);
        for s in std::iter::once(&mut self.sess).chain(&mut self.background) {
            if let Some(host) = &mut s.host
                && *host > index
            {
                *host -= 1;
            }
        }
    }
    fn pump(&mut self) {
        let access = self.vault.as_ref().map(|v| v.config.model.access);
        let mut exited = Vec::new();
        for s in std::iter::once(&mut self.sess).chain(&mut self.background) {
            if s.pump() {
                exited.push(s.tab);
            }
            if let Some(access) = access {
                s.term.limit_permissions(access);
            }
        }
        for tab in exited {
            self.close_tab(tab);
        }
        for s in &mut self.background {
            if access.is_some()
                && s.ready
                && s.dialog.is_none()
                && s.waiting.is_empty()
                && let Some(conn) = &s.conn
            {
                s.term.run_automatic(&conn.send);
            }
        }
    }
    fn action(&mut self, act: Action) {
        match act {
            Action::PickKey(key) => self.sess.picker_key(key),
            Action::Pick => {
                if let Some(l) = &self.sess.files {
                    self.sess.picker = Some(
                        Listing {
                            path: l.path.clone(),
                            entries: l.entries.clone(),
                        }
                        .into(),
                    );
                } else if self.sess.working {
                    self.sess.term.picking = false;
                    self.sess.warn("请等待当前文件操作完成");
                } else {
                    self.sess.picker = None;
                    self.sess.job(Job::List(".".into(), true));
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
                    self.sess.warn("请先设置模型地址和名称");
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
                    self.sess.warn("连接已关闭，提问未发送");
                    return;
                }
                let question = std::mem::take(&mut t.line);
                t.begin_question(&question);
                t.reset_line();
            }
        }
    }
    fn settings(&mut self, page: Page) {
        let cfg = &self.vault.as_ref().unwrap().config;
        self.sess.dialog = Some(Dialog::Settings(Box::new(Settings::new(page, cfg))));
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
        self.start_local();
        self.pump();
        self.mcp_tick(ctx);
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        if self.sess.dialog.is_none() {
            self.sess.dialog = self.sess.waiting.pop_front();
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::L)) {
            self.lock(ui.ctx());
        }
        if self.vault.is_none() {
            if self.sessions().any(|s| s.conn.is_some()) {
                ui.ctx().request_repaint_after(Duration::from_millis(150))
            }
            self.unlock_ui(ui);
            self.toasts.show(ui.ctx(), &[]);
            return;
        }
        if self.sess.local.is_some() && self.sess.conn.is_none() {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
        if self.sessions().any(|s| s.conn.is_some()) {
            ui.ctx().request_repaint_after(Duration::from_millis(32))
        }
        let cfg = &self.vault.as_ref().unwrap().config;
        self.sess.term.size = cfg.terminal_size() as f32;
        self.sess.term.options = cfg.prompt;
        self.panels(ui);
        if self.vault.is_some() {
            self.modal(ui.ctx());
            self.notifications(ui.ctx());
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
mod local_tests;
#[cfg(test)]
mod loopback;
