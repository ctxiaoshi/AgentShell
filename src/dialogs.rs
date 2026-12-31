use super::*;
use panels::primary;
pub(super) fn window(ctx: &Context, id: Id, margin: i8) -> Modal {
    Modal::new(id)
        .area(Modal::default_area(id).fade_in(false))
        .frame(
            Frame::popup(&ctx.global_style())
                .fill(PANEL)
                .stroke(Stroke::new(1., BORDER))
                .inner_margin(margin)
                .corner_radius(10.),
        )
}
pub(super) fn heading(ui: &mut Ui, icon: &str, title: &str) -> bool {
    let mut close = false;
    ui.horizontal(|ui| {
        icons::mark(ui, icon, 21., if icon == "trash" { WARN } else { ACCENT });
        ui.label(RichText::new(title).size(19.).strong());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            close = icons::tool(ui, "x", "关闭")
        });
    });
    ui.separator();
    close
}
pub(super) fn inset() -> Frame {
    Frame::new()
        .fill(BG)
        .corner_radius(6.)
        .stroke(Stroke::new(1., BORDER))
        .inner_margin(Margin::symmetric(13, 10))
}
fn endpoint(host: &Host) -> String {
    let addr = if host.addr.contains(':') && !host.addr.starts_with('[') {
        format!("[{}]", host.addr)
    } else {
        host.addr.clone()
    };
    format!("{}@{}:{}", host.user, addr, host.port)
}
fn host_row(ui: &mut Ui, host: &Host, caption: &str, color: Color32) {
    ui.horizontal(|ui| {
        icons::mark(ui, "server", 16., color);
        ui.label(RichText::new(caption).size(13.).color(color));
        ui.add(Label::new(RichText::new(&host.name).strong()).truncate())
            .on_hover_text(&host.name);
    });
    ui.add(
        Label::new(RichText::new(endpoint(host)).size(14.).monospace())
            .wrap()
            .selectable(true),
    );
}
fn note(ui: &mut Ui, text: &str, color: Color32) {
    ui.add(Label::new(RichText::new(text).size(13.).color(color)).truncate())
        .on_hover_text(text);
}
fn danger(ui: &mut Ui, title: &str) -> bool {
    ui.add(
        Button::new(RichText::new(title).strong().color(BG))
            .min_size(vec2(116., 36.))
            .fill(Color32::from_rgb(246, 152, 148))
            .corner_radius(5.),
    )
    .clicked()
}

