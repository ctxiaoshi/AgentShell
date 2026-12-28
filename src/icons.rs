use crate::{BORDER, INK, MUTED};
use eframe::egui::*;
use resvg::{tiny_skia, usvg};

pub const LICENSE: &str = include_str!("../assets/kubai/LICENSE");
const ICONS: &[(&str, &str)] = &[
    ("activity", include_str!("../assets/kubai/activity.svg")),
    ("arrow-up", include_str!("../assets/kubai/arrow-up.svg")),
    ("braces", include_str!("../assets/kubai/braces.svg")),
    ("check", include_str!("../assets/kubai/check.svg")),
    (
        "chevron-down",
        include_str!("../assets/kubai/chevron-down.svg"),
    ),
    ("copy", include_str!("../assets/kubai/copy.svg")),
    ("cpu", include_str!("../assets/kubai/cpu.svg")),
    ("download", include_str!("../assets/kubai/download.svg")),
    (
        "file-archive",
        include_str!("../assets/kubai/file-archive.svg"),
    ),
    ("file-code", include_str!("../assets/kubai/file-code.svg")),
    ("file-image", include_str!("../assets/kubai/file-image.svg")),
    ("file-text", include_str!("../assets/kubai/file-text.svg")),
    ("file", include_str!("../assets/kubai/file.svg")),
    (
        "folder-plus",
        include_str!("../assets/kubai/folder-plus.svg"),
    ),
    ("folder", include_str!("../assets/kubai/folder.svg")),
    ("hard-drive", include_str!("../assets/kubai/hard-drive.svg")),
    ("home", include_str!("../assets/kubai/home.svg")),
    ("key", include_str!("../assets/kubai/key.svg")),
    ("link", include_str!("../assets/kubai/link.svg")),
    ("lock", include_str!("../assets/kubai/lock.svg")),
    (
        "memory-stick",
        include_str!("../assets/kubai/memory-stick.svg"),
    ),
    ("monitor", include_str!("../assets/kubai/monitor.svg")),
    (
        "panel-left-close",
        include_str!("../assets/kubai/panel-left-close.svg"),
    ),
    (
        "panel-left-open",
        include_str!("../assets/kubai/panel-left-open.svg"),
    ),
    (
        "panel-right",
        include_str!("../assets/kubai/panel-right.svg"),
    ),
    ("play", include_str!("../assets/kubai/play.svg")),
    ("plus", include_str!("../assets/kubai/plus.svg")),
    ("rotate-cw", include_str!("../assets/kubai/rotate-cw.svg")),
    ("search", include_str!("../assets/kubai/search.svg")),
    ("server", include_str!("../assets/kubai/server.svg")),
    ("settings", include_str!("../assets/kubai/settings.svg")),
    (
        "shield-check",
        include_str!("../assets/kubai/shield-check.svg"),
    ),
    ("terminal", include_str!("../assets/kubai/terminal.svg")),
    ("trash", include_str!("../assets/kubai/trash.svg")),
    ("unplug", include_str!("../assets/kubai/unplug.svg")),
    ("upload", include_str!("../assets/kubai/upload.svg")),
    ("x", include_str!("../assets/kubai/x.svg")),
];

fn texture(ctx: &Context, name: &str) -> TextureHandle {
    let id = Id::unique(("kubai", name));
    if let Some(handle) = ctx.data(|d| d.get_temp::<TextureHandle>(id)) {
        return handle;
    }
    let svg = ICONS
        .iter()
        .find(|i| i.0 == name)
        .expect("missing SVG")
        .1
        .replace("currentColor", "#ffffff");
    let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).unwrap();
    let mut map = tiny_skia::Pixmap::new(48, 48).unwrap();
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(2., 2.),
        &mut map.as_mut(),
    );
    let image = ColorImage::from_rgba_premultiplied([48, 48], map.data());
    let handle = ctx.load_texture(name, image, TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, handle.clone()));
    handle
}
pub fn draw(p: &Painter, name: &str, c: Pos2, size: f32, color: Color32) {
    let tex = texture(p.ctx(), name);
    p.image(
        tex.id(),
        Rect::from_center_size(c, Vec2::splat(size)),
        Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
        color,
    );
}
pub fn mark(ui: &mut Ui, name: &str, size: f32, color: Color32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    draw(ui.painter(), name, r.center(), size, color)
}
pub fn tool(ui: &mut Ui, name: &str, hint: &str) -> bool {
    let (r, response) = ui.allocate_exact_size(vec2(27., 28.), Sense::click());
    let over = response.hovered();
    if over {
        ui.painter().rect_filled(r, 4., BORDER);
    }
    draw(
        ui.painter(),
        name,
        r.center(),
        16.,
        if over { INK } else { MUTED },
    );
    response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(hint)
        .clicked()
}
pub const HEADER_HEIGHT: f32 = 30.;
pub const HEADER_FILL: Color32 = Color32::from_rgb(44, 47, 53);
pub fn header_tool(ui: &mut Ui, name: &str, hint: &str) -> bool {
    let (r, response) = ui.allocate_exact_size(Vec2::splat(HEADER_HEIGHT), Sense::click());
    let over = response.hovered();
    ui.painter()
        .rect_filled(r, 5., if over { BORDER } else { HEADER_FILL });
    draw(
        ui.painter(),
        name,
        r.center(),
        16.,
        if over {
            INK
        } else {
            Color32::from_rgb(194, 200, 211)
        },
    );
    response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(hint)
        .clicked()
}
pub fn button(ui: &mut Ui, name: &str, label: &str, fill: Color32, color: Color32) -> bool {
    let text =
        ui.painter()
            .layout_no_wrap(label.into(), TextStyle::Button.resolve(ui.style()), color);
    let (r, response) =
        ui.allocate_exact_size(vec2(text.size().x + 44., HEADER_HEIGHT), Sense::click());
    ui.painter().rect_filled(
        r,
        5.,
        if response.hovered() {
            if fill == Color32::TRANSPARENT {
                BORDER
            } else {
                fill.gamma_multiply(0.87)
            }
        } else {
            fill
        },
    );
    draw(
        ui.painter(),
        name,
        pos2(r.left() + 17., r.center().y),
        16.,
        color,
    );
    ui.painter().galley(
        pos2(r.left() + 32., r.center().y - text.size().y / 2.),
        text,
        color,
    );
    response.on_hover_cursor(CursorIcon::PointingHand).clicked()
}
#[test]
fn render_assets() {
    let ctx = Context::default();
    for i in ICONS {
        assert_eq!(texture(&ctx, i.0).resolution(), [48, 48]);
    }
}

pub fn app_icon() -> IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/app.png"))
        .expect("invalid application icon")
}
pub fn logo(ui: &mut Ui, size: f32) {
    let id = Id::unique("application-icon");
    let handle = ui
        .ctx()
        .data(|data| data.get_temp::<TextureHandle>(id))
        .unwrap_or_else(|| {
            let icon = app_icon();
            let img = ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            );
            let handle = ui
                .ctx()
                .load_texture("AgentShell", img, TextureOptions::LINEAR);
            ui.ctx().data_mut(|d| d.insert_temp(id, handle.clone()));
            handle
        });
    ui.image((handle.id(), Vec2::splat(size)));
}
