use super::*;

pub struct Form {
    index: Option<usize>,
    host: Host,
    port: String,
    auth: usize,
    error: String,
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
            reset = self.sess.host == Some(i) && (changed || old.user != h.user);
            *old = h.clone();
        } else {
            cfg.hosts.push(h.clone());
        }
        vault.save(cfg, None)?;
        if reset {
            self.sess = Session::default();
        }
        self.filter.clear();
        self.notice.clear();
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
        let new = self.index.is_none();
        dialogs::window(ctx, id, 22).show(ctx, |ui| {
            ui.set_width(474.);
            close |= dialogs::heading(ui, "server", if new { "新建主机" } else { "编辑主机" });
            ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 232.).max(200.))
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
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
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
            });
        });
        if let Some(connect) = save {
            let Some(port) = self.port.trim().parse::<u16>().ok().filter(|p| *p > 0) else {
                self.error = "端口应为 1 到 65535 之间的整数".into();
                return false;
            };
            self.host.port = port;
            match app.persist_host(&mut self.host.clone(), self.auth, self.index) {
                Ok(i) => {
                    if connect {
                        if app.sess.conn.is_some() {
                            app.dialog = Some(Dialog::Switch(i));
                        } else {
                            app.connect(i);
                        }
                    }
                    close = true;
                }
                Err(e) => self.error = e.to_string(),
            }
        }
        close
    }
}
