use super::*;

pub struct Form {
    index: Option<usize>,
    host: Host,
    port: String,
    auth: usize,
    error: String,
}

// SSH uses the fields below. The local choice has no credentials or saved host.
pub(super) fn connection_type(ui: &mut Ui) -> bool {
    let width = (ui.available_width() - 4.) / 2.;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.;
        let mut local = false;
        for (icon, label, ssh) in [
            ("server", "SSH 主机", true),
            ("terminal", "本地终端", false),
        ] {
            let color = if ssh { ACCENT } else { INK };
            let text = ui.painter().layout_no_wrap(
                label.into(),
                TextStyle::Button.resolve(ui.style()),
                color,
            );
            let (rect, r) = ui.allocate_exact_size(
                vec2(width, 34.),
                if ssh { Sense::hover() } else { Sense::click() },
            );
            let fill = if ssh {
                SELECTED
            } else if r.hovered() {
                BORDER
            } else {
                icons::HEADER_FILL
            };
            ui.painter().rect_filled(rect, 5., fill);
            let x = rect.center().x - (text.size().x + 23.) / 2.;
            icons::draw(
                ui.painter(),
                icon,
                pos2(x + 8., rect.center().y),
                16.,
                color,
            );
            ui.painter().galley(
                pos2(x + 23., rect.center().y - text.size().y / 2.),
                text,
                color,
            );
            if !ssh {
                local = r
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text("打开本地终端  Ctrl+Shift+T")
                    .clicked();
            }
        }
        local
    })
    .inner
}

pub fn form(index: Option<usize>, host: Host) -> Dialog {
    let auth = if !host.certificate.is_empty() {
        2
    } else if !host.keyfile.is_empty() {
        1
    } else {
        0
    };
    Dialog::Host(Box::new(Form {
        index,
        auth,
        port: host.port.to_string(),
        host,
        error: String::new(),
    }))
}

