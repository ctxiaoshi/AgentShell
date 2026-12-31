use super::*;
use files::{Entry, join, parent, size};

pub fn primary(ui: &mut Ui, label: &str) -> bool {
    ui.add(
        Button::new(RichText::new(label).color(BG).strong())
            .min_size(vec2(116., 36.))
            .fill(ACCENT)
            .corner_radius(5.),
    )
    .clicked()
}
use crate::icons::{HEADER_FILL, HEADER_HEIGHT, header_tool, tool};
pub fn icon(e: &Entry) -> (&'static str, Color32) {
    let blue = Color32::from_rgb(113, 183, 255);
    let gold = Color32::from_rgb(242, 193, 87);
    if e.dir {
        return ("folder", gold);
    }
    if e.link {
        return ("link", MUTED);
    }
    if files::archive(&e.name) {
        return ("file-archive", WARN);
    }
    match e.name.to_lowercase().rsplit('.').next().unwrap_or("") {
        "jpg" | "png" | "svg" | "webp" | "gif" => ("file-image", Color32::LIGHT_RED),
        "py" | "rs" | "ts" | "js" | "go" | "cpp" | "html" => ("file-code", blue),
        "toml" | "json" | "yml" | "yaml" | "ini" | "conf" => ("braces", ACCENT),
        "sh" | "bash" => ("terminal", ACCENT),
        "md" => ("file-text", blue),
        "log" => ("file-text", MUTED),
        _ => ("file", MUTED),
    }
}
fn add_host() -> Dialog {
    let mut h = Host::default();
    h.port = 22;
    host::form(None, h)
}
enum FileRow {
    Browse { download: bool },
    Pick { selected: bool },
}
fn file_row(ui: &mut Ui, e: &Entry, mode: FileRow) -> (Response, bool) {
    let (glyph, color) = icon(e);
    let (area, response) = ui.allocate_exact_size(vec2(ui.available_width(), 30.), Sense::click());
    let pen = ui.painter();
    let allow_download = matches!(mode, FileRow::Browse { download: true });
    if matches!(mode, FileRow::Pick { selected: true }) {
        pen.rect_filled(area, 4., SELECTED);
        pen.rect_filled(
            Rect::from_min_size(area.min, vec2(2., area.height())),
            1.,
            ACCENT,
        );
    } else if response.hovered() {
        pen.rect_filled(area, 4., BORDER);
    }
    let y = area.center().y;
    icons::draw(pen, glyph, pos2(area.left() + 13., y), 16., color);
    let name_right = if matches!(mode, FileRow::Browse { .. }) {
        let tail = if e.dir { "›".into() } else { size(e.size) };
        let right = area.right() - if allow_download { 31. } else { 8. };
        pen.text(
            pos2(right, y),
            Align2::RIGHT_CENTER,
            tail,
            FontId::proportional(12.),
            MUTED,
        )
        .left()
            - 5.
    } else {
        area.right() - 6.
    };
    let clip = area.intersect(Rect::from_min_max(
        area.min,
        pos2(name_right, area.bottom()),
    ));
    let name = pen.with_clip_rect(clip).text(
        pos2(area.left() + 29., y),
        Align2::LEFT_CENTER,
        &e.name,
        FontId::proportional(14.),
        INK,
    );
    let extra = if allow_download && !e.dir && !e.link {
        let rect = Rect::from_center_size(pos2(area.right() - 12., y), vec2(24., 26.));
        let r = ui.interact(rect, response.id.with("download"), Sense::click());
        icons::draw(
            ui.painter(),
            "download",
            rect.center(),
            14.,
            if r.hovered() { ACCENT } else { MUTED },
        );
        r.on_hover_text("下载文件").clicked()
    } else {
        false
    };
    let response = if name.right() > clip.right() || matches!(mode, FileRow::Browse { .. }) {
        response.on_hover_text(&e.name)
    } else {
        response
    };
    (response, extra)
}

pub(super) struct AttachmentPicker {
    listing: Listing,
    query: String,
    matches: Vec<usize>,
    selected: usize,
    reveal: bool,
}
impl From<Listing> for AttachmentPicker {
    fn from(mut listing: Listing) -> Self {
        listing.entries.retain(|e| !e.link);
        Self {
            query: String::new(),
            matches: (0..listing.entries.len()).collect(),
            listing,
            selected: 0,
            reveal: true,
        }
    }
}
impl AttachmentPicker {
    fn filter(&mut self, query: &str) {
        if self.query == query {
            return;
        }
        self.query.clear();
        self.query.push_str(query);
        let needle = query.to_lowercase();
        self.matches.clear();
        self.matches.extend(
            self.listing
                .entries
                .iter()
                .enumerate()
                .filter_map(|(i, e)| {
                    (needle.is_empty() || e.name.to_lowercase().contains(&needle)).then_some(i)
                }),
        );
        self.selected = 0;
        self.reveal = true;
    }
}
impl Session {
    pub(super) fn picker_loaded(&mut self, listing: Listing) {
        if !self.term.picking {
            return;
        }
        let mut next = AttachmentPicker::from(listing);
        if let Some(old) = &self.picker
            && parent(&old.listing.path) == next.listing.path
            && let Some((_, child)) = old.listing.path.rsplit_once('/')
            && let Some(i) = next
                .listing
                .entries
                .iter()
                .position(|e| e.dir && e.name == child)
        {
            next.selected = i;
        }
        self.picker = Some(next);
    }

    fn close_picker(&mut self) {
        self.term.picking = false;
        self.term.focus = true;
        self.picker = None;
    }

    fn attach_path(&mut self, path: String) {
        self.close_picker();
        let t = &mut self.term;
        if t.mention_filter().is_none() {
            return;
        }
        t.replace_mention(&format!("@{path} "));
        if !t.refs.contains(&path) {
            t.refs.push(path);
        }
    }

    fn browse_mentions(&mut self, path: String) {
        if self.term.mention_filter().is_some() {
            self.term.replace_mention("@");
            self.job(Job::List(path, true));
        }
    }

