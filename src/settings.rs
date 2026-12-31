use super::*;
use crate::ai::Access;
use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    Display,
    Theme,
    Model,
    Access,
    Security,
    Mcp,
}
impl Page {
    fn info(self) -> (&'static str, &'static str) {
        match self {
            Self::Display => ("terminal", "终端显示"),
            Self::Theme => ("monitor", "终端主题"),
            Self::Model => ("server", "模型服务"),
            Self::Access => ("shield-check", "命令权限"),
            Self::Security => ("lock", "密码与锁定"),
            Self::Mcp => ("link", "MCP 服务"),
        }
    }
}

pub struct Settings {
    pub page: Page,
    model: Model,
    input_tokens: String,
    output_tokens: String,
    minutes: u32,
    font: u8,
    prompt: prompt::Options,
    mcp: mcp::Config,
    copied: Option<Instant>,
    current: Zeroizing<String>,
    new_password: Zeroizing<String>,
    confirm: Zeroizing<String>,
    error: String,
}

fn pane(ui: &mut Ui, rect: Rect, id: impl std::hash::Hash + std::fmt::Debug) -> Ui {
    ui.new_child(
        UiBuilder::new()
            .id_salt(id)
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    )
}
fn caption(ui: &mut Ui, s: &str) {
    ui.label(RichText::new(s).size(13.).color(MUTED));
}
fn input(ui: &mut Ui, title: &str, value: &mut String, hint: &str, secret: bool) {
    ui.horizontal(|ui| {
        ui.add_sized([88., 34.], Label::new(title).halign(Align::Min));
        let frame = Frame::new()
            .fill(BG)
            .inner_margin(Margin::symmetric(10, 8))
            .corner_radius(5.)
            .stroke(Stroke::new(1., BORDER));
        let edit = ui
            .add(
                TextEdit::singleline(value)
                    .id_salt(title)
                    .hint_text(hint)
                    .password(secret)
                    .frame(frame)
                    .desired_width(f32::INFINITY),
            )
            .paste_on_right_click();
        if edit.has_focus() {
            ui.painter()
                .rect_stroke(edit.rect, 5., Stroke::new(1., ACCENT), StrokeKind::Inside);
        }
    });
}
fn switch(ui: &mut Ui, on: &mut bool) {
    let (r, response) = ui.allocate_exact_size(vec2(36., 20.), Sense::click());
    if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        *on = !*on;
    }
    ui.painter()
        .rect_filled(r, 10., if *on { ACCENT } else { BORDER });
    ui.painter().circle_filled(
        pos2(
            if *on { r.right() - 10. } else { r.left() + 10. },
            r.center().y,
        ),
        7.,
        if *on { BG } else { INK },
    );
}
fn parse_tokens(value: &str, label: &str) -> anyhow::Result<Option<u32>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let n = value
        .parse::<u32>()
        .ok()
        .filter(|n| *n > 0 && value.bytes().all(|b| b.is_ascii_digit()));
    n.map(Some)
        .ok_or_else(|| anyhow::anyhow!("{label}请填写正整数，或留空使用自动设置"))
}
impl Settings {
    pub fn new(page: Page, config: &vault::Config) -> Self {
        let model = config.model.clone();
        Self {
            page,
            input_tokens: model
                .input_tokens
                .map(|n| n.to_string())
                .unwrap_or_default(),
            output_tokens: model
                .output_tokens
                .map(|n| n.to_string())
                .unwrap_or_default(),
            model,
            minutes: config.idle_minutes,
            font: config.terminal_size(),
            prompt: config.prompt,
            mcp: config.mcp.clone(),
            copied: None,
            current: Default::default(),
            new_password: Default::default(),
            confirm: Default::default(),
            error: String::new(),
        }
    }
    fn save(&mut self, vault: &mut Vault, path: &std::path::Path) -> anyhow::Result<()> {
        let limits = parse_tokens(&self.input_tokens, "输入上下文").and_then(|input| {
            parse_tokens(&self.output_tokens, "输出上下文").map(|output| (input, output))
        });
        let (input, output) = limits.inspect_err(|_| self.page = Page::Model)?;
        self.model.input_tokens = input;
        self.model.output_tokens = output;
        let m = &self.model;
        if (!m.url.is_empty() || !m.name.is_empty() || !m.key.is_empty())
            && let Err(e) = ai::endpoint(m)
        {
            self.page = Page::Model;
            return Err(e);
        }
        if self.new_password != self.confirm {
            self.page = Page::Security;
            anyhow::bail!("两次输入的主密码不一致")
        }
        if !self.new_password.is_empty()
            && vault.protected()
            && let Err(e) = Vault::load(path, Some(&self.current))
        {
            self.page = Page::Security;
            return Err(e);
        }
        if self.minutes != 0 && !vault.protected() && self.new_password.is_empty() {
            self.page = Page::Security;
            anyhow::bail!("请先设置主密码，或关闭自动锁定")
        }
        let mut cfg = vault.config.clone();
        cfg.model = self.model.clone();
        cfg.idle_minutes = self.minutes;
        cfg.font_size = self.font;
        cfg.prompt = self.prompt;
        cfg.mcp = self.mcp.clone();
        vault.save(
            cfg,
            (!self.new_password.is_empty()).then_some(self.new_password.as_str()),
        )
    }
    fn navigation(&mut self, ui: &mut Ui) {
        ui.add_space(7.);
        ui.horizontal(|ui| {
            ui.add_space(5.);
            icons::mark(ui, "settings", 19., MUTED);
            ui.label(RichText::new("设置").size(18.).strong());
        });
        ui.add_space(14.);
        ui.spacing_mut().item_spacing.y = 4.;
        for page in [
            Page::Display,
            Page::Theme,
            Page::Model,
            Page::Access,
            Page::Mcp,
            Page::Security,
        ] {
            let (icon, title) = page.info();
            let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 39.), Sense::click());
            if r.clicked() {
                self.page = page;
                self.error.clear();
            }
            let selected = self.page == page;
            if selected || r.hovered() {
                ui.painter()
                    .rect_filled(rect, 5., if selected { SELECTED } else { BORDER });
            }
            let center = rect.left_center();
            icons::draw(
                ui.painter(),
                icon,
                center + vec2(21., 0.),
                17.,
                if selected { ACCENT } else { MUTED },
            );
            ui.painter().text(
                center + vec2(40., 0.),
                Align2::LEFT_CENTER,
                title,
                FontId::proportional(14.),
                if selected { ACCENT } else { INK },
            );
            r.on_hover_cursor(CursorIcon::PointingHand);
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.label(
                RichText::new("  Kubai Icons  ·  MIT")
                    .size(11.)
                    .color(MUTED),
            )
            .on_hover_text(icons::LICENSE);
            ui.label(
                RichText::new("  JetBrains Mono  ·  OFL")
                    .size(11.)
                    .color(MUTED),
            )
            .on_hover_text(include_str!("../assets/fonts/OFL.txt"));
        });
    }
    fn display(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label("终端字号");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.link("恢复默认").clicked() {
                    self.font = 14;
                }
            });
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().slider_width = ui.available_width() - 74.;
            ui.add(Slider::new(&mut self.font, 10..=28).show_value(false));
            ui.add_sized(
                [60., 30.],
                DragValue::new(&mut self.font).range(10..=28).suffix(" 号"),
            );
        });
        let size = self.font as f32;
        let reply = markdown::reply_size(size);
        caption(
            ui,
            &format!("模型回答始终比终端小一号，当前为 {reply} 号。"),
        );
        ui.add_space(8.);
        ui.horizontal(|ui| {
            ui.label("实时预览");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                caption(ui, "JetBrains Mono Regular");
            });
        });
        Frame::new()
            .fill(BG)
            .inner_margin(16)
            .corner_radius(6.)
            .stroke(Stroke::new(1., BORDER))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 3.;
                markdown::shell(
                    ui,
                    "dev@host:~$ ls -1\nbuild_01.log",
                    size,
                    &Default::default(),
                );
                markdown::assistant(
                    ui,
                    "日志文件是 \u{60}build_01.log\u{60}。",
                    None,
                    size,
                    false,
                    &Default::default(),
                );
            });
    }
    fn model(&mut self, ui: &mut Ui) {
        caption(
            ui,
            "回车提问会直接发送近期终端输出和所选附件，请使用可信的模型服务。",
        );
        ui.add_space(4.);
        input(
            ui,
            "模型地址",
            &mut self.model.url,
            "https://example.com/v1",
            false,
        );
        input(ui, "模型名称", &mut self.model.name, "输入模型 ID", false);
        input(ui, "API Key", &mut self.model.key, "本地服务可留空", true);
        ui.add_space(5.);
        ui.separator();
        input(
            ui,
            "输入上下文",
            &mut self.input_tokens,
            "自动 · 根据模型窗口分配",
            false,
        );
        input(
            ui,
            "输出上下文",
            &mut self.output_tokens,
            "自动 · 使用服务端默认值",
            false,
        );
        caption(
            ui,
            "单位为 token，两项可分别留空。输入包含问题、系统提示、终端记录和附件。",
        );
        caption(
            ui,
            "超限时优先保留问题和最新输出。无法识别的模型使用估算值。",
        );
    }
    fn access(&mut self, ui: &mut Ui) {
        caption(ui, "适用于所有主机。模型命令在当前终端执行。");
        ui.add_space(3.);
        for a in Access::OPTIONS {
            let desc = a.description();
            let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 72.), Sense::click());
            if r.clicked() {
                self.model.access = a;
            }
            let sel = self.model.access == a;
            let pen = ui.painter();
            pen.rect_filled(
                rect,
                6.,
                if sel {
                    SELECTED
                } else if r.hovered() {
                    BORDER
                } else {
                    BG
                },
            );
            let start = rect.min + vec2(21., 22.);
            pen.circle_stroke(
                start,
                7.,
                Stroke::new(1.4, if sel { ACCENT } else { MUTED }),
            );
            if sel {
                pen.circle_filled(start, 4., ACCENT);
            }
            pen.text(
                start + vec2(20., 0.),
                Align2::LEFT_CENTER,
                a.label(),
                FontId::proportional(15.),
                if sel { ACCENT } else { INK },
            );
            pen.text(
                start + vec2(20., 26.),
                Align2::LEFT_CENTER,
                desc,
                FontId::proportional(13.),
                if a == Access::Full { WARN } else { MUTED },
            );
            r.on_hover_cursor(CursorIcon::PointingHand);
        }
        caption(ui, "每轮最多执行 5 条命令，执行结果将自动发回模型。");
    }
    fn mcp(&mut self, ui: &mut Ui, bridge: &mcp::Bridge, saved: &mcp::Config) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("本机 MCP 服务").strong());
            let (label, color) = if &self.mcp != saved {
                ("待保存", WARN)
            } else if bridge.running() {
                ("运行中", Color32::from_rgb(101, 194, 140))
            } else if !bridge.error.is_empty() {
                ("启动失败", WARN)
            } else {
                ("已关闭", MUTED)
            };
            ui.label(RichText::new(label).size(12.).color(color));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                switch(ui, &mut self.mcp.enabled)
            });
        });
        if self.mcp.enabled && self.mcp.token.is_empty() {
            self.mcp.rotate();
        }
        caption(
            ui,
            "授权客户端可读取主机、标签、终端文字及截图，并列出远程目录。锁屏时暂停服务。",
        );
        if !bridge.error.is_empty() && self.mcp.enabled {
            ui.colored_label(WARN, &bridge.error);
        }
        ui.add_enabled_ui(self.mcp.enabled,|ui| {
            dialogs::inset().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label("端口");
                    ui.add(DragValue::new(&mut self.mcp.port).range(1024..=65535).speed(1.));
                    ui.add_space(4.);
                    ui.label(RichText::new(self.mcp.url()).monospace().color(ACCENT));
                });
                ui.horizontal(|ui| {
                    if ui.button("复制客户端配置").clicked(){
                        ui.ctx().copy_text(self.mcp.client_json());
                        self.copied=Some(Instant::now());
                    }
                    if ui.button("复制令牌").clicked(){
                        ui.ctx().copy_text(self.mcp.token.clone());
                        self.copied=Some(Instant::now());
                    }
                    if self.copied.is_some_and(|t|t.elapsed()<Duration::from_secs(2)){
                        ui.colored_label(ACCENT,"已复制");
                        ui.ctx().request_repaint_after(Duration::from_secs(2));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui|{
                        if ui.button("重置令牌").clicked() {
                            self.mcp.rotate();
                            self.copied=None;
                        }
                    });
                });
            });
            caption(ui,"使用 Streamable HTTP。配置含访问令牌，请仅交给可信客户端。更改后保存生效。");
            ui.separator();
            ui.horizontal(|ui|{
                ui.label("允许直接上传和下载");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui|switch(ui,&mut self.mcp.transfers));
            });
            ui.label(RichText::new("持有令牌的客户端可直接上传本机文件或文件夹、下载远程文件，无需逐次确认。不会覆盖同名文件。").color(WARN).size(13.));
        });
    }

    fn security(&mut self, ui: &mut Ui, protected: bool) {
        if protected {
            input(
                ui,
                "当前主密码",
                &mut self.current,
                "修改主密码时填写",
                true,
            );
        } else {
            ui.colored_label(
                WARN,
                "未设置主密码，主机信息、API Key 和 MCP 令牌将以明文保存。",
            );
        }
        input(ui, "新主密码", &mut self.new_password, "留空保持不变", true);
        input(ui, "确认密码", &mut self.confirm, "再次输入新主密码", true);
        caption(
            ui,
            "设置后每次启动都需解锁。请妥善保管主密码，遗失后无法找回。",
        );
        ui.add_space(4.);
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("自动锁定");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut on = self.minutes > 0;
                ui.add_enabled_ui(on || protected || !self.new_password.is_empty(), |ui| {
                    switch(ui, &mut on)
                });
                if on {
                    if self.minutes == 0 {
                        self.minutes = 10;
                    }
                    ui.add(
                        DragValue::new(&mut self.minutes)
                            .range(1..=1440)
                            .suffix(" 分钟"),
                    );
                } else {
                    self.minutes = 0;
                }
            });
        });
        caption(
            ui,
            "锁定后保留连接、终端记录和未保存的编辑。可随时按 Ctrl + Shift + L 锁定。",
        );
    }

    pub fn show(&mut self, ctx: &Context, app: &mut App) -> bool {
        let mut close = false;
        let id = Id::unique("settings");
        dialogs::window(ctx, id, 0).show(ctx, |ui| {
            let (body, _) = ui.allocate_exact_size(vec2(758., 496.), Sense::hover());
            let split = body.left() + 181.;
            let sidebar = Rect::from_min_max(body.min, pos2(split, body.bottom()));
            let corner = CornerRadius {
                nw: 10,
                sw: 10,
                ne: 0,
                se: 0,
            };
            ui.painter().rect_filled(sidebar, corner, BG);
            ui.painter()
                .vline(split, body.y_range(), Stroke::new(1., BORDER));
            self.navigation(&mut pane(ui, sidebar.shrink(13.), "navigation"));
            let left = split + 27.;
            let right = body.right() - 27.;
            let top = body.top();
            let mut title = pane(
                ui,
                Rect::from_min_max(pos2(left, top + 19.), pos2(right, top + 50.)),
                "title",
            );
            let (icon, label) = self.page.info();
            close |= dialogs::heading(&mut title, icon, label);
            let y = body.bottom() - 68.;
            let mut content = pane(
                ui,
                Rect::from_min_max(pos2(left, top + 72.), pos2(right, y - 10.)),
                self.page,
            );
            ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(&mut content, |ui| {
                    ui.spacing_mut().item_spacing.y = 11.;
                    match self.page {
                        Page::Display => self.display(ui),
                        Page::Theme => self.themes(ui),
                        Page::Model => self.model(ui),
                        Page::Access => self.access(ui),
                        Page::Mcp => {
                            self.mcp(ui, &app.mcp, &app.vault.as_ref().unwrap().config.mcp)
                        }
                        Page::Security => {
                            self.security(ui, app.vault.as_ref().unwrap().protected())
                        }
                    }
                });
            ui.painter()
                .hline(split..=body.right(), y, Stroke::new(1., BORDER));
            let mut footer = pane(
                ui,
                Rect::from_min_max(pos2(left, y), pos2(right, body.bottom())),
                "footer",
            );
            footer.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_sized(
                        [103., 34.],
                        Button::new(RichText::new("保存设置").color(BG).strong()).fill(ACCENT),
                    )
                    .clicked()
                {
                    match self.save(app.vault.as_mut().unwrap(), &app.store) {
                        Ok(()) => {
                            app.last = Instant::now();
                            ctx.request_repaint();
                            close = true;
                        }
                        Err(e) => self.error = format!("{e:#}"),
                    }
                }
                if ui.add_sized([74., 34.], Button::new("取消")).clicked() {
                    close = true;
                }
                let msg = if self.error.is_empty() {
                    &app.sess.notice
                } else {
                    &self.error
                };
                if !msg.is_empty() {
                    ui.add(Label::new(RichText::new(msg).size(13.).color(WARN)).truncate())
                        .on_hover_text(msg);
                }
            });
        });
        if close || ctx.input(|i| i.key_pressed(Key::Escape)) {
            app.sess.notice.clear();
            true
        } else {
            false
        }
    }
}