impl App {
    pub fn persist_host(
        &mut self,
        h: &mut Host,
        auth: usize,
        index: Option<usize>,
    ) -> anyhow::Result<usize> {
        h.addr = h.addr.trim().into();
        h.user = h.user.trim().into();
        anyhow::ensure!(
            !h.addr.is_empty() && !h.user.is_empty(),
            "请填写主机地址和用户名"
        );
        anyhow::ensure!(auth == 0 || !h.keyfile.trim().is_empty(), "请选择本地私钥");
        anyhow::ensure!(
            auth != 2 || !h.certificate.trim().is_empty(),
            "请选择 OpenSSH 用户证书"
        );
        if auth == 0 {
            h.keyfile.clear();
        }
        if auth != 2 {
            h.certificate.clear();
        }
        if h.name.trim().is_empty() {
            h.name = h.addr.clone();
        }
        let vault = self.vault.as_mut().unwrap();
        let mut cfg = vault.config.clone();
        let i = index.unwrap_or(cfg.hosts.len());
        let mut reset = false;
        if let Some(old) = cfg.hosts.get_mut(i) {
            let changed = old.addr != h.addr || old.port != h.port;
            if changed {
                h.pin.clear();
            }
            reset = changed || old.user != h.user;
            *old = h.clone();
        } else {
            cfg.hosts.push(h.clone());
        }
        vault.save(cfg, None)?;
        if reset {
            self.close_host_tabs(i);
        }
        self.filter.clear();
        self.sess.notice.clear();
        Ok(i)
    }
}
fn edit(ui: &mut Ui, value: &mut String, hint: &str, secret: bool) {
    let r = ui
        .add(
            TextEdit::singleline(value)
                .id_salt(hint)
                .hint_text(hint)
                .password(secret)
                .desired_width(f32::INFINITY)
                .frame(
                    Frame::new()
                        .fill(BG)
                        .corner_radius(5.)
                        .inner_margin(Margin::symmetric(10, 8))
                        .stroke(Stroke::new(1., BORDER)),
                ),
        )
        .paste_on_right_click();
    if r.has_focus() {
        ui.painter()
            .rect_stroke(r.rect, 5., Stroke::new(1., ACCENT), StrokeKind::Inside);
    }
}
fn local_path(ui: &mut Ui, value: &mut String, label: &str, hint: &str) {
    ui.label(label);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if icons::tool(ui, "folder", "浏览本地文件")
                && let Some(p) = rfd::FileDialog::new().pick_file()
            {
                *value = p.to_string_lossy().into_owned();
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                edit(ui, value, hint, false)
            });
        });
    });
}
impl Form {
    fn fields(&mut self, ui: &mut Ui) {
        let h = &mut self.host;
        let w = ui.available_width();
        ui.spacing_mut().item_spacing = vec2(12., 6.);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(w - 108.);
                ui.label("主机地址");
                edit(ui, &mut h.addr, "IP 地址或域名", false);
            });
            ui.vertical(|ui| {
                ui.set_width(96.);
                ui.label("端口");
                edit(ui, &mut self.port, "22", false);
            });
        });
        ui.add_space(3.);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width((w - 12.) / 2.);
                ui.label("用户名");
                edit(ui, &mut h.user, "SSH 登录用户", false);
            });
            ui.vertical(|ui| {
                ui.set_width((w - 12.) / 2.);
                ui.label("主机名称");
                edit(ui, &mut h.name, "可选，默认使用地址", false);
            });
        });
        ui.add_space(7.);
        ui.label("身份验证");
        Frame::new()
            .fill(BG)
            .inner_margin(3)
            .corner_radius(6.)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.;
                    for (i, name) in ["密码", "私钥", "OpenSSH 证书"].iter().enumerate() {
                        let selected = i == self.auth;
                        let button = Button::new(RichText::new(*name).color(if selected {
                            ACCENT
                        } else {
                            MUTED
                        }))
                        .fill(if selected { SELECTED } else { BG })
                        .stroke(Stroke::NONE);
                        if ui.add_sized([(w - 12.) / 3., 31.], button).clicked() && !selected {
                            if i == 0 || self.auth == 0 {
                                h.password.zeroize();
                            }
                            self.auth = i;
                            self.error.clear();
                            ui.ctx().request_discard("recenter the resized host form");
                        }
                    }
                });
            });
        ui.add_space(3.);
        if self.auth > 0 {
            local_path(ui, &mut h.keyfile, "本地私钥", "选择私钥文件");
        }
        if self.auth == 2 {
            local_path(ui, &mut h.certificate, "用户证书", "选择对应的 *-cert.pub");
        }
        edit(
            ui,
            &mut h.password,
            if self.auth == 0 {
                "输入登录密码"
            } else {
                "私钥口令（可选）"
            },
            true,
        );
        if !h.pin.is_empty() {
            ui.add(Label::new(RichText::new(&h.pin).monospace().size(12.).color(MUTED)).truncate())
                .on_hover_text(&h.pin);
        }
    }
    pub fn show(&mut self, ctx: &Context, app: &mut App) -> bool {
        let id = Id::unique("host-form");
        let mut close = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let mut save = None;
        let mut local = false;
        let new = self.index.is_none();
        dialogs::window(ctx, id, 22).show(ctx, |ui| {
            ui.set_width(474.);
            close |= dialogs::heading(ui, "server", if new { "新建主机" } else { "编辑主机" });
            if new {
                local = connection_type(ui);
            }
            ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - if new { 266. } else { 232. }).max(200.))
                .show(ui, |ui| {
                    ui.set_width(474.);
                    self.fields(ui);
                });
            let protected = app.vault.as_ref().unwrap().protected();
            ui.horizontal(|ui| {
                icons::mark(
                    ui,
                    if protected { "shield-check" } else { "lock" },
                    15.,
                    MUTED,
                );
                let (txt, color) = if !self.error.is_empty() {
                    (self.error.as_str(), WARN)
                } else if protected {
                    ("主密码保护已开启", MUTED)
                } else {
                    ("未启用主密码，凭据将以明文保存", MUTED)
                };
                ui.add(Label::new(RichText::new(txt).color(color).size(13.)).truncate())
                    .on_hover_text(txt);
            });
            ui.separator();
            // Only the button row belongs to the footer. Filling the previous
            // modal's remaining height would prevent a shorter form shrinking.
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), 36.),
                Layout::right_to_left(Align::Center),
                |ui| {
                    if panels::primary(
                        ui,
                        if new {
                            "保存并连接"
                        } else {
                            "保存修改"
                        },
                    ) {
                        save = Some(new);
                    }
                    if new && ui.add_sized([88., 36.], Button::new("仅保存")).clicked() {
                        save = Some(false);
                    }
                    if ui
                        .add_sized([72., 36.], Button::new("取消").frame(false))
                        .clicked()
                    {
                        close = true;
                    }
                },
            );
        });
        if local && !close {
            ctx.memory_mut(|m| m.stop_text_input());
            app.search_active = false;
            app.open_tab(None);
            ctx.request_repaint();
            return true;
        }
        if let Some(connect) = save {
            let Some(port) = self.port.trim().parse::<u16>().ok().filter(|p| *p > 0) else {
                self.error = "端口应为 1 到 65535 之间的整数".into();
                return false;
            };
            self.host.port = port;
            match app.persist_host(&mut self.host.clone(), self.auth, self.index) {
                Ok(i) => {
                    if connect {
                        app.connect(i);
                    }
                    close = true;
                }
                Err(e) => self.error = e.to_string(),
            }
        }
        close
    }
}

