use super::*;
use std::collections::VecDeque;

#[test]
fn bounded_stack_keeps_progress_until_transfer_finishes() {
    let mut center = Center::default();
    let ctx = Context::default();
    theme(&ctx);
    let mut uploads = vec![];
    for n in 1..=50 {
        center.push("server", format!("upload-{n}"), false);
        uploads.push((
            format!("host-{n}"),
            files::Progress {
                upload: n % 2 == 0,
                name: "foo".into(),
                bytes: 25,
                total: Some(100),
            },
        ));
    }
    center.push("server", "upload-50".into(), false);
    assert_eq!(center.items.len(), CAP);
    assert_eq!(center.items[0].repeats, 2);
    let frame = |center: &mut Center, uploads: &[_]| {
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(990., 660.))),
                ..Default::default()
            },
            |ui| center.show(ui.ctx(), uploads),
        );
        output.textures_delta.clear();
        let mut texts = Vec::new();
        for shape in output.shapes {
            if let Shape::Text(t) = shape.shape {
                assert!(
                    t.pos.x > 580. && t.pos.y > 325. && t.pos.y < 606.,
                    "{:?}",
                    t.pos
                );
                texts.push(t.galley.job.text.clone());
            }
        }
        texts.join(" ")
    };
    frame(&mut center, &uploads);
    let shown = frame(&mut center, &uploads);
    assert!(
        shown.contains("25%") && shown.contains("50 个任务") && shown.contains("×2"),
        "{shown}"
    );
    assert_eq!(shown.matches("upload-").count(), 2);
    for item in &mut center.items {
        item.until = Instant::now();
    }
    let shown = frame(&mut center, &uploads);
    assert!(shown.contains("25%") && !shown.contains("upload-"));
    assert!(frame(&mut center, &[]).is_empty());
}

const CAP: usize = 24;
const SLOTS: usize = 3;
const WIDTH: f32 = 344.;
const GREEN: Color32 = Color32::from_rgb(112, 217, 171);

impl Session {
    fn enqueue(&mut self, text: String, warning: bool) {
        if self.notices.len() == CAP {
            self.notices.pop_front();
        }
        self.notices.push_back((text, warning));
    }
    pub(super) fn warn(&mut self, text: impl Into<String>) {
        self.enqueue(text.into(), true);
    }
    pub(super) fn success(&mut self, text: impl Into<String>) {
        self.enqueue(text.into(), false);
    }
}

struct Toast {
    source: String,
    text: String,
    warning: bool,
    repeats: u32,
    until: Instant,
}

#[derive(Default)]
pub(super) struct Center {
    items: VecDeque<Toast>,
}

impl App {
    pub(super) fn notifications(&mut self, ctx: &Context) {
        // Never draw session names, transfer paths or messages over the lock screen.
        let Some(vault) = &self.vault else { return };
        let mut transfers = Vec::new();
        for s in std::iter::once(&mut self.sess).chain(&mut self.background) {
            if s.notices.is_empty() && s.transfer.is_none() {
                continue;
            }
            let source = if s.has_tab() {
                s.title(&vault.config.hosts)
            } else {
                "AgentShell".into()
            };
            for (text, warning) in s.notices.drain(..) {
                self.toasts.push(&source, text, warning);
            }
            if let Some(rx) = &s.transfer {
                transfers.push((source, rx.borrow().clone()));
            }
        }
        self.toasts.show(ctx, &transfers);
    }
}

