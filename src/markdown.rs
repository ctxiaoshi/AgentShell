use crate::{ACCENT, BORDER, INK, MUTED, PANEL, icons};
use eframe::egui::*;
use pulldown_cmark::{Event, Parser, Tag, TagEnd};

pub enum Part {
    Shell(String),
    Reply(String),
    Command(String, &'static str),
}
impl Part {
    pub fn source(&self) -> &str {
        match self {
            Self::Shell(s) | Self::Reply(s) | Self::Command(s, _) => s,
        }
    }
}
fn flush(ui: &mut Ui, job: &mut text::LayoutJob) {
    if !job.text.is_empty() {
        ui.add(Label::new(std::mem::take(job)).wrap().selectable(true));
    }
}

pub fn shell(ui: &mut Ui, s: &str, size: f32) {
    let mut job = text::LayoutJob::default();
    let style = |color| TextFormat {
        font_id: FontId::monospace(size),
        color,
        line_height: Some(size * 1.45),
        ..Default::default()
    };
    for (idx, line) in s.lines().enumerate() {
        if idx != 0 {
            job.append("\n", 0., style(INK))
        }
        if let Some((pos, p)) = ["$ ", "# ", "❯ ", "% "].iter().find_map(|p| {
            line.find(p)
                .filter(|i| {
                    *i == 0
                        || line[..*i].contains('@')
                        || (!line[..*i].contains(char::is_whitespace) && *p != "% ")
                })
                .map(|i| (i, *p))
        }) {
            let (lhs, rhs) = line.split_at(pos + p.len());
            job.append(lhs, 0., style(ACCENT));
            let n = rhs.find(' ').unwrap_or(rhs.len());
            job.append(
                &rhs[..n],
                0.,
                style(if crate::ai::route(rhs) == crate::ai::Route::Ask {
                    INK
                } else {
                    Color32::from_rgb(235, 193, 130)
                }),
            );
            job.append(&rhs[n..], 0., style(INK));
        } else {
            job.append(line, 0., style(INK));
        }
    }
    flush(ui, &mut job);
}

pub fn reply_size(terminal_size: f32) -> f32 {
    terminal_size - 1.0
}

fn command(ui: &mut Ui, cmd: &str, status: &str, size: f32, enabled: bool) -> Option<bool> {
    let mut choice = None;
    Frame::new()
        .fill(crate::BG)
        .stroke(Stroke::new(1., BORDER))
        .corner_radius(5.)
        .inner_margin(11)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                icons::mark(ui, "terminal", 16., MUTED);
                ui.label(RichText::new("当前终端").size(size.min(12.)).color(MUTED));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icons::tool(ui, "copy", "复制命令") {
                        ui.ctx().copy_text(cmd.to_owned())
                    }
                    if !status.is_empty() {
                        ui.colored_label(MUTED, status);
                    }
                });
            });
            ui.add(
                Label::new(RichText::new(cmd).monospace().size(size).color(INK))
                    .wrap()
                    .selectable(true),
            );
            if status.is_empty() {
                ui.add_space(4.);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(enabled, |ui| {
                        if icons::button(ui, "play", "立即执行", ACCENT, crate::BG) {
                            choice = Some(true)
                        }
                    });
                    if ui.button("跳过").clicked() {
                        choice = Some(false)
                    }
                });
                if !enabled {
                    ui.colored_label(MUTED, "等待当前终端回到 Shell 提示符");
                }
            }
        });
    choice
}