    pub(super) fn picker_key(&mut self, key: Key) {
        if key == Key::Escape {
            self.close_picker();
            return;
        }
        let Some(picker) = &mut self.picker else {
            return;
        };
        if self.working {
            return;
        }
        picker.filter(self.term.mention_filter().unwrap_or_default());
        let l = &picker.listing;
        let n = picker.matches.len();
        if n > 0 && matches!(key, Key::ArrowUp | Key::ArrowDown) {
            picker.selected = if key == Key::ArrowUp {
                (picker.selected + n - 1) % n
            } else {
                (picker.selected + 1) % n
            };
            picker.reveal = true;
        }
        if key == Key::ArrowLeft {
            let path = parent(&l.path);
            if path != l.path {
                self.browse_mentions(path);
            }
        } else if let Some(&i) = picker.matches.get(picker.selected) {
            let e = &l.entries[i];
            if key == Key::Enter {
                let path = join(&l.path, &e.name);
                self.attach_path(path);
            } else if key == Key::ArrowRight && e.dir {
                let path = join(&l.path, &e.name);
                self.browse_mentions(path);
            }
        }
    }
}
fn frame() -> Frame {
    Frame::new()
        .fill(PANEL)
        .inner_margin(Margin::symmetric(12, 9))
}

fn connection_overlay(ui: &Ui, rect: Rect, label: &str) {
    if rect.width() < 80. || rect.height() < 48. {
        return;
    }
    let pen = ui.painter_at(rect);
    pen.rect_filled(rect, 5., BG.gamma_multiply(0.92));
    let center = rect.center();
    let width = (rect.width() - 32.).min(280.);
    let mut job =
        text::LayoutJob::simple_singleline(label.to_owned(), FontId::proportional(14.), INK);
    job.wrap.max_width = width - 26.;
    job.wrap.max_rows = 1;
    let text = ui.fonts_mut(|fonts| fonts.layout_job(job));
    let group_width = text.size().x + 26.;
    let origin = center - vec2(group_width / 2., 8.);
    icons::draw(&pen, "terminal", origin + vec2(9., 0.), 18., ACCENT);
    pen.galley(origin + vec2(26., -text.size().y / 2.), text, INK);
    // Indeterminate progress stays inside the terminal, independent of scroll position.
    let track = Rect::from_center_size(
        center + vec2(0., 15.),
        vec2(group_width.max(156.).min(width), 3.),
    );
    pen.rect_filled(track, 2., BORDER);
    let phase = ui.input(|i| (i.time * 3.4).cos() as f32);
    let segment = track.width() * 0.3;
    let x = track.center().x + phase * (track.width() - segment) * 0.5;
    pen.rect_filled(
        Rect::from_center_size(pos2(x, track.center().y), vec2(segment, 3.)),
        2.,
        ACCENT,
    );
    ui.ctx().request_repaint_after(Duration::from_millis(16));
}
enum TabAction {
    Connect(usize),
    Open(Option<usize>),
    Select(u64),
    Reconnect(u64),
    Disconnect(u64),
    Close(u64),
}

fn context_menu(r: &Response, contents: impl FnOnce(&mut Ui)) {
    Popup::context_menu(r)
        .frame(
            Frame::popup(&r.ctx.global_style())
                .fill(Color32::from_rgb(36, 38, 43))
                .stroke(Stroke::new(1., Color32::from_rgb(66, 69, 77)))
                .corner_radius(9.)
                .inner_margin(5),
        )
        .show(|ui| {
            ui.set_width(178.);
            ui.spacing_mut().item_spacing.y = 2.;
            contents(ui);
        });
}

fn menu_item(ui: &mut Ui, icon: &str, label: &str, enabled: bool) -> bool {
    let (rect, r) = ui.allocate_exact_size(
        vec2(ui.available_width(), 32.),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    r.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
    let danger = matches!(icon, "trash" | "x");
    let hover = enabled && (r.hovered() || r.has_focus());
    let p = ui.painter();
    if hover {
        p.rect_filled(
            rect,
            5.,
            if danger {
                Color32::from_rgb(76, 46, 51)
            } else {
                SELECTED
            },
        );
    }
    let color = if !enabled {
        Color32::from_rgb(116, 120, 131)
    } else if danger {
        Color32::from_rgb(255, 151, 151)
    } else {
        INK
    };
    icons::draw(
        p,
        icon,
        rect.left_center() + vec2(18., 0.),
        16.,
        if !enabled || danger {
            color
        } else if hover {
            ACCENT
        } else {
            MUTED
        },
    );
    p.text(
        rect.left_center() + vec2(37., 0.),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(14.),
        color,
    );
    if !enabled {
        if matches!(icon, "settings" | "trash") {
            r.on_hover_text("请先断开该主机的所有连接");
        }
        return false;
    }
    if r.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        ui.close();
        return true;
    }
    false
}

fn menu_divider(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 7.), Sense::hover());
    ui.painter().hline(
        r.shrink2(vec2(6., 0.)).x_range(),
        r.center().y,
        Stroke::new(1., BORDER),
    );
}

impl Session {
    fn endpoint(&self, hosts: &[Host]) -> String {
        if let Some(shell) = &self.local {
            format!("{} · {}", std::env::consts::OS, shell)
        } else if let Some(i) = self.host {
            let h = &hosts[i];
            format!("{}@{}:{}", h.user, h.addr, h.port)
        } else {
            String::new()
        }
    }
    pub(super) fn status(&self) -> (&'static str, Color32) {
        if !self.waiting.is_empty() || self.term.awaiting() {
            ("等待处理", WARN)
        } else if self.term.busy {
            ("AI 处理中", ACCENT)
        } else if self.working {
            ("文件操作中", ACCENT)
        } else if self.ready {
            ("已连接", Color32::from_rgb(101, 194, 140))
        } else if self.conn.is_some() {
            ("正在连接", ACCENT)
        } else {
            ("已断开", MUTED)
        }
    }
}