impl App {
    pub fn unlock_ui(&mut self, ui: &mut Ui) {
        CentralPanel::default()
            .frame(Frame::new().fill(BG))
            .show(ui, |ui| {
                let rect = ui.max_rect();
                let pen = ui.painter();
                let panel = Rect::from_center_size(rect.center(), vec2(424., 268.));
                // A faint grid keeps the locked surface distinct without exposing the session.
                for x in 0..=(rect.width() / 24.) as i32 {
                    for y in 0..=(rect.height() / 24.) as i32 {
                        let pt = rect.min + vec2(x as f32 * 24., y as f32 * 24.);
                        if !panel.contains(pt) {
                            pen.circle_filled(pt, 0.9, Color32::from_rgb(41, 43, 48));
                        }
                    }
                }
                let mut card = ui.new_child(
                    UiBuilder::new()
                        .id_salt("unlock-card")
                        .max_rect(panel)
                        .layout(Layout::top_down(Align::Min)),
                );
                Frame::new()
                    .fill(PANEL)
                    .corner_radius(11.)
                    .stroke(Stroke::new(1., BORDER))
                    .shadow(ui.visuals().popup_shadow)
                    .inner_margin(Margin::symmetric(26, 24))
                    .show(&mut card, |ui| {
                        ui.set_width(370.);
                        ui.spacing_mut().item_spacing.y = 10.;
                        ui.horizontal(|ui| {
                            icons::logo(ui, 43.);
                            ui.add_space(3.);
                            ui.label(RichText::new("AgentShell").size(21.).strong());
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(RichText::new("已锁定").size(13.).color(ACCENT));
                                icons::mark(ui, "lock", 15., ACCENT);
                            });
                        });
                        ui.add_space(2.);
                        ui.separator();
                        ui.label(RichText::new("主密码").strong());
                        let frame = inset()
                            .inner_margin(Margin {
                                left: 38,
                                right: 12,
                                top: 12,
                                bottom: 12,
                            })
                            .stroke(Stroke::new(
                                1.,
                                if self.unlock_failed {
                                    WARN
                                } else {
                                    ACCENT.gamma_multiply(0.72)
                                },
                            ));
                        let input = ui
                            .add(
                                TextEdit::singleline(&mut self.password)
                                    .id_salt("unlock-password")
                                    .password(true)
                                    .frame(frame)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("请输入主密码"),
                            )
                            .paste_on_right_click();
                        icons::draw(
                            ui.painter(),
                            "key",
                            input.rect.left_center() + vec2(19., 0.),
                            16.,
                            MUTED,
                        );
                        if input.changed() {
                            self.unlock_failed = false;
                        }
                        input.request_focus();
                        if self.unlock_failed {
                            ui.label(
                                RichText::new("解锁失败，请检查主密码和配置文件。")
                                    .size(13.)
                                    .color(WARN),
                            );
                        } else {
                            let msg = if self.sessions().any(|s| s.ready) {
                                "终端仍在运行，解锁后可继续当前会话。"
                            } else if self.sess.has_tab() {
                                "会话记录已保留，解锁后可查看连接状态。"
                            } else {
                                "解锁后可访问已加密的主机和设置。"
                            };
                            ui.label(RichText::new(msg).size(13.).color(MUTED));
                        }
                        ui.add_space(2.);
                        let button = ui.add_sized(
                            [370., 41.],
                            Button::new(RichText::new("解锁").size(15.).strong().color(BG))
                                .fill(ACCENT)
                                .corner_radius(6.),
                        );
                        if button.clicked()
                            || ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))
                        {
                            match Vault::load(&self.store, Some(&self.password)) {
                                Ok(Some(v)) => {
                                    self.vault = Some(v);
                                    self.last = Instant::now();
                                    self.sess.notice.clear();
                                    self.unlock_failed = false;
                                    self.sess.term.focus = true;
                                    input.surrender_focus();
                                }
                                _ => self.unlock_failed = true,
                            }
                            self.password.zeroize();
                            ui.ctx().request_repaint();
                        }
                    });
            });
    }
    pub fn modal(&mut self, ctx: &Context) {
        let Some(mut d) = self.sess.dialog.take() else {
            return;
        };
        if let Dialog::Trust(fp, reply) = d {
            self.trust_dialog(ctx, fp, reply);
            return;
        }
        if let Dialog::Host(mut form) = d {
            if form.show(ctx, self) {
                self.sess.term.focus = true;
            } else {
                self.sess.dialog = Some(Dialog::Host(form));
            }
            return;
        }
        if let Dialog::Settings(mut draft) = d {
            if draft.show(ctx, self) {
                self.sess.term.focus = true;
            } else {
                self.sess.dialog = Some(Dialog::Settings(draft));
            }
            return;
        }
        let mut close = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let mut confirm = false;
        let id = Id::unique(std::mem::discriminant(&d));
        if let Dialog::Document(doc) = &mut d {
            close = self.document_dialog(ctx, doc, close);
        } else {
            window(ctx, id, 22).show(ctx, |ui| {
                ui.set_width(474.);
                let hosts = &self.vault.as_ref().unwrap().config.hosts;
                let (button, destructive) = match &mut d {
                    Dialog::Delete(i) => {
                        close |= heading(ui, "trash", "删除主机");
                        inset().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            host_row(ui, &hosts[*i], "删除对象", WARN);
                        });
                        note(
                            ui,
                            "将删除本机保存的连接信息和凭据。远程文件不受影响。",
                            MUTED,
                        );
                        ("删除主机", true)
                    }
                    Dialog::CloseTab(i) => {
                        let session = self.session(*i).unwrap();
                        close |= heading(ui, "terminal", "关闭终端标签");
                        inset().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let caption = if session.instance > 1 {
                                format!("即将关闭 #{}", session.instance)
                            } else {
                                "即将关闭".into()
                            };
                            if let Some(id) = session.host {
                                host_row(ui, &hosts[id], &caption, ACCENT);
                            } else if let Some(shell) = &session.local {
                                ui.horizontal(|ui| {
                                    icons::mark(ui, "terminal", 16., ACCENT);
                                    ui.label(session.title(hosts));
                                    ui.weak(shell);
                                });
                            }
                        });
                        note(
                            ui,
                            "将断开此标签的连接并清除其终端记录和 AI 上下文，其他标签不受影响。",
                            MUTED,
                        );
                        if session.working || session.term.busy {
                            note(ui, "当前文件操作或模型任务将中止。", WARN);
                        }
                        ("关闭标签", true)
                    }
                    Dialog::Folder(name) => {
                        close |= heading(ui, "folder-plus", "新建文件夹");
                        let cwd = self.sess.files.as_ref().map_or(".", |l| l.path.as_str());
                        inset().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                icons::mark(ui, "folder", 16., MUTED);
                                ui.weak("所在目录");
                            });
                            ui.add(Label::new(RichText::new(cwd).monospace()).truncate())
                                .on_hover_text(cwd);
                        });
                        ui.label("文件夹名称");
                        let r = ui
                            .add(
                                TextEdit::singleline(name)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("输入文件夹名称")
                                    .frame(inset().inner_margin(Margin::symmetric(10, 8))),
                            )
                            .paste_on_right_click();
                        if r.lost_focus()
                            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))
                        {
                            confirm = true;
                        }
                        if ui.memory(|m| m.focused().is_none()) {
                            r.request_focus();
                        }
                        if r.changed() {
                            self.sess.notice.clear();
                        }
                        ("创建文件夹", false)
                    }
                    _ => unreachable!(),
                };
                if !self.sess.notice.is_empty() {
                    note(ui, &self.sess.notice, WARN);
                }
                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    confirm |= if destructive {
                        danger(ui, button)
                    } else {
                        primary(ui, button)
                    };
                    close |= ui.add_sized([86., 36.], Button::new("取消")).clicked();
                });
            });
        }
        if confirm && !close {
            match &d {
                Dialog::Delete(i) => {
                    let v = self.vault.as_mut().unwrap();
                    let mut cfg = v.config.clone();
                    cfg.hosts.remove(*i);
                    match v.save(cfg, None) {
                        Ok(()) => {
                            self.host_removed(*i);
                            close = true;
                        }
                        Err(e) => self.sess.notice = e.to_string(),
                    }
                }
                Dialog::CloseTab(i) => {
                    self.close_tab(*i);
                    return;
                }
                Dialog::Folder(name) => {
                    if name.trim().is_empty()
                        || matches!(name.as_str(), "." | "..")
                        || name.contains('/')
                        || name.contains(char::is_control)
                    {
                        self.sess.notice = "请填写有效的文件夹名称，不能包含路径分隔符。".into();
                    } else if self.sess.ready && !self.sess.working {
                        let cwd = self.sess.files.as_ref().map_or(".", |l| l.path.as_str());
                        self.sess.job(Job::Mkdir(files::join(cwd, name)));
                        close = true;
                    } else {
                        self.sess.notice = "请等待主机连接及当前文件操作完成".into();
                    }
                }
                _ => unreachable!(),
            }
        }
        if close {
            self.sess.term.focus = true;
            self.sess.notice.clear();
        } else {
            self.sess.dialog = Some(d);
        }
    }
}