// Render only local text. Markdown never loads images, evaluates HTML or creates execution controls.
fn reply(ui: &mut Ui, source: &str, size: f32) {
    let mut job = text::LayoutJob::default();
    let (mut strong, mut italic, mut quote, mut code) = (false, false, false, false);
    let mut heading = 0;
    let mut list: Vec<Option<u64>> = vec![];
    let mut snippet = String::new();
    for ev in Parser::new(source) {
        match ev {
            Event::Start(Tag::Strong) => strong = true,
            Event::End(TagEnd::Strong) => strong = false,
            Event::Start(Tag::Emphasis) => italic = true,
            Event::End(TagEnd::Emphasis) => italic = false,
            Event::Start(Tag::BlockQuote(_)) => quote = true,
            Event::End(TagEnd::BlockQuote(_)) => {
                flush(ui, &mut job);
                quote = false
            }
            Event::Start(Tag::Heading { level, .. }) => heading = level as u8,
            Event::End(TagEnd::Heading(_)) => {
                flush(ui, &mut job);
                heading = 0
            }
            Event::Start(Tag::List(n)) => list.push(n),
            Event::End(TagEnd::List(_)) => {
                list.pop();
            }
            Event::Start(Tag::Item) => {
                flush(ui, &mut job);
                let prefix = if let Some(Some(n)) = list.last_mut() {
                    let s = format!("{n}.  ");
                    *n += 1;
                    s
                } else {
                    "•  ".into()
                };
                job.append(
                    &prefix,
                    14. * list.len().saturating_sub(1) as f32,
                    TextFormat::simple(FontId::proportional(size), ACCENT),
                );
            }
            Event::Start(Tag::CodeBlock(_)) => {
                code = true;
                snippet.clear();
            }
            Event::End(TagEnd::CodeBlock) => {
                code = false;
                Frame::new()
                    .fill(crate::BG)
                    .inner_margin(10)
                    .corner_radius(4.)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            Label::new(RichText::new(snippet.trim_end()).monospace().size(size))
                                .wrap()
                                .selectable(true),
                        );
                    });
            }
            Event::End(TagEnd::Paragraph | TagEnd::Item) => flush(ui, &mut job),
            Event::SoftBreak | Event::HardBreak => job.append(
                "\n",
                0.,
                TextFormat::simple(FontId::proportional(size), INK),
            ),
            Event::Text(s) if code => snippet.push_str(&s),
            Event::Code(s) => job.append(
                &s,
                0.,
                TextFormat {
                    font_id: FontId::monospace(size),
                    background: BORDER,
                    color: ACCENT,
                    ..Default::default()
                },
            ),
            Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => {
                job.append(
                    &s,
                    0.,
                    TextFormat {
                        font_id: FontId::proportional(size),
                        line_height: Some(size * 1.6),
                        italics: italic,
                        color: if strong || heading > 0 {
                            Color32::WHITE
                        } else if quote {
                            MUTED
                        } else {
                            INK
                        },
                        extra_letter_spacing: if strong || heading > 0 { 0.45 } else { 0. },
                        ..Default::default()
                    },
                );
            }
            Event::Rule => {
                flush(ui, &mut job);
                ui.separator();
            }
            _ => {}
        }
    }
    flush(ui, &mut job);
}

pub fn assistant(
    ui: &mut Ui,
    body: &str,
    cmd: Option<(&str, &str)>,
    size: f32,
    enabled: bool,
) -> Option<bool> {
    let size = reply_size(size);
    let mut result = None;
    ui.add_space(4.);
    Frame::new()
        .fill(PANEL)
        .corner_radius(4.)
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.;
            for style in [TextStyle::Body, TextStyle::Button] {
                ui.style_mut()
                    .text_styles
                    .insert(style, FontId::proportional(size.min(14.)));
            }
            ui.label(RichText::new("助手").size(size.min(12.)).color(ACCENT));
            reply(ui, body, size);
            if let Some((cmd, status)) = cmd {
                result = command(ui, cmd, status, size, enabled)
            }
        });
    ui.add_space(4.);
    result
}

#[test]
fn markdown_never_outsizes_the_terminal() {
    fn collect(shape: &Shape, out: &mut Vec<(String, f32)>) {
        match shape {
            Shape::Text(t) => {
                for section in &t.galley.job.sections {
                    let s = t.galley.job.text[usize::from(section.byte_range.start)
                        ..usize::from(section.byte_range.end)]
                        .to_owned();
                    out.push((s, section.format.font_id.size));
                }
            }
            Shape::Vec(shapes) => {
                for s in shapes {
                    collect(s, out)
                }
            }
            _ => {}
        }
    }
    let ctx = Context::default();
    for term in [10., 14., 28.] {
        let mut result=ctx.run_ui(RawInput{screen_rect:Some(Rect::from_min_size(Pos2::ZERO,vec2(950.,1250.))),..Default::default()},|ui|{
            assistant(ui,"# Heading\n## Second\n### Third\nRegular **bold** \x60inline\x60\n\n- list\n\n\x60\x60\x60sh\nexample\n\x60\x60\x60",Some(("pwd","")),term,true);
        });
        result.textures_delta.clear();
        let mut runs = vec![];
        for s in &result.shapes {
            collect(&s.shape, &mut runs);
        }
        for sample in [
            "Heading", "Second", "Third", "Regular", "bold", "inline", "list", "example", "pwd",
        ] {
            assert!(
                runs.iter()
                    .any(|(s, n)| s.trim() == sample && *n == term - 1.),
                "{sample} at {term} {runs:?}"
            );
        }
        assert!(runs.iter().all(|(_, n)| *n < term));
    }
}
