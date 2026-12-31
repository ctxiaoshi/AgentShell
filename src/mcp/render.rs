//! Off-screen egui rendering of a single terminal pane, independent of the
//! platform compositor, current tab, window occlusion and display scaling.
use crate::{BG, terminal::Terminal};
use anyhow::{Result, ensure};
use eframe::egui::{
    epaint::{Mesh, Primitive},
    *,
};
use std::collections::HashMap;

pub(super) fn png(mut terminal: Terminal) -> Result<Vec<u8>> {
    let ctx = Context::default();
    crate::theme(&ctx);
    let viewport = if terminal.viewport == Vec2::ZERO {
        vec2(900., 540.)
    } else {
        terminal.viewport
    };
    ensure!(
        viewport.is_finite() && viewport.x > 0. && viewport.y > 0.,
        "终端窗口不可见"
    );
    let scale = (2560. / viewport.x).min(1600. / viewport.y).min(1.);
    let width = (viewport.x * scale).ceil() as usize;
    let height = (viewport.y * scale).ceil() as usize;
    let mut pixels = BG.to_array()[..3].repeat(width * height);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut textures: HashMap<TextureId, ColorImage> = HashMap::new();
    // The first pass lays out the scroll area. Subsequent passes anchor the
    // transcript at the current prompt, including inline Markdown replies.
    for pass in 0..3 {
        let mut out = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, viewport)),
                ..Default::default()
            },
            |ui| {
                terminal.show(ui, &tx, false);
            },
        );
        for (id, updates) in out.textures_delta.set.drain() {
            for update in updates {
                let ImageData::Color(data) = update.image;
                if let Some([x, y]) = update.pos {
                    if let Some(tex) = textures.get_mut(&id) {
                        let stride = tex.width();
                        for (i, row) in data.pixels().chunks(data.width()).enumerate() {
                            let start = (y + i) * stride + x;
                            tex.pixels_mut()[start..start + row.len()].copy_from_slice(row);
                        }
                    }
                } else {
                    textures.insert(id, (*data).clone());
                }
            }
        }
        out.textures_delta.clear();
        if pass == 2 {
            for prim in ctx.tessellate(out.shapes, out.pixels_per_point) {
                if let Primitive::Mesh(mesh) = prim.primitive
                    && let Some(tex) = textures.get(&mesh.texture_id)
                {
                    let clip = prim
                        .clip_rect
                        .intersect(Rect::from_min_size(Pos2::ZERO, viewport));
                    raster(&mut pixels, width, scale, clip, &mesh, tex);
                }
            }
        }
    }
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&pixels)?;
    Ok(bytes)
}

// egui supplies textured triangles with premultiplied vertex colors. Sample
// pixel centers, interpolate atlas coordinates, and composite over the pane.
fn raster(rgb: &mut [u8], width: usize, scale: f32, clip: Rect, mesh: &Mesh, tex: &ColorImage) {
    let cross = |a: Vec2, b: Vec2| a.x * b.y - a.y * b.x;
    for triangle in mesh.indices.chunks_exact(3) {
        let [a, b, c] = [0, 1, 2].map(|i| mesh.vertices[triangle[i] as usize]);
        let ab = b.pos - a.pos;
        let ac = c.pos - a.pos;
        let area = cross(ab, ac);
        if area.abs() < 1e-6 {
            continue;
        }
        let lo = a.pos.min(b.pos).min(c.pos).max(clip.min);
        let hi = a.pos.max(b.pos).max(c.pos).min(clip.max);
        if hi.x <= lo.x || hi.y <= lo.y {
            continue;
        }
        for y in (lo.y * scale).floor() as usize..(hi.y * scale).ceil() as usize {
            for x in (lo.x * scale).floor() as usize..(hi.x * scale).ceil() as usize {
                let point = pos2((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale);
                let d = point - a.pos;
                let u = cross(d, ac) / area;
                let v = cross(ab, d) / area;
                let w = 1. - u - v;
                if u < -0.00001 || v < -0.00001 || w < -0.00001 {
                    continue;
                }
                let uv = a.uv + (b.uv - a.uv) * u + (c.uv - a.uv) * v;
                let tx = ((uv.x * tex.width() as f32) as usize).min(tex.width() - 1);
                let ty = ((uv.y * tex.height() as f32) as usize).min(tex.height() - 1);
                let sample = tex.pixels()[ty * tex.width() + tx];
                let channel = |i: usize| {
                    (a.color[i] as f32 * w + b.color[i] as f32 * u + c.color[i] as f32 * v)
                        * sample[i] as f32
                        / 255.
                };
                let inv = 1. - channel(3) / 255.;
                let pos = (y * width + x) * 3;
                for i in 0..3 {
                    rgb[pos + i] = (channel(i) + rgb[pos + i] as f32 * inv).round() as u8;
                }
            }
        }
    }
}