impl App {
    fn trust_dialog(&mut self, ctx: &Context, fingerprint: String, reply: oneshot::Sender<bool>) {
        let Some(i) = self.sess.host else { return };
        let Some(host) = self.vault.as_ref().and_then(|v| v.config.hosts.get(i)) else {
            return;
        };
        if reply.is_closed() {
            return;
        }
        // A second tab may have started its handshake before the first was trusted.
        if !host.pin.is_empty() {
            let matches = host.pin == fingerprint;
            if !matches {
                self.sess.notice = "主机指纹与已保存的指纹不一致，已拒绝连接。".into();
            }
            let _ = reply.send(matches);
            return;
        }
        let id = Id::unique("confirm-ssh-fingerprint");
        let copy_id = id.with(("copy", &fingerprint));
        let mut cancel = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let mut trust = false;
        window(ctx, id, 22).show(ctx, |ui| {
            ui.set_width(474.);
            cancel |= heading(ui, "key", "确认 SSH 主机指纹");
            ui.add_space(2.);
            ui.horizontal(|ui| {
                icons::mark(ui, "server", 18., MUTED);
                ui.add(Label::new(RichText::new(&host.name).size(16.).strong()).truncate())
                    .on_hover_text(&host.name);
            });
            let endpoint = endpoint(host);
            ui.add(
                Label::new(RichText::new(endpoint).monospace().size(14.).color(INK))
                    .selectable(true)
                    .wrap(),
            );
            ui.add_space(3.);
            inset().show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 4.;
                ui.horizontal(|ui| {
                    ui.label(RichText::new("主机密钥指纹").color(MUTED).size(13.));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let copied = ctx
                            .data(|d| d.get_temp::<Instant>(copy_id))
                            .is_some_and(|t| t.elapsed() < Duration::from_millis(1500));
                        let (icon, label) = if copied {
                            ("check", "已复制")
                        } else {
                            ("copy", "复制指纹")
                        };
                        if icons::button(ui, icon, label, Color32::TRANSPARENT, ACCENT) {
                            ctx.copy_text(fingerprint.clone());
                            ctx.data_mut(|d| d.insert_temp(copy_id, Instant::now()));
                            ctx.request_repaint_after(Duration::from_millis(1500));
                        }
                    });
                });
                ui.add(
                    Label::new(RichText::new(&fingerprint).monospace().size(14.).color(INK))
                        .wrap()
                        .selectable(true),
                );
                ui.add_space(3.);
            });
            ui.add_space(1.);
            ui.label(
                RichText::new("首次连接，请与管理员核对指纹。确认后将保存指纹，供下次连接验证。")
                    .color(MUTED)
                    .size(13.),
            );
            if !self.sess.notice.is_empty() {
                ui.colored_label(WARN, &self.sess.notice);
            }
            ui.separator();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                trust = primary(ui, "信任并连接");
                cancel |= ui.add_sized([92., 36.], Button::new("取消连接")).clicked();
            });
        });
        if cancel {
            let _ = reply.send(false);
            self.sess.notice.clear();
        } else if trust {
            let vault = self.vault.as_mut().unwrap();
            let mut cfg = vault.config.clone();
            cfg.hosts[i].pin = fingerprint.clone();
            if let Err(e) = vault.save(cfg, None) {
                self.sess.notice = format!("指纹保存失败 · {e}");
                self.sess.dialog = Some(Dialog::Trust(fingerprint, reply));
                return;
            }
            self.sess.notice.clear();
            let _ = reply.send(true);
        } else {
            self.sess.dialog = Some(Dialog::Trust(fingerprint, reply));
            return;
        }
        ctx.data_mut(|d| d.remove::<Instant>(copy_id));
        self.sess.term.focus = true;
    }
}