impl App {
    pub fn panels(&mut self, ui: &mut Ui) {
        let mut tab_action = (self.sess.dialog.is_none()
            && ui.input_mut(|i| i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::T)))
        .then_some(TabAction::Open(None));
        Panel::bottom("bottom")
            .frame(
                Frame::new()
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(14, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let s = &self.sess;
                    let status = if s.ready {
                        s.local.as_deref().unwrap_or("已连接   SSH")
                    } else if s.conn.is_some() {
                        "正在连接"
                    } else {
                        "未连接"
                    };
                    ui.colored_label(if s.ready { ACCENT } else { MUTED }, format!("●  {status}"));
                    let local = s.local.is_some();
                    let stats = if local {
                        self.local_stats.as_ref().and_then(|rx| *rx.borrow())
                    } else {
                        s.stats
                    };
                    if let Some(v) = stats {
                        for (glyph, label, pct) in [
                            ("cpu", "CPU", Some(v.cpu)),
                            ("memory-stick", "内存", Some(v.ram)),
                            ("monitor", "GPU", v.gpu),
                            (
                                "hard-drive",
                                if local { "系统盘" } else { "磁盘 /" },
                                v.disk,
                            ),
                        ] {
                            if let Some(n) = pct {
                                ui.separator();
                                icons::mark(ui, glyph, 15., MUTED);
                                ui.label(format!("{label} {n:.0}%"));
                                ui.add(
                                    ProgressBar::new((n / 100.).clamp(0., 1.))
                                        .desired_width(36.)
                                        .desired_height(3.)
                                        .fill(ACCENT),
                                );
                            }
                        }
                        ui.separator();
                        ui.label(format!("↓ {}/s    ↑ {}/s", size(v.rx), size(v.tx)));
                    } else if s.ready {
                        ui.weak(if local {
                            "等待本机采样…"
                        } else {
                            "等待 Linux 主机采样…"
                        });
                    }
                    if local
                        && s.ready
                        && ui.available_width() > 100.
                        && let Some(path) = s.term.directory()
                    {
                        ui.separator();
                        ui.add(Label::new(RichText::new(path).color(MUTED)).truncate())
                            .on_hover_text(path);
                    }
                    if s.working {
                        ui.spinner();
                    }
                });
            });
        if !self.sess.notice.is_empty() && self.sess.dialog.is_none() {
            Panel::bottom("notice").frame(frame()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("×").clicked() {
                        self.sess.notice.clear()
                    }
                    ui.add(Label::new(RichText::new(&self.sess.notice).color(WARN)).wrap());
                });
            });
        }
        if self.hide_hosts {
            self.search_active = false;
        }
        if !self.sess.files_open {
            self.sess.editing_path = false;
            self.sess.address.reset();
        }
        if !self.hide_hosts {
            Panel::left("hosts")
                .default_size(234.)
                .size_range(204.0..=320.0)
                .frame(frame())
                .show(ui, |ui| self.hosts(ui, &mut tab_action));
        }
        if self.sess.files_open {
            // Keep space for terminal controls when both side panels are wide.
            let max_width = (ui.available_width() - 380.).clamp(270., 430.);
            Panel::right("files")
                .default_size(282.)
                .size_range(270.0..=max_width)
                .frame(frame())
                .show(ui, |ui| {
                    ui.push_id(("files", self.sess.tab), |ui| self.files(ui))
                });
        }
        CentralPanel::default()
            .frame(Frame::new().fill(BG).inner_margin(Margin {
                top: 9,
                left: 14,
                right: 14,
                bottom: 14,
            }))
            .show(ui, |ui| self.shell(ui, &mut tab_action));
        // Finish drawing and routing input to one session before changing the active tab.
        if self.vault.is_some()
            && self.sess.dialog.is_none()
            && let Some(action) = tab_action
        {
            ui.memory_mut(|mem| mem.stop_text_input());
            self.search_active = false;
            match action {
                TabAction::Connect(i) => self.connect(i),
                TabAction::Open(i) => self.open_tab(i),
                TabAction::Select(i) => self.select(i),
                TabAction::Reconnect(i) => self.reconnect(i),
                TabAction::Disconnect(i) => {
                    if let Some(s) = self.session_mut(i) {
                        s.disconnected();
                        s.notice.clear();
                    }
                }
                TabAction::Close(i) => self.sess.dialog = Some(Dialog::CloseTab(i)),
            }
            ui.ctx().request_repaint();
            return;
        }
        if self.vault.is_some() && self.sess.term.picking && self.sess.dialog.is_none() {
            self.picker(ui.ctx())
        }
    }
    fn hosts(&mut self, ui: &mut Ui, tab_action: &mut Option<TabAction>) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("主机列表").size(14.).strong());
            ui.colored_label(
                MUTED,
                self.vault.as_ref().unwrap().config.hosts.len().to_string(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 3.;
                if header_tool(ui, "panel-left-close", "收起主机列表") {
                    self.hide_hosts = true;
                    self.sess.term.focus = true;
                }
                if header_tool(ui, "plus", "添加主机") {
                    self.sess.dialog = Some(add_host())
                }
            });
        });
        self.search_active = ui
            .add(
                TextEdit::singleline(&mut self.filter)
                    .margin(Margin::symmetric(10, 8))
                    .hint_text("搜索名称或地址")
                    .desired_width(f32::INFINITY),
            )
            .paste_on_right_click()
            .has_focus();
        ui.add_space(3.);
        let mut states = std::collections::HashMap::new();
        for s in self.sessions() {
            if let Some(host) = s.host {
                let state = states.entry(host).or_insert((false, false));
                state.0 |= s.conn.is_some();
                state.1 |= s.ready;
            }
        }
        let hosts = &self.vault.as_ref().unwrap().config.hosts;
        ScrollArea::vertical().show(ui, |ui| {
            for (idx, h) in hosts.iter().enumerate() {
                if !format!("{} {}", h.addr, h.name)
                    .to_lowercase()
                    .contains(&self.filter.to_lowercase())
                {
                    continue;
                }
                let selected = self.sess.host == Some(idx);
                let (connected, ready) = states.get(&idx).copied().unwrap_or_default();
                let (rect, r) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 57.), Sense::click());
                let pen = ui.painter().with_clip_rect(rect);
                if selected || r.hovered() {
                    pen.rect_filled(rect, 6., if selected { SELECTED } else { BORDER });
                }
                let p = rect.left_top();
                icons::draw(
                    &pen,
                    "server",
                    p + vec2(20., 27.),
                    18.,
                    if selected { ACCENT } else { MUTED },
                );
                if ready {
                    pen.circle_filled(p + vec2(26., 34.), 3.5, Color32::from_rgb(101, 194, 140));
                }
                pen.text(
                    p + vec2(40., 17.),
                    Align2::LEFT_CENTER,
                    &h.name,
                    FontId::proportional(15.),
                    if selected { ACCENT } else { INK },
                );
                pen.text(
                    p + vec2(40., 39.),
                    Align2::LEFT_CENTER,
                    format!("{}@{}:{}", h.user, h.addr, h.port),
                    FontId::proportional(12.),
                    MUTED,
                );
                if r.clicked() && (!selected || self.sess.conn.is_none()) {
                    *tab_action = Some(TabAction::Connect(idx));
                }
                context_menu(&r, |ui| {
                    if menu_item(
                        ui,
                        "terminal",
                        if connected {
                            "切换到终端"
                        } else {
                            "连接主机"
                        },
                        true,
                    ) {
                        *tab_action = Some(TabAction::Connect(idx));
                    }
                    if menu_item(ui, "plus", "在新标签页中打开", true) {
                        *tab_action = Some(TabAction::Open(Some(idx)));
                    }
                    menu_divider(ui);
                    if menu_item(ui, "copy", "复制主机地址", true) {
                        ui.ctx().copy_text(h.addr.clone());
                    }
                    if menu_item(ui, "settings", "编辑主机", !connected) {
                        self.sess.dialog = Some(host::form(Some(idx), h.clone()));
                    }
                    menu_divider(ui);
                    if menu_item(ui, "trash", "删除主机", !connected) {
                        self.sess.notice.clear();
                        self.sess.dialog = Some(Dialog::Delete(idx));
                    }
                });
                r.on_hover_text("单击连接 · 右键管理");
            }
            if hosts.is_empty() {
                ui.add_space(9.);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("暂无主机").size(13.).color(MUTED));
                });
            }
        });
    }
    fn files(&mut self, ui: &mut Ui) {
        let local = self.sess.local.is_some();
        let drop_rect = ui.available_rect_before_wrap();
        let mut job = None;
        let current = self
            .sess
            .files
            .as_ref()
            .map_or(".", |l| l.path.as_str())
            .to_owned();
        let cwd = current.as_str();
        ui.horizontal(|ui| {
            ui.label(RichText::new("文件管理").size(16.).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 3.;
                if header_tool(ui, "x", "收起文件管理") {
                    self.sess.set_files_open(false);
                }
                ui.add_enabled_ui(
                    self.sess.ready && !self.sess.working && self.sess.open_requested.is_none(),
                    |ui| {
                        if header_tool(ui, "folder-plus", "新建文件夹") {
                            self.sess.notice.clear();
                            self.sess.dialog = Some(Dialog::Folder(String::new()))
                        }
                        if !local
                            && header_tool(ui, "folder", "上传文件夹")
                            && let Some(p) = rfd::FileDialog::new().pick_folder()
                        {
                            job = Some(Job::Upload(cwd.into(), vec![p]))
                        }
                        if !local
                            && header_tool(ui, "upload", "上传文件")
                            && let Some(p) = rfd::FileDialog::new().pick_file()
                        {
                            job = Some(Job::Upload(cwd.into(), vec![p]))
                        }
                        if header_tool(ui, "rotate-cw", "刷新") {
                            job = Some(Job::List(cwd.into(), false))
                        }
                    },
                );
            });
        });
        if !self.sess.ready {
            ui.separator();
            ui.add_space(8.);
            ui.weak(if local {
                "启动本地终端后浏览文件"
            } else {
                "连接主机后浏览远程文件"
            });
            return;
        }
        if self.sess.open_requested.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("正在定位终端目录…");
            });
            return;
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.;
            if header_tool(ui, "arrow-up", "上级目录") {
                job = Some(Job::List(parent(cwd), false))
            }
            if header_tool(ui, "home", "返回用户家目录") {
                job = Some(Job::List(".".into(), false));
            }
            let s = &mut self.sess;
            let menu = &mut s.address;
            let id = ui.scope_id().with("address");
            if s.dialog.is_some() {
                menu.reset();
            }
            let mut enter = false;
            if s.editing_path
                && let Some(pick) = menu.keys(ui.ctx())
            {
                enter = pick.enter;
                let at = pick.apply(&mut s.path);
                if let Some(mut state) = TextEdit::load_state(ui.ctx(), id) {
                    state
                        .cursor
                        .set_char_range(Some(text::CCursorRange::one(text::CCursor::new(at))));
                    state.store(ui.ctx(), id);
                }
                ui.memory_mut(|m| m.request_focus(id));
            }
            let out = TextEdit::singleline(&mut s.path)
                .id(id)
                .desired_width(f32::INFINITY)
                .show(ui);
            let r = Response::clone(&out.response).paste_on_right_click();
            if r.changed()
                && let (Some(cur), Some(c)) = (out.cursor_range, &s.conn)
            {
                menu.update(
                    completion::Query::address(&s.path, cur.primary.index.into()),
                    &c.send,
                );
            }
            if let Some(pick) = menu.popup(ui, r.rect.left_bottom() + vec2(0., 4.)) {
                pick.apply(&mut s.path);
                enter = true;
            }
            enter |= r.lost_focus() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
            s.editing_path = r.has_focus() || enter;
            if enter {
                menu.reset();
                r.surrender_focus();
                job = Some(Job::List(s.path.clone(), false));
            }
        });
        ui.horizontal(|ui| {
            ui.weak("名称");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.weak("大小     ");
            });
        });
        ui.separator();
        if let Some(l) = &self.sess.files {
            ScrollArea::vertical()
                .id_salt(cwd)
                .auto_shrink([false, false])
                .max_height((ui.available_height() - 85.).max(40.))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 1.;
                    for e in &l.entries {
                        let path = join(cwd, &e.name);
                        let (row, download) = file_row(ui, e, FileRow::Browse { download: !local });
                        if download {
                            if let Some(local) = rfd::FileDialog::new()
                                .set_file_name(e.name.replace(['\\', '/', ':'], "_"))
                                .save_file()
                            {
                                job = Some(Job::Download(path, local))
                            }
                        } else if row.clicked() {
                            job = Some(if e.dir {
                                Job::List(path, false)
                            } else {
                                Job::Open(path)
                            });
                        }
                    }
                    if l.entries.is_empty() {
                        ui.weak(if local {
                            "空目录"
                        } else {
                            "空目录 · 可拖入文件或文件夹上传"
                        });
                    }
                });
            directory_footer(ui, l, self.sess.usage.as_ref(), self.sess.measuring, local);
            if !local
                && self.sess.dialog.is_none()
                && self.sess.files_open
                && !self.sess.term.picking
                && !Popup::is_any_open(ui.ctx())
                && let Some(paths) = file_drop(ui, drop_rect, cwd, self.sess.working)
            {
                job = Some(Job::Upload(cwd.into(), paths));
            }
        }
        if let Some(j) = job {
            self.sess.job(j);
        }
    }
    fn execution_menu(&mut self, ui: &mut Ui) {
        use ai::Access;
        let vault = self.vault.as_mut().unwrap();
        let current = vault.config.model.access;
        let mut choice = current;
        ui.add_enabled_ui(!self.sess.term.busy, |ui| {
            let caption = RichText::new(format!("AI  ·  {}", current.label()))
                .color(if current == Access::Full { WARN } else { INK });
            ComboBox::from_id_salt("command-permission")
                .width(122.)
                .selected_text(caption)
                .show_ui(ui, |ui| {
                    ui.set_min_width(132.);
                    for option in Access::OPTIONS {
                        ui.selectable_value(&mut choice, option, option.label())
                            .on_hover_text(option.description());
                    }
                })
                .response
                .on_hover_text(format!(
                    "模型命令权限 · 适用于所有主机\n{}",
                    current.description()
                ));
        });
        if choice != current {
            let mut cfg = vault.config.clone();
            cfg.model.access = choice;
            if let Err(e) = vault.save(cfg, None) {
                self.sess.notice = format!("保存命令权限失败 · {e}");
            }
            self.sess.term.focus = true;
        }
    }
    fn file_toggle(&mut self, ui: &mut Ui, compact: bool) {
        let clicked = if compact {
            header_tool(
                ui,
                "panel-right",
                if !self.sess.files_open {
                    "展开文件管理"
                } else {
                    "收起文件管理"
                },
            )
        } else {
            icons::button(
                ui,
                "panel-right",
                "文件管理",
                if !self.sess.files_open {
                    HEADER_FILL
                } else {
                    SELECTED
                },
                if !self.sess.files_open { MUTED } else { ACCENT },
            )
        };
        if clicked {
            self.sess.set_files_open(!self.sess.files_open);
        }
    }
    fn tabs(&self, ui: &mut Ui, action: &mut Option<TabAction>) {
        let hosts = &self.vault.as_ref().unwrap().config.hosts;
        let mut tabs: Vec<_> = self
            .sessions()
            .filter(|s| s.has_tab())
            .map(|s| (s.host, s))
            .collect();
        tabs.sort_by_key(|(_, s)| s.tab);
        if tabs.is_empty() {
            return;
        }
        let gap = 4.;
        ui.spacing_mut().item_spacing.x = gap;
        let available = ui.available_width();
        let overflow = tabs.len() > 1 && tabs.len() as f32 * 108. > available;
        let room = available - if overflow { 50. } else { 0. };
        let count = ((room / 108.) as usize).clamp(1, tabs.len());
        let active = tabs
            .iter()
            .position(|(_, s)| s.tab == self.sess.tab)
            .unwrap_or(0);
        let first = active.saturating_sub(count - 1);
        let width = ((room + gap) / count as f32 - gap).min(156.);
        for &(host, session) in &tabs[first..first + count] {
            let selected = session.tab == self.sess.tab;
            let h = host.map(|i| &hosts[i]);
            let (rect, _) = ui.allocate_exact_size(vec2(width, HEADER_HEIGHT), Sense::hover());
            let id = ui.scope_id().with(("tab", session.tab));
            let mut x = rect;
            x.set_left(x.right() - 26.);
            let mut body = rect;
            body.set_right(x.left());
            let tab = ui
                .interact(body, id, Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            let close = ui
                .interact(x, id.with("close"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            let p = ui.painter_at(rect);
            if selected || tab.hovered() || close.hovered() {
                p.rect_filled(rect, 5., if selected { SELECTED } else { PANEL });
            }
            if close.hovered() {
                p.rect_filled(x.shrink(4.), 4., BORDER);
            }
            let (state, color) = session.status();
            p.circle_filled(rect.left_center() + vec2(13., 0.), 3.5, color);
            // Keep the instance number visible even when the host name is elided.
            let mut name_width = body.width() - 24.;
            if session.instance > 1 {
                let number = p.text(
                    body.right_center() - vec2(2., 0.),
                    Align2::RIGHT_CENTER,
                    format!("#{}", session.instance),
                    FontId::monospace(12.),
                    if selected { ACCENT } else { MUTED },
                );
                name_width -= number.width() + 7.;
            }
            let mut job = text::LayoutJob::simple_singleline(
                h.map_or_else(|| "本地终端".into(), |h| h.name.clone()),
                FontId::proportional(14.),
                if selected { INK } else { MUTED },
            );
            job.wrap.max_rows = 1;
            job.wrap.max_width = name_width.max(1.);
            let label = ui.fonts_mut(|f| f.layout_job(job));
            p.galley(
                body.left_center() + vec2(23., -label.size().y / 2.),
                label,
                INK,
            );
            icons::draw(
                &p,
                "x",
                x.center(),
                13.,
                if close.hovered() { INK } else { MUTED },
            );
            if close.clicked() || tab.middle_clicked() {
                *action = Some(TabAction::Close(session.tab));
            } else if tab.clicked() && !selected {
                *action = Some(TabAction::Select(session.tab));
            }
            context_menu(&tab.clone().union(close.clone()), |ui| {
                if menu_item(ui, "copy", "复制标签页", true) {
                    *action = Some(TabAction::Open(host));
                }
                if menu_item(ui, "rotate-cw", "重新连接", true) {
                    *action = Some(TabAction::Reconnect(session.tab));
                }
                if menu_item(ui, "unplug", "断开连接", session.conn.is_some()) {
                    *action = Some(TabAction::Disconnect(session.tab));
                }
                menu_divider(ui);
                if menu_item(ui, "x", "关闭标签页", true) {
                    *action = Some(TabAction::Close(session.tab));
                }
            });
            tab.on_hover_text(format!(
                "{}  ·  {}\n{}",
                session.title(hosts),
                state,
                session.endpoint(hosts)
            ));
            close.on_hover_text("关闭标签");
        }
        if overflow {
            ui.menu_button("•••", |ui| {
                ScrollArea::vertical().max_height(340.).show(ui, |ui| {
                    for &(_, session) in &tabs {
                        if ui
                            .selectable_label(
                                session.tab == self.sess.tab,
                                format!(
                                    "{}  ·  {}  ·  {}",
                                    session.title(hosts),
                                    session.endpoint(hosts),
                                    session.status().0
                                ),
                            )
                            .clicked()
                        {
                            *action = Some(TabAction::Select(session.tab));
                            ui.close();
                        }
                    }
                });
            })
            .response
            .on_hover_text("所有终端标签");
        }
    }
    fn shell(&mut self, ui: &mut Ui, tab_action: &mut Option<TabAction>) {
        let mut lock = false;
        let wrap_tabs = self.sess.has_tab()
            && ui.available_width()
                < if self.background.is_empty() {
                    450.
                } else {
                    680.
                };
        ui.horizontal(|ui| {
            ui.spacing_mut().interact_size.y = HEADER_HEIGHT;
            ui.spacing_mut().button_padding.y = 5.;
            ui.visuals_mut().widgets.inactive.weak_bg_fill = HEADER_FILL;
            ui.spacing_mut().item_spacing.x = 4.;
            if self.hide_hosts && header_tool(ui, "panel-left-open", "展开主机列表") {
                self.hide_hosts = false;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let compact = ui.available_width() < 530.;
                if compact {
                    ui.spacing_mut().item_spacing.x = 2.;
                }
                if header_tool(ui, "settings", "设置") {
                    self.settings(Page::Display);
                }
                lock = header_tool(ui, "lock", "锁定  Ctrl+Shift+L");
                self.file_toggle(ui, compact);
                ui.separator();
                if self.sess.has_tab() {
                    if !self.sess.ready && self.sess.conn.is_none() {
                        let reconnect = if compact {
                            header_tool(ui, "rotate-cw", "重新连接")
                        } else {
                            ui.button("重新连接").clicked()
                        };
                        if reconnect {
                            *tab_action = Some(TabAction::Reconnect(self.sess.tab));
                        }
                    } else if header_tool(ui, "unplug", "断开连接") {
                        *tab_action = Some(TabAction::Disconnect(self.sess.tab));
                    }
                    if header_tool(ui, "trash", "清屏并清除终端上下文") {
                        self.sess.term.clear()
                    }
                }
                self.execution_menu(ui);
                if self.sess.term.awaiting() {
                    ui.colored_label(MUTED, "等待确认");
                } else if self.sess.term.busy {
                    let stop = if compact {
                        header_tool(ui, "x", "停止 AI")
                    } else {
                        ui.button("停止 AI").clicked()
                    };
                    if stop {
                        self.sess.request(Request::Stop);
                        self.sess.term.stop();
                    }
                    ui.add(Spinner::new().size(16.));
                }
                if !wrap_tabs && self.sess.has_tab() && ui.available_width() >= 54. {
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        self.tabs(ui, tab_action);
                    });
                }
            });
        });
        if lock {
            if self.vault.as_ref().unwrap().protected() {
                self.lock(ui.ctx());
                return;
            }
            self.settings(Page::Security);
            self.sess.notice = "请先设置主密码".into();
        }
        if !self.sess.has_tab() {
            self.start_page(ui, tab_action);
            return;
        }
        if wrap_tabs {
            ui.horizontal(|ui| self.tabs(ui, tab_action));
        }
        ui.separator();
        if self.sess.ready {
            let right = ui.rect_contains_pointer(ui.available_rect_before_wrap())
                && ui.input(|i| i.pointer.secondary_pressed());
            let active = tab_action.is_none()
                && self.sess.dialog.is_none()
                && !Popup::is_any_open(ui.ctx())
                && (right || (!self.sess.editing_path && !self.search_active));
            if right && active {
                ui.memory_mut(|m| m.stop_text_input());
                self.sess.term.focus = true;
            }
            if let Some(c) = &self.sess.conn
                && let Some(act) = ui
                    .push_id(("terminal", self.sess.tab), |ui| {
                        self.sess.term.show(ui, &c.send, active)
                    })
                    .inner
            {
                self.action(act);
            }
        } else {
            let connecting = self.sess.conn.is_some();
            let rect = ui.available_rect_before_wrap();
            let (tx, _) = tokio::sync::mpsc::unbounded_channel();
            ui.push_id(("terminal", self.sess.tab), |ui| {
                if connecting {
                    ui.disable();
                }
                self.sess.term.show(ui, &tx, false)
            });
            if connecting {
                let label = if let Some(i) = self.sess.host {
                    format!(
                        "正在连接 {}",
                        self.vault.as_ref().unwrap().config.hosts[i].name
                    )
                } else {
                    "正在启动本地终端".to_owned()
                };
                connection_overlay(ui, rect, &label);
            }
        }
    }
    fn picker(&mut self, ctx: &Context) {
        let Some(picker) = &mut self.sess.picker else {
            return;
        };
        picker.filter(self.sess.term.mention_filter().unwrap_or_default());
        if picker.matches.is_empty() && !picker.query.is_empty() {
            if ctx.input(|i| i.pointer.primary_pressed()) {
                self.sess.close_picker();
            }
            return;
        }
        let l = &picker.listing;
        let reveal = std::mem::take(&mut picker.reveal);
        let mut add = None;
        let mut go = None;
        const WIDTH: f32 = 315.;
        let (pos, height) = completion::popup_bounds(
            ctx,
            self.sess.term.anchor,
            WIDTH,
            30.,
            picker.matches.len().clamp(1, 8),
        );
        let area = Area::new(Id::unique(("picker", self.sess.tab)))
            .order(Order::Foreground)
            .movable(false)
            .fixed_pos(pos)
            .fade_in(false)
            .show(ctx, |ui| {
                Frame::popup(ui.style())
                    .fill(PANEL)
                    .stroke(Stroke::new(1., BORDER))
                    .corner_radius(7.)
                    .inner_margin(5)
                    .show(ui, |ui| {
                        ui.set_width(WIDTH);
                        ui.set_height(height);
                        ui.spacing_mut().item_spacing.y = 0.;
                        ScrollArea::vertical()
                            .min_scrolled_height(30.)
                            .id_salt(&l.path)
                            .show(ui, |ui| {
                                if l.entries.is_empty() && parent(&l.path) != l.path {
                                    let back = Entry {
                                        name: "..".into(),
                                        dir: true,
                                        link: false,
                                        size: 0,
                                    };
                                    if file_row(ui, &back, FileRow::Pick { selected: false })
                                        .0
                                        .clicked()
                                    {
                                        go = Some(parent(&l.path));
                                    }
                                }
                                for (i, &index) in picker.matches.iter().enumerate() {
                                    let e = &l.entries[index];
                                    let selected = picker.selected == i;
                                    let (row, _) = file_row(ui, e, FileRow::Pick { selected });
                                    if selected && reveal {
                                        row.scroll_to_me(None);
                                    }
                                    if row.clicked() {
                                        add = Some(join(&l.path, &e.name));
                                    } else if e.dir && row.secondary_clicked() {
                                        go = Some(join(&l.path, &e.name));
                                    }
                                }
                            });
                    });
            });
        if ctx.input(|i| i.pointer.primary_pressed()) && !area.response.contains_pointer() {
            self.sess.close_picker();
        } else if !self.sess.working {
            if let Some(p) = go {
                self.sess.browse_mentions(p);
            } else if let Some(p) = add {
                self.sess.attach_path(p);
            }
        }
    }
}