#[test]
fn auth_switch_restores_form_height() {
    let ctx = Context::default();
    theme(&ctx);
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().join("config.json"));
    let Dialog::Host(mut form) = form(None, Host::default()) else {
        unreachable!()
    };
    for height in [820., 660.] {
        let mut measure = |auth| {
            let mut pos = Pos2::ZERO;
            for pass in 0..6 {
                let events = if matches!(pass, 2 | 3) {
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed: pass == 2,
                            modifiers: Modifiers::NONE,
                        },
                    ]
                } else {
                    vec![]
                };
                let mut out = ctx.run_ui(
                    RawInput {
                        events,
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(990., height))),
                        ..Default::default()
                    },
                    |_| {
                        assert!(!form.show(&ctx, &mut app));
                    },
                );
                if pass == 1 {
                    let label = ["密码", "私钥", "OpenSSH 证书"][auth];
                    pos = out
                        .shapes
                        .iter()
                        .find_map(|s| match &s.shape {
                            Shape::Text(t) if t.galley.job.text == label => {
                                Some(t.pos + 0.5 * t.galley.size())
                            }
                            _ => None,
                        })
                        .expect("authentication button");
                }
                out.textures_delta.clear();
            }
            assert_eq!(form.auth, auth);
            let rect = ctx
                .memory(|m| m.area_rect(Id::unique("host-form")))
                .unwrap();
            assert!(
                (rect.center().y - height / 2.).abs() <= 1. && rect.height() <= height,
                "{rect:?}"
            );
            rect.height()
        };
        let sizes = [0, 1, 2, 1, 0].map(&mut measure);
        assert!(sizes[0] < sizes[1] && sizes[1] < sizes[2], "{sizes:?}");
        assert_eq!(sizes[1], sizes[3], "{sizes:?}");
        assert_eq!(sizes[0], sizes[4], "{sizes:?}");
    }
}

#[tokio::test]
async fn local_choice_bypasses_ssh_and_opens_a_closable_tab() {
    let ctx = Context::default();
    theme(&ctx);
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().join("config.json"));
    app.sess.dialog = Some(form(None, Host::default()));
    let mut pos = Pos2::ZERO;
    for pass in 0..4 {
        let events = if pass >= 2 {
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: pass == 2,
                    modifiers: Modifiers::NONE,
                },
            ]
        } else {
            vec![]
        };
        let mut out = ctx.run_ui(
            RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(990., 660.))),
                ..Default::default()
            },
            |_| app.modal(&ctx),
        );
        if pass == 1 {
            pos = out
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    Shape::Text(t) if t.galley.job.text == "本地终端" => {
                        Some(t.pos + 0.5 * t.galley.size())
                    }
                    _ => None,
                })
                .unwrap();
        }
        out.textures_delta.clear();
    }
    assert!(app.sess.local.is_some() && app.sess.conn.is_some() && app.sess.dialog.is_none());
    assert!(app.vault.as_ref().unwrap().config.hosts.is_empty());
    app.close_tab(app.sess.tab);
    assert!(!app.sess.has_tab());
}