fn document_header(ui: &mut Ui, path: &str, archive: bool) -> bool {
    let (icon, title) = if archive {
        ("file-archive", "压缩包预览")
    } else {
        ("file-code", "编辑文本")
    };
    let close = heading(ui, icon, title);
    ui.horizontal(|ui| {
        let name = path.rsplit('/').next().unwrap_or(path);
        ui.allocate_ui(vec2(ui.available_width() - 116., 42.), |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.;
                ui.add(Label::new(RichText::new(name).size(16.).strong()).truncate())
                    .on_hover_text(name);
                ui.add(
                    Label::new(RichText::new(path).monospace().size(13.).color(MUTED))
                        .truncate()
                        .selectable(true),
                )
                .on_hover_text(path);
            });
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if icons::button(ui, "copy", "复制路径", Color32::TRANSPARENT, ACCENT) {
                ui.ctx().copy_text(path.to_owned());
            }
        });
    });
    close
}

fn archive_list(ui: &mut Ui, entries: &[files::Entry], height: f32) {
    ui.horizontal(|ui| {
        ui.weak("名称");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(12.);
            ui.weak("大小");
        });
    });
    ui.separator();
    ui.spacing_mut().item_spacing.y = 1.;
    ScrollArea::vertical()
        .auto_shrink([false, false])
        .max_height(height - 46.)
        .show_rows(ui, 30., entries.len(), |ui, range| {
            for entry in &entries[range] {
                let (icon, color) = panels::icon(entry);
                ui.horizontal(|ui| {
                    ui.set_height(30.);
                    icons::mark(ui, icon, 16., color);
                    ui.allocate_ui_with_layout(
                        vec2(ui.available_width() - 130., 28.),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add(Label::new(&entry.name).truncate().selectable(true))
                                .on_hover_text(&entry.name);
                        },
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(12.);
                        if !entry.dir {
                            ui.label(
                                RichText::new(files::size(entry.size))
                                    .monospace()
                                    .color(MUTED),
                            );
                        }
                    });
                });
            }
        });
}