fn editor(ui: &mut Ui, text: &mut String, hint: &str, secret: bool) {
    ui.add(
        TextEdit::singleline(text)
            .password(secret)
            .hint_text(hint)
            .desired_width(f32::INFINITY)
            .frame(
                Frame::new()
                    .fill(PANEL)
                    .corner_radius(5.)
                    .inner_margin(Margin::symmetric(10, 8))
                    .stroke(Stroke::new(1., BORDER)),
            ),
    )
    .paste_on_right_click();
}
fn path_field(ui: &mut Ui, value: &mut String, label: &str, hint: &str) {
    ui.label(label);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if tool(ui, "folder", "选择文件")
                && let Some(file) = rfd::FileDialog::new().pick_file()
            {
                *value = file.to_string_lossy().into_owned()
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                editor(ui, value, hint, false)
            });
        });
    });
}
impl App {
    fn start_page(&mut self, ui: &mut Ui, tab_action: &mut Option<TabAction>) {
        let width = (ui.available_width() - 32.).clamp(300., 450.);
        let height = ui.available_height();
        let margin = ((ui.available_width() - width) * 0.5).max(0.);
        ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(((height - if self.auth == 2 { 590. } else { 430. }) * 0.38).max(5.));
            ui.horizontal_top(|ui| {
                ui.add_space(margin);
                ui.vertical(|ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing.y = 9.;
                    ui.horizontal(|ui| {
                        icons::mark(ui, "server", 22., MUTED);
                        ui.label(RichText::new("新建连接").size(21.).strong());
                    });
                    if host::connection_type(ui) {
                        *tab_action = Some(TabAction::Open(None));
                    }
                    let h = &mut self.draft;
                    ui.label("名称");
                    editor(ui, &mut h.name, "可选，默认使用主机地址", false);
                    ui.horizontal_top(|ui| {
                        ui.vertical(|ui| {
                            ui.set_width(width - 106.);
                            ui.label("主机地址");
                            editor(ui, &mut h.addr, "IP 地址或域名", false);
                        });
                        ui.vertical(|ui| {
                            ui.set_width(96.);
                            ui.label("端口");
                            ui.add_sized([96., 35.], DragValue::new(&mut h.port).range(1..=65535));
                        });
                    });
                    ui.label("用户名");
                    editor(ui, &mut h.user, "SSH 登录用户", false);
                    ui.add_space(4.);
                    ui.horizontal(|ui| {
                        for (i, title) in ["密码", "私钥", "OpenSSH 证书"].iter().enumerate()
                        {
                            if ui.selectable_value(&mut self.auth, i, *title).changed() {
                                h.password.zeroize();
                            }
                        }
                    });
                    if self.auth != 0 {
                        path_field(ui, &mut h.keyfile, "本地私钥", "选择私钥文件");
                    }
                    if self.auth == 2 {
                        path_field(ui, &mut h.certificate, "用户证书", "选择对应的 *-cert.pub");
                    }
                    editor(
                        ui,
                        &mut h.password,
                        if self.auth == 0 {
                            "密码"
                        } else {
                            "私钥口令（可选）"
                        },
                        true,
                    );
                    let protected = self.vault.as_ref().unwrap().protected();
                    ui.horizontal(|ui| {
                        icons::mark(
                            ui,
                            if protected { "shield-check" } else { "lock" },
                            15.,
                            MUTED,
                        );
                        if protected {
                            ui.weak("主密码保护已开启");
                        } else {
                            ui.weak("凭据将以明文保存");
                            if ui.link("设置主密码").clicked() {
                                self.settings(Page::Security);
                            }
                        }
                    });
                    ui.add_space(4.);
                    ui.horizontal(|ui| {
                        if primary(ui, "保存并连接") {
                            self.save_draft(true);
                        }
                        if ui.add_sized([84., 36.], Button::new("仅保存")).clicked() {
                            self.save_draft(false);
                        }
                    });
                });
            });
        });
    }
    fn save_draft(&mut self, connect: bool) {
        let mut h = self.draft.clone();
        let i = match self.persist_host(&mut h, self.auth, None) {
            Ok(i) => i,
            Err(e) => {
                self.sess.notice = e.to_string();
                return;
            }
        };
        self.draft = Host::default();
        self.draft.port = 22;
        self.filter.clear();
        self.sess.notice.clear();
        if connect {
            self.connect(i);
        }
    }
}