#[test]
fn settings_navigation_and_save() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("test.json");
    let mut app = App::new(path.clone());
    let ctx = Context::default();
    theme(&ctx);
    app.settings(Page::Display);
    let draw = |app: &mut App, events| {
        let mut out = ctx.run_ui(
            RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1320., 820.))),
                ..Default::default()
            },
            |ui| {
                app.panels(ui);
                app.modal(ui.ctx());
            },
        );
        out.textures_delta.clear();
    };
    let click = |app: &mut App, pos| {
        for pressed in [true, false] {
            draw(
                app,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
    };
    for _ in 0..4 {
        draw(&mut app, vec![]);
    }
    ctx.fonts_mut(|fonts| {
        let font = FontId::monospace(14.);
        let width = fonts.glyph_width(&font, 'M');
        assert!(width > 0.);
        for c in "ilW0O1{}[] ".chars() {
            assert_eq!(fonts.glyph_width(&font, c), width);
        }
    });
    click(&mut app, pos2(810., 288.));
    click(&mut app, pos2(352., 380.));
    let Some(Dialog::Settings(s)) = &app.sess.dialog else {
        panic!("settings closed")
    };
    assert_eq!(s.page, Page::Access);
    let size = s.font;
    assert!(size > 14);
    click(&mut app, pos2(573., 369.));
    click(&mut app, pos2(953., 620.));
    assert!(app.sess.dialog.is_none());
    let cfg = Vault::load(&path, None)?.unwrap().config;
    assert_eq!(cfg.font_size, size);
    assert!(cfg.model.access == Access::Auto);
    Ok(())
}

#[test]
fn context_preferences_round_trip() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("config.json");
    let mut app = App::new(path.clone());
    let vault = app.vault.as_mut().unwrap();
    let mut draft = Settings::new(Page::Model, &vault.config);
    for bad in ["-1", "0", "3.14", "+4", "4294967296"] {
        draft.input_tokens = bad.into();
        assert!(draft.save(vault, &path).is_err());
    }
    draft.input_tokens = " 32768 ".into();
    draft.output_tokens = "4096".into();
    draft.save(vault, &path)?;
    let mut v = Vault::load(&path, None)?.unwrap();
    let mut draft = Settings::new(Page::Model, &v.config);
    assert_eq!(draft.input_tokens, "32768");
    assert_eq!(draft.output_tokens, "4096");
    draft.input_tokens.clear();
    draft.output_tokens = " ".into();
    draft.save(&mut v, &path)?;
    let cfg = Vault::load(&path, None)?.unwrap().config;
    assert_eq!(
        (cfg.model.input_tokens, cfg.model.output_tokens),
        (None, None)
    );
    let old: Model = serde_json::from_str(r#"{"name":"demo","key":"","url":"","limit":12000}"#)?;
    assert_eq!((old.input_tokens, old.output_tokens), (None, None));
    Ok(())
}

impl Settings {
    fn themes(&mut self, ui: &mut Ui) {
        use prompt::{Metrics, Project, Prompt, Style};
        let options = &mut self.prompt;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            let width = (ui.available_width() - 18.) / 4.;
            for style in Style::ALL {
                let active = style == options.style;
                let btn = Button::new(RichText::new(style.label()).color(if active {
                    ACCENT
                } else {
                    INK
                }))
                .fill(if active { SELECTED } else { BG })
                .corner_radius(5.)
                .stroke(Stroke::new(1., if active { ACCENT } else { BORDER }));
                if ui.add_sized([width, 35.], btn).clicked() {
                    options.style = style;
                }
            }
        });
        let size = self.font as f32;
        let line = (size * 1.47).ceil();
        dialogs::inset().inner_margin(15).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                caption(ui, "实时预览");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    caption(ui, "示例数据")
                });
            });
            let (rect, _) = ui.allocate_exact_size(
                vec2(ui.available_width(), (line * 2.).max(54.)),
                Sense::hover(),
            );
            let p = ui.painter_at(rect);
            let y = rect.center().y - options.rows() as f32 * line / 2.;
            let pt = if !options.styled() {
                let r = p.text(
                    pos2(rect.left(), y),
                    Align2::LEFT_TOP,
                    "dev@node:~/app$ ",
                    FontId::monospace(size),
                    ACCENT,
                );
                r.right_top()
            } else {
                let metrics = Metrics {
                    exit: Some(0),
                    project: Project {
                        branch: "main".into(),
                        changed: true,
                        version: "Node 22".into(),
                    },
                };
                options.paint(
                    &p,
                    Rect::from_min_max(pos2(rect.left(), y), rect.max),
                    size,
                    line,
                    &Prompt::parse("dev@node:~/app$ ").unwrap(),
                    &metrics,
                )
            };
            let x = p
                .text(
                    pt,
                    Align2::LEFT_TOP,
                    "git",
                    FontId::monospace(size),
                    Color32::from_rgb(111, 232, 176),
                )
                .right();
            if options.suggest && options.styled() {
                p.text(
                    pos2(x, pt.y),
                    Align2::LEFT_TOP,
                    " status",
                    FontId::monospace(size),
                    MUTED,
                );
            }
            p.vline(x + 1., pt.y..=pt.y + size + 3., Stroke::new(1.5, ACCENT));
        });
        let enabled = options.styled();
        ui.add_enabled_ui(enabled, |ui| {
            ui.horizontal(|ui| {
                ui.label("提示符配色");
                ui.add_space(4.);
                for rgb in prompt::COLORS {
                    let color = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                    let (r, res) = ui.allocate_exact_size(vec2(24., 26.), Sense::click());
                    if res.clicked() {
                        options.accent = rgb;
                    }
                    ui.painter().circle_filled(r.center(), 8., color);
                    if options.accent == rgb || res.hovered() {
                        ui.painter()
                            .circle_stroke(r.center(), 11., Stroke::new(1.3, color));
                    }
                    res.on_hover_cursor(CursorIcon::PointingHand);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.link("恢复默认").clicked() {
                        *options = prompt::Options {
                            style: options.style,
                            ..Default::default()
                        };
                    }
                });
            });
            ui.separator();
            ui.columns(2, |cols| {
                for (col, label, on) in [
                    (0, "显示用户和主机", &mut options.identity),
                    (1, "显示命令状态", &mut options.show_status),
                    (0, "历史建议  ·  → 补全", &mut options.suggest),
                    (1, "Git 与项目版本", &mut options.project),
                ] {
                    cols[col].horizontal(|ui| {
                        ui.label(label);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_space(8.);
                            switch(ui, on);
                        });
                    });
                }
            });
        });
        caption(
            ui,
            if !enabled {
                "保留远端提示符。选择其他主题可自定义样式，无须安装插件或修改 Shell。"
            } else if options.project {
                "通过独立 SSH 通道查询 Git 和项目版本文件。星号表示有未提交的修改。"
            } else {
                "主题仅在本机绘制。远端提供退出码时可显示命令状态，交互程序保留原样。"
            },
        );
    }
}

#[test]
fn theme_draft_roundtrip() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("vault.json");
    let mut app = App::new(path.clone());
    let vault = app.vault.as_mut().unwrap();
    let mut draft = Settings::new(Page::Theme, &vault.config);
    assert_eq!(draft.prompt.style, prompt::Style::Native);
    draft.prompt.style = prompt::Style::Powerline;
    draft.prompt.accent = prompt::COLORS[3];
    draft.prompt.project = true;
    draft.prompt.identity = false;
    assert_eq!(vault.config.prompt.style, prompt::Style::Native);
    draft.save(vault, &path)?;
    assert_eq!(
        Vault::load(&path, None)?.unwrap().config.prompt,
        draft.prompt
    );
    let mut old = serde_json::to_value(&vault.config)?;
    let mut legacy = old["prompt"].clone();
    legacy.as_object_mut().unwrap().remove("show_status");
    legacy["timing"] = false.into();
    assert!(!serde_json::from_value::<prompt::Options>(legacy)?.show_status);
    old.as_object_mut().unwrap().remove("prompt");
    assert_eq!(
        serde_json::from_value::<vault::Config>(old)?.prompt,
        prompt::Options::default()
    );
    Ok(())
}