fn edit_text(
    ui: &mut Ui,
    text: &mut String,
    height: f32,
    size: f32,
    busy: bool,
    first_line: usize,
) -> String {
    let mut status = String::new();
    let font = FontId::monospace(size);
    let lines = text.bytes().filter(|c| *c == b'\n').count() + 1;
    let gutter = ui.fonts_mut(|f| f.glyph_width(&font, '0'))
        * (first_line + lines - 1).to_string().len().max(3) as f32
        + 11.;
    let width = ui.available_width() - gutter - 22.;
    ScrollArea::both()
        .auto_shrink([false, false])
        .max_height(height)
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                let (area, _) = ui.allocate_exact_size(vec2(gutter, 1.), Sense::hover());
                ui.add_space(3.);
                let mut layout = |ui: &Ui, buf: &dyn TextBuffer, _: f32| {
                    ui.fonts_mut(|f| f.layout_no_wrap(buf.as_str().to_owned(), font.clone(), INK))
                };
                let out = TextEdit::multiline(text)
                    .code_editor()
                    .font(font.clone())
                    .layouter(&mut layout)
                    .frame(Frame::NONE)
                    .margin(0)
                    .min_size(vec2(width, height - 12.))
                    .desired_width(width)
                    .interactive(!busy)
                    .show(ui);
                Response::clone(&out.response).paste_on_right_click();
                let cursor = out
                    .cursor_range
                    .map(|r| out.galley.layout_from_cursor(r.primary));
                if let Some(c) = cursor {
                    status = format!(
                        "第 {} 行，第 {} 列",
                        c.row + first_line,
                        usize::from(c.column) + 1
                    );
                } else {
                    status = if first_line == 1 {
                        format!("{lines} 行")
                    } else {
                        format!("从第 {first_line} 行起")
                    };
                }
                let clip = ui.clip_rect();
                let pen = ui.painter();
                pen.vline(area.right(), clip.y_range(), Stroke::new(1., BORDER));
                let rows = &out.galley.rows;
                let top = out.galley_pos.y;
                let start = rows.partition_point(|r| top + r.pos.y + r.size.y < clip.top());
                for (index, row) in rows.iter().enumerate().skip(start) {
                    let y = top + row.pos.y;
                    if y > clip.bottom() {
                        break;
                    }
                    let color = if cursor.is_some_and(|c| c.row == index) {
                        ACCENT
                    } else {
                        MUTED
                    };
                    pen.text(
                        pos2(area.right() - 10., y),
                        Align2::RIGHT_TOP,
                        (index + first_line).to_string(),
                        font.clone(),
                        color,
                    );
                }
            });
        });
    status
}