fn directory_footer(
    ui: &mut Ui,
    l: &Listing,
    usage: Option<&remote::Usage>,
    pending: bool,
    local: bool,
) {
    ui.separator();
    ui.spacing_mut().item_spacing.y = 4.;
    let dirs = l.entries.iter().filter(|e| e.dir).count();
    let links = l.entries.iter().filter(|e| e.link).count();
    let files = l.entries.len() - dirs - links;
    let mut count = format!("{files} 个文件    {dirs} 个文件夹");
    if links != 0 {
        count.push_str(&format!("    {links} 个链接"));
    }
    ui.label(RichText::new(count).color(MUTED).size(12.))
        .on_hover_text("仅统计本层");
    ui.horizontal(|ui| {
        icons::mark(ui, "hard-drive", 15., MUTED);
        if local {
            let bytes = l
                .entries
                .iter()
                .filter(|e| !e.dir && !e.link)
                .fold(0u64, |n, e| n.saturating_add(e.size));
            ui.label(
                RichText::new(format!("本层文件大小 {}", files::size(bytes)))
                    .color(MUTED)
                    .size(12.),
            );
        } else if let Some(u) = usage {
            let ratio = u.bytes as f64 / u.total as f64;
            let pct = if ratio > 0. && ratio < 0.001 {
                "<0.1%".to_string()
            } else {
                format!("{:.1}%", ratio * 100.)
            };
            ui.label(
                RichText::new(format!(
                    "目录占用 {}{}",
                    if u.partial { "至少 " } else { "" },
                    size(u.bytes)
                ))
                .size(13.),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("占分区 {pct}"))
                        .size(12.)
                        .color(ACCENT),
                )
                .on_hover_text(format!(
                    "所在分区总容量 {}，包含同分区子目录",
                    size(u.total)
                ));
            });
        } else {
            ui.weak(if pending {
                "正在统计目录占用…"
            } else {
                "目录占用不可用"
            });
        }
    });
    if let Some(u) = usage {
        ui.add(
            ProgressBar::new((u.bytes as f32 / u.total as f32).min(1.))
                .desired_height(4.)
                .fill(ACCENT),
        );
    }
}