impl Center {
    pub(super) fn new(error: &str) -> Self {
        let mut center = Self::default();
        if !error.is_empty() {
            center.push("AgentShell", error.into(), true);
        }
        center
    }
    fn push(&mut self, source: &str, text: String, warning: bool) {
        let prior = self
            .items
            .iter()
            .position(|t| t.source == source && t.text == text && t.warning == warning);
        let repeats = prior
            .and_then(|i| self.items.remove(i))
            .map_or(1, |t| t.repeats.saturating_add(1));
        self.items.push_front(Toast {
            source: source.into(),
            text,
            warning,
            repeats,
            until: Instant::now() + Duration::from_secs(if warning { 7 } else { 4 }),
        });
        self.items.truncate(CAP);
    }
    pub(super) fn show(&mut self, ctx: &Context, transfers: &[(String, files::Progress)]) {
        let now = Instant::now();
        self.items.retain(|t| t.until > now);
        let slots = SLOTS - usize::from(!transfers.is_empty());
        let extra = self.items.len().saturating_sub(slots);
        let mut bottom = ctx.content_rect().right_bottom() - vec2(16., 54.);
        if !transfers.is_empty() {
            card(ctx, Id::unique("transfer"), bottom, 82., 1., |ui, rect| {
                transfer_card(ui, rect, transfers);
            });
            bottom.y -= 90.;
        }
        let mut close = None;
        for (index, toast) in self.items.iter_mut().take(slots).enumerate() {
            let left = toast.until.saturating_duration_since(now);
            let alpha = (left.as_secs_f32() / 0.22).min(1.);
            ctx.request_repaint_after(if alpha < 1. {
                Duration::from_millis(16)
            } else {
                left.saturating_sub(Duration::from_millis(219))
            });
            let id = Id::unique(("notice", index));
            card(ctx, id, bottom, 66., alpha, |ui, rect| {
                let (icon, color, state) = if toast.warning {
                    ("activity", WARN, "提示")
                } else {
                    ("check", GREEN, "完成")
                };
                badge(ui, rect, icon, color);
                let mut title = format!("{state}  ·  {}", toast.source);
                if toast.repeats > 1 {
                    title.push_str(&format!("  ×{}", toast.repeats));
                }
                let start = rect.min + vec2(52., 10.);
                text_row(ui, start, rect.width() - 96., &title, 12., color);
                text_row(
                    ui,
                    start + vec2(0., 21.),
                    rect.width() - 68.,
                    &toast.text,
                    14.,
                    INK,
                );
                let x =
                    Rect::from_center_size(rect.right_top() + vec2(-21., 19.), Vec2::splat(24.));
                let button = ui
                    .interact(x, id.with("close"), Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand);
                if button.hovered() {
                    ui.painter().rect_filled(x, 5., BORDER);
                }
                icons::draw(ui.painter(), "x", x.center(), 14., MUTED);
                if button.clicked() {
                    close = Some(index);
                }
                if ui.rect_contains_pointer(rect) {
                    toast.until = toast.until.max(now + Duration::from_secs(2));
                }
                ui.interact(
                    rect.shrink2(vec2(38., 0.)),
                    id.with("detail"),
                    Sense::hover(),
                )
                .on_hover_text(&toast.text);
            });
            bottom.y -= 74.;
        }
        if let Some(i) = close {
            self.items.remove(i);
            ctx.request_repaint();
        }
        if extra > 0 {
            // Browse older messages without expanding the stack over the terminal.
            Area::new(Id::unique("more-notices"))
                .order(Order::Foreground)
                .fixed_pos(bottom - vec2(106., 29.))
                .movable(false)
                .show(ctx, |ui| {
                    if ui
                        .add_sized(
                            [106., 28.],
                            Button::new(format!("另有 {extra} 条  ›")).fill(BORDER),
                        )
                        .clicked()
                    {
                        self.items.rotate_left(slots.min(extra));
                        for t in &mut self.items {
                            t.until = t.until.max(now + Duration::from_secs(3));
                        }
                        ctx.request_repaint();
                    }
                });
        }
    }
}