impl App {
    fn document_dialog(&mut self, ctx: &Context, doc: &mut Document, mut close: bool) -> bool {
        let id = Id::unique((
            "document",
            self.sess.tab,
            match doc {
                Document::Archive { path, .. } | Document::Text { path, .. } => path.as_str(),
            },
        ));
        let height = (ctx.content_rect().height() - 280.).clamp(230., 630.);
        window(ctx, id, 22).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 140.).clamp(560., 980.));
            match doc {
                Document::Archive {
                    path,
                    entries,
                    truncated,
                } => {
                    close |= document_header(ui, path, true);
                    inset().show(ui, |ui| archive_list(ui, entries, height));
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.weak(format!("{} 项   ·   只读预览", entries.len()));
                        if *truncated {
                            ui.colored_label(WARN, "仅显示部分条目");
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            close |= primary(ui, "关闭")
                        });
                    });
                }
                Document::Text {
                    path,
                    editor,
                    discard,
                } => {
                    close |= document_header(ui, path, false);
                    let busy = self.sess.working;
                    let mut area_height = height;
                    let total = editor.count();
                    if total > 1 {
                        area_height -= 38.;
                        ui.horizontal(|ui| {
                            ui.weak(format!(
                                "{}  ·  分页编辑",
                                files::size(editor.original.len() as u64)
                            ));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add_enabled(editor.current + 1 < total, Button::new("下一页"))
                                    .clicked()
                                {
                                    editor.current += 1;
                                }
                                ui.label(format!("/ {total}"));
                                let mut page = editor.current + 1;
                                ui.add(DragValue::new(&mut page).range(1..=total).speed(0.15))
                                    .on_hover_text("单击输入页码");
                                editor.current = page - 1;
                                if ui
                                    .add_enabled(editor.current > 0, Button::new("上一页"))
                                    .clicked()
                                {
                                    editor.current -= 1;
                                }
                            });
                        });
                    }
                    let first = editor.first_line();
                    let status = ui
                        .push_id(
                            (std::sync::Arc::as_ptr(&editor.original), editor.current),
                            |ui| {
                                inset()
                                    .show(ui, |ui| {
                                        edit_text(
                                            ui,
                                            editor.page(),
                                            area_height,
                                            self.sess.term.size,
                                            busy,
                                            first,
                                        )
                                    })
                                    .inner
                            },
                        )
                        .inner;
                    let dirty = editor.update();
                    if !dirty {
                        *discard = false;
                    }
                    if !self.sess.notice.is_empty() {
                        note(ui, &self.sess.notice, WARN);
                    }
                    ui.separator();
                    let can_save = dirty && self.sess.ready && !busy;
                    let mut save = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S));
                    let mut abandon = false;
                    ui.horizontal(|ui| {
                        if *discard {
                            ui.colored_label(WARN, "关闭后将丢失未保存的修改。");
                        } else {
                            if busy {
                                ui.weak("正在保存…");
                            } else if dirty {
                                ui.colored_label(WARN, "未保存修改");
                            } else {
                                ui.weak("未修改");
                            }
                            ui.weak(format!(" ·  UTF-8  ·  {status}"));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if *discard {
                                if primary(ui, "继续编辑") {
                                    *discard = false;
                                }
                                abandon = danger(ui, "放弃修改");
                            } else {
                                save |= ui
                                    .add_enabled_ui(can_save, |ui| primary(ui, "保存到主机"))
                                    .inner;
                                close |= ui
                                    .add_enabled_ui(!busy, |ui| {
                                        ui.add_sized([86., 36.], Button::new("取消")).clicked()
                                    })
                                    .inner;
                                ui.weak("Ctrl + S");
                            }
                        });
                    });
                    if close && dirty {
                        *discard = !*discard;
                        close = false;
                    }
                    close = !busy && (close || abandon);
                    if save && can_save && !close {
                        *discard = false;
                        self.sess.notice.clear();
                        self.sess.job(Job::Save(
                            path.clone(),
                            editor.original.clone(),
                            editor.contents(),
                        ));
                    }
                }
            }
        });
        close
    }
}