// Windows OLE drags don't produce ordinary pointer-move events in winit.
fn drop_position(ctx: &Context) -> Option<Pos2> {
    #[cfg(windows)]
    if let Some(window) = ctx.input(|i| i.viewport().inner_rect) {
        let mut p = windows_sys::Win32::Foundation::POINT::default();
        // SAFETY: GetCursorPos writes one POINT to this live stack slot.
        if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) } != 0 {
            return Some(
                Pos2::ZERO + vec2(p.x as f32, p.y as f32) / ctx.pixels_per_point()
                    - window.min.to_vec2(),
            );
        }
    }
    ctx.input(|i| i.pointer.latest_pos())
}
fn file_drop(ui: &Ui, rect: Rect, cwd: &str, busy: bool) -> Option<Vec<PathBuf>> {
    let (hover, dropped) = ui.input(|i| {
        (
            !i.raw.hovered_files.is_empty(),
            !i.raw.dropped_files.is_empty(),
        )
    });
    if !hover && !dropped {
        return None;
    }
    let over = drop_position(ui.ctx()).is_some_and(|p| rect.contains(p));
    if hover {
        let pen = ui.painter_at(rect);
        pen.rect_filled(rect, 6., PANEL.gamma_multiply(0.94));
        let color = if busy {
            WARN
        } else if over {
            ACCENT
        } else {
            MUTED
        };
        pen.rect_stroke(rect, 6., Stroke::new(1.5, color), StrokeKind::Inside);
        let center = rect.center();
        icons::draw(&pen, "upload", center - vec2(0., 36.), 26., color);
        pen.text(
            center,
            Align2::CENTER_CENTER,
            if busy {
                "请等待当前文件操作完成"
            } else if over {
                "松开以上传到当前目录"
            } else {
                "拖到此处上传文件或文件夹"
            },
            FontId::proportional(15.),
            color,
        );
        pen.text(
            center + vec2(0., 26.),
            Align2::CENTER_CENTER,
            cwd,
            FontId::monospace(12.),
            MUTED,
        );
        ui.ctx().request_repaint_after(Duration::from_millis(16));
    }
    if !over || !dropped {
        return None;
    }
    let paths: Vec<_> = ui.input_mut(|i| {
        std::mem::take(&mut i.raw.dropped_files)
            .into_iter()
            .map(|f| f.path().to_owned())
            .collect()
    });
    (!paths.is_empty()).then_some(paths)
}