fn card(
    ctx: &Context,
    id: Id,
    bottom: Pos2,
    height: f32,
    opacity: f32,
    draw: impl FnOnce(&mut Ui, Rect),
) {
    let size = vec2(WIDTH, height);
    Area::new(id)
        .order(Order::Foreground)
        .fixed_pos(bottom - size)
        .movable(false)
        .default_size(size)
        .show(ctx, |ui| {
            ui.ctx().move_to_top(ui.layer_id());
            ui.set_opacity(opacity);
            Frame::new()
                .fill(Color32::from_rgb(38, 41, 47))
                .stroke(Stroke::new(1., Color32::from_rgb(66, 71, 80)))
                .corner_radius(10.)
                .shadow(ui.visuals().popup_shadow)
                .show(ui, |ui| {
                    let (rect, _) = ui.allocate_exact_size(size - Vec2::splat(2.), Sense::hover());
                    draw(ui, rect);
                });
        });
}

fn badge(ui: &Ui, rect: Rect, icon: &str, color: Color32) {
    let center = rect.min + vec2(27., 30.);
    ui.painter()
        .circle_filled(center, 15., color.gamma_multiply(0.13));
    icons::draw(ui.painter(), icon, center, 17., color);
}

fn text_row(ui: &Ui, pos: Pos2, width: f32, text: &str, size: f32, color: Color32) {
    let mut job = text::LayoutJob::simple_singleline(
        text.replace(['\n', '\r'], " "),
        FontId::proportional(size),
        color,
    );
    job.wrap.max_width = width;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(pos, galley, color);
}

fn transfer_card(ui: &mut Ui, rect: Rect, transfers: &[(String, files::Progress)]) {
    let (source, first) = &transfers[0];
    let (icon, action) = if first.upload {
        ("upload", "上传")
    } else {
        ("download", "下载")
    };
    let (icon, title) = if transfers.len() == 1 {
        (icon, format!("{action}  ·  {source}  /  {}", first.name))
    } else {
        (
            "activity",
            format!("正在传输  ·  {} 个任务", transfers.len()),
        )
    };
    badge(ui, rect, icon, ACCENT);
    let pos = rect.min + vec2(52., 10.);
    text_row(ui, pos, rect.width() - 68., &title, 14., INK);
    let sent = transfers
        .iter()
        .fold(0u64, |n, (_, p)| n.saturating_add(p.bytes));
    let total = transfers
        .iter()
        .try_fold(0u64, |n, (_, p)| n.checked_add(p.total?));
    let track = Rect::from_min_max(
        rect.left_bottom() + vec2(15., -17.),
        rect.right_bottom() - vec2(15., 12.),
    );
    ui.painter().rect_filled(track, 3., BORDER);
    let (detail, fill) = if let Some(total) = total.filter(|&n| n > 0) {
        let ratio = (sent as f64 / total as f64).min(1.) as f32;
        ui.painter().text(
            pos2(track.right(), pos.y + 24.),
            Align2::RIGHT_TOP,
            format!("{}%", (ratio * 100.).floor() as u32),
            FontId::monospace(12.),
            ACCENT,
        );
        (
            format!("{}  /  {}", files::size(sent), files::size(total)),
            Rect::from_min_size(track.min, vec2(track.width() * ratio, track.height())),
        )
    } else {
        let x = ui.input(|i| (i.time * 3.).sin() as f32 * 0.5 + 0.5);
        let label = if sent == 0 {
            "正在准备文件…".into()
        } else {
            format!("已传输 {}", files::size(sent))
        };
        (
            label,
            Rect::from_min_size(
                track.min + vec2(track.width() * 0.74 * x, 0.),
                vec2(track.width() * 0.26, track.height()),
            ),
        )
    };
    text_row(ui, pos + vec2(0., 24.), 200., &detail, 12., MUTED);
    ui.painter().rect_filled(fill, 3., ACCENT);
    ui.interact(rect, ui.scope_id().with("details"), Sense::hover())
        .on_hover_ui(|ui| {
            for (source, p) in transfers.iter().take(8) {
                let action = if p.upload { "上传" } else { "下载" };
                ui.add(
                    Label::new(format!(
                        "{source} · {action} {} · {} / {}",
                        p.name,
                        files::size(p.bytes),
                        p.total.map(files::size).unwrap_or_else(|| "…".into())
                    ))
                    .truncate(),
                );
            }
        });
}