#[test]
fn drop_only_into_file_panel() {
    #[derive(Debug)]
    struct Local(PathBuf);
    impl DroppedFile for Local {
        fn path(&self) -> &std::path::Path {
            &self.0
        }
        fn bytes(&self) -> Result<Vec<u8>, String> {
            panic!("read on the UI thread")
        }
    }
    let ctx = Context::default();
    let rect = Rect::from_min_max(pos2(500., 20.), pos2(800., 600.));
    for x in [100., 620.] {
        let input = RawInput {
            events: vec![Event::PointerMoved(pos2(x, 120.))],
            dropped_files: vec![
                std::sync::Arc::new(Local("one.txt".into())),
                std::sync::Arc::new(Local("folder".into())),
            ],
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            let dropped = file_drop(ui, rect, "/demo", false);
            if x < 500. {
                assert!(dropped.is_none());
            } else {
                assert_eq!(
                    dropped.unwrap(),
                    vec![PathBuf::from("one.txt"), PathBuf::from("folder")]
                );
            }
        });
        out.textures_delta.clear();
    }
}

#[test]
fn attachment_popup_only_draws_entry_names() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().join("config.json"));
    let ctx = Context::default();
    app.sess.term.picking = true;
    app.sess.term.anchor = pos2(100., 520.);
    app.sess.picker_loaded(Listing {
        path: "/project".into(),
        entries: ["src", "main.rs"]
            .map(|name| Entry {
                name: name.into(),
                dir: name == "src",
                size: 123,
                link: false,
            })
            .into(),
    });
    let draw = |app: &mut App| {
        let mut labels = Vec::new();
        for _ in 0..3 {
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 550.))),
                    ..Default::default()
                },
                |ui| app.picker(ui.ctx()),
            );
            out.textures_delta.clear();
            labels.clear();
            for shape in out.shapes {
                if let epaint::Shape::Text(text) = shape.shape {
                    labels.push(text.galley.job.text.clone());
                }
            }
        }
        let rect = ctx
            .memory(|m| m.area_rect(Id::unique(("picker", app.sess.tab))))
            .unwrap();
        (labels, rect)
    };
    let (labels, rect) = draw(&mut app);
    assert_eq!(labels, ["src", "main.rs"]);
    assert!(
        rect.bottom() < app.sess.term.anchor.y && rect.height() <= 74.,
        "{rect:?}"
    );
    let mut height = |count| {
        app.sess.picker_loaded(Listing {
            path: "/project".into(),
            entries: (0..count)
                .map(|i| Entry {
                    name: format!("file-{i}"),
                    dir: false,
                    size: 0,
                    link: false,
                })
                .collect(),
        });
        draw(&mut app).1.height()
    };
    let max = height(8);
    assert!((250. ..=254.).contains(&max), "{max}");
    assert_eq!(height(40), max);
    assert_eq!(height(2), rect.height());
    assert!(height(1) < rect.height());
}

#[test]
fn header_tools_work_without_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().join("config.json"));
    let ctx = Context::default();
    theme(&ctx);
    let click = |app: &mut App, x| {
        let pos = pos2(x, 24.);
        for phase in 0..4 {
            let mut out = ctx.run_ui(
                RawInput {
                    events: if phase < 2 {
                        vec![]
                    } else {
                        vec![
                            Event::PointerMoved(pos),
                            Event::PointerButton {
                                pos,
                                button: PointerButton::Primary,
                                pressed: phase == 2,
                                modifiers: Modifiers::NONE,
                            },
                        ]
                    },
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1320., 820.))),
                    ..Default::default()
                },
                |ui| app.panels(ui),
            );
            out.textures_delta.clear();
        }
    };
    click(&mut app, 207.);
    assert!(app.hide_hosts);
    click(&mut app, 27.);
    assert!(!app.hide_hosts);
    click(&mut app, 177.);
    assert!(matches!(app.sess.dialog.take(), Some(Dialog::Host(_))));
    click(&mut app, 1200.);
    assert!(app.sess.files_open);
    click(&mut app, 910.);
    assert!(!app.sess.files_open);
    click(&mut app, 1292.);
    assert!(matches!(app.sess.dialog.take(), Some(Dialog::Settings(_))));
    click(&mut app, 1261.);
    assert!(matches!(app.sess.dialog.take(), Some(Dialog::Settings(_))));
    assert_eq!(app.sess.notice, "请先设置主密码");
}
