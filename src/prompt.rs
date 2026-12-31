//! Client-side prompts. Decoration is never written into the PTY or the VT buffer.
use crate::{ACCENT, BG, INK, WARN, icons};
use eframe::egui::*;
use serde::{Deserialize, Serialize};

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Style {
    #[default]
    Native,
    Minimal,
    Powerline,
    Starship,
}
impl Style {
    pub const ALL: [Self; 4] = [Self::Native, Self::Minimal, Self::Powerline, Self::Starship];
    pub fn label(self) -> &'static str {
        match self {
            Self::Native => "原生",
            Self::Minimal => "极简",
            Self::Powerline => "Powerline",
            Self::Starship => "Starship",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub style: Style,
    pub accent: [u8; 3],
    pub identity: bool,
    #[serde(alias = "timing")]
    pub show_status: bool,
    pub project: bool,
    pub suggest: bool,
}
pub const COLORS: [[u8; 3]; 6] = [
    [115, 218, 199],
    [141, 187, 255],
    [187, 161, 255],
    [249, 163, 186],
    [251, 188, 119],
    [188, 220, 128],
];
impl Default for Options {
    fn default() -> Self {
        Self {
            style: Style::Native,
            accent: COLORS[0],
            identity: true,
            show_status: true,
            project: false,
            suggest: true,
        }
    }
}
impl Options {
    pub fn color(self) -> Color32 {
        let [r, g, b] = self.accent;
        Color32::from_rgb(r, g, b)
    }
    pub fn styled(self) -> bool {
        self.style != Style::Native
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Prompt {
    pub who: String,
    pub path: String,
    pub root: bool,
}
fn path_known(path: &str) -> bool {
    path == "~" || path.starts_with("~/") || path.starts_with('/') || windows_path(path)
}
pub fn windows_path(path: &str) -> bool {
    matches!(
        path.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\' | b'/', ..]
    )
}
impl Prompt {
    pub fn parse(row: &str) -> Option<Self> {
        let row = row.trim_end();
        let marker = row.chars().last()?;
        if !matches!(marker, '$' | '#' | '%' | '>' | '❯' | '➜' | 'λ' | '➤' | '›') {
            return None;
        }
        let body = row.strip_suffix(marker)?.trim();
        let path = body.strip_prefix("PS ").unwrap_or(body);
        if marker == '>' && windows_path(path) {
            return Some(Self {
                who: String::new(),
                path: path.to_owned(),
                root: false,
            });
        }
        if body.is_empty() || body.chars().any(char::is_control) {
            return None;
        }
        let (who, path) =
            if let Some(inner) = body.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                inner.split_once(' ')?
            } else if path_known(body) {
                ("", body)
            } else {
                let (who, path) = body.split_once(':').or_else(|| body.split_once(' '))?;
                if !path_known(path) {
                    return None;
                }
                (who, path)
            };
        if path.is_empty()
            || (!who.is_empty()
                && (!who.contains('@')
                    || !who
                        .chars()
                        .all(|c| c.is_alphanumeric() || "@._-".contains(c))))
        {
            return None;
        }
        Some(Self {
            who: who.into(),
            path: path.into(),
            root: marker == '#',
        })
    }
    pub fn query_path(&self) -> Option<&str> {
        path_known(&self.path).then_some(&self.path)
    }
}

// Only consume exit codes a shell already emits. Never run "echo $?" in the user's session.
#[derive(Default)]
pub struct ShellSignals {
    pub cursor: Option<(u16, u16)>,
    pub exit: Option<i32>,
    pub erased_history: bool,
    pub directory: Option<String>,
}
impl vt100::Callbacks for ShellSignals {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        first: Option<u8>,
        _: Option<u8>,
        params: &[&[u16]],
        code: char,
    ) {
        if code == 'n' && first.is_none() && params == [&[6]] {
            self.cursor = Some(screen.cursor_position());
        }
        // vt100 implements ED 0-2, but forwards ED 3 (erase saved lines) here.
        // Replace only the saved lines, at exactly this point in the SSH stream.
        if code == 'J' && first.is_none() && params == [&[3]] && !screen.alternate_screen() {
            let (rows, cols) = screen.size();
            let mut fresh = vt100::Parser::new(rows, cols, 1500);
            fresh.process(&screen.state_formatted());
            std::mem::swap(screen, fresh.screen_mut());
            self.erased_history = true;
        }
    }
    fn unhandled_osc(&mut self, screen: &mut vt100::Screen, params: &[&[u8]]) {
        if let [b"133" | b"633", b"D", code, ..] = params {
            self.exit = std::str::from_utf8(code).ok().and_then(|v| v.parse().ok());
        }
        if !screen.alternate_screen()
            && let Some(path) = reported_directory(params)
        {
            self.directory = Some(path);
        }
    }
}

// OSC 7 carries a file URI. Only its path is used, always on this tab's SFTP connection.
fn reported_directory(params: &[&[u8]]) -> Option<String> {
    let path = match params {
        [b"7", uri] => {
            let uri = std::str::from_utf8(uri).ok()?.strip_prefix("file://")?;
            let path = &uri[uri.find('/')?..];
            percent_encoding::percent_decode_str(path)
                .decode_utf8()
                .ok()?
                .into_owned()
        }
        [b"1337", field] => std::str::from_utf8(field)
            .ok()?
            .strip_prefix("CurrentDir=")?
            .to_owned(),
        _ => return None,
    };
    (path.starts_with('/') && !path.contains(char::is_control)).then_some(path)
}

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Project {
    pub branch: String,
    pub changed: bool,
    pub version: String,
}
#[derive(Clone, Default)]
pub struct Metrics {
    pub exit: Option<i32>,
    pub project: Project,
}
#[derive(Default)]
pub struct Session {
    pub metrics: Metrics,
    awaiting_status: bool,
    requested: Option<String>,
    serial: u64,
}
impl Session {
    pub fn start(&mut self) {
        self.awaiting_status = true;
        self.metrics.exit = None;
        self.invalidate();
    }
    pub fn finish(&mut self, code: Option<i32>) {
        if std::mem::take(&mut self.awaiting_status) {
            self.metrics.exit = code;
        }
    }
    fn invalidate(&mut self) {
        self.requested = None;
        self.serial = self.serial.wrapping_add(1);
        self.metrics.project = Project::default();
    }
    pub fn query(&mut self, path: Option<&str>) -> Option<(u64, String)> {
        if path == self.requested.as_deref() {
            return None;
        }
        self.invalidate();
        let path = path?;
        self.requested = Some(path.into());
        Some((self.serial, path.into()))
    }
    pub fn receive(&mut self, serial: u64, project: Project) {
        if serial == self.serial && self.requested.is_some() {
            self.metrics.project = project;
        }
    }
}

fn shorten(p: &Painter, font: &FontId, s: &str, limit: f32) -> String {
    let width = |v: &str| p.layout_no_wrap(v.to_string(), font.clone(), INK).size().x;
    if width(s) <= limit {
        return s.into();
    }
    let mut start = s.len();
    for (i, _) in s.char_indices().rev() {
        if width(&s[i..]) + font.size > limit {
            break;
        }
        start = i;
    }
    if start == s.len() {
        String::new()
    } else {
        format!("…{}", &s[start..])
    }
}

fn chevron(p: &Painter, at: Pos2, h: f32, color: Color32) {
    let d = h * 0.22;
    p.line_segment(
        [at - vec2(d / 2., d), at + vec2(d / 2., 0.)],
        Stroke::new((h * 0.1).max(1.5), color),
    );
    p.line_segment(
        [at + vec2(d / 2., 0.), at + vec2(-d / 2., d)],
        Stroke::new((h * 0.1).max(1.5), color),
    );
}

fn branch_icon(p: &Painter, center: Pos2, h: f32, color: Color32) {
    let a = center + vec2(-h * 0.14, -h * 0.22);
    let b = center + vec2(h * 0.14, -h * 0.13);
    let c = center + vec2(-h * 0.14, h * 0.23);
    let stroke = Stroke::new(1.25, color);
    p.line_segment([a, c], stroke);
    p.line(
        vec![b, b + vec2(0., h * 0.15), c - vec2(0., h * 0.12)],
        stroke,
    );
    for pt in [a, b, c] {
        p.circle_filled(pt, h * 0.09, color);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Glyph {
    Server,
    Folder,
    Branch,
    Version,
}

impl Options {
    pub fn rows(self) -> usize {
        if matches!(self.style, Style::Powerline | Style::Starship) {
            2
        } else {
            1
        }
    }
    // Returns the exact caret origin, shared by the preview and the real input widget.
    pub fn paint(
        self,
        p: &Painter,
        rect: Rect,
        size: f32,
        line: f32,
        shell: &Prompt,
        metrics: &Metrics,
    ) -> Pos2 {
        let accent = self.color();
        let font = FontId::monospace(size);
        let single = self.style == Style::Minimal;
        let ribbon = self.style == Style::Powerline;
        let mut x = rect.left();
        let top = rect.top();
        let mid = top + line * 0.5;
        let mut right = rect.right()
            - if single {
                (rect.width() * 0.4).max(100.)
            } else {
                4.
            };
        let mut inline_status = None;
        let exit = metrics.exit.filter(|_| self.show_status);
        let status = match exit {
            Some(0) => Color32::from_rgb(113, 223, 164),
            Some(_) => Color32::from_rgb(255, 132, 137),
            None => accent,
        };
        if let Some(code) = exit {
            let label = match code {
                0 => "OK".to_owned(),
                n => format!("exit {n}"),
            };
            let w = p.layout_no_wrap(label.clone(), font.clone(), INK).size().x;
            if right - x > w + size * 9. {
                if single {
                    inline_status = Some(label);
                } else {
                    p.text(
                        pos2(right, mid),
                        Align2::RIGHT_CENTER,
                        label,
                        font.clone(),
                        status,
                    );
                }
                right -= w + 14.;
            }
        }
        let project = &metrics.project;
        let branch = if project.changed && !project.branch.is_empty() {
            format!("{} *", project.branch)
        } else {
            project.branch.clone()
        };
        let pieces = [
            (
                Glyph::Server,
                if self.identity {
                    shell.who.as_str()
                } else {
                    ""
                },
                if shell.root {
                    WARN
                } else if self.accent == COLORS[1] {
                    Color32::from_rgb(115, 218, 199)
                } else {
                    ACCENT
                },
            ),
            (Glyph::Folder, shell.path.as_str(), accent),
            (
                Glyph::Branch,
                if self.project { branch.as_str() } else { "" },
                Color32::from_rgb(195, 165, 250),
            ),
            (
                Glyph::Version,
                if self.project {
                    project.version.as_str()
                } else {
                    ""
                },
                WARN,
            ),
        ];
        let mut previous = None;
        for (glyph, text, tint) in pieces {
            if text.is_empty() {
                continue;
            }
            let arrow = if ribbon { line * 0.32 } else { 0. };
            let icon = if single && glyph != Glyph::Branch {
                0.
            } else {
                line * 0.93
            };
            let padding = if ribbon { 6. } else { 0. };
            let gap = if ribbon { 0. } else { size * 0.83 };
            let available = right - x - 2. * padding - arrow - icon - gap;
            let limit = if glyph == Glyph::Server {
                available.min((right - x) * 0.36)
            } else {
                available
            };
            if limit < size * 1.4 || (glyph == Glyph::Server && available < size * 9.) {
                continue;
            }
            let label = shorten(p, &font, text, limit);
            if label.is_empty()
                || (matches!(glyph, Glyph::Branch | Glyph::Version) && text != label)
            {
                continue;
            }
            let w =
                p.layout_no_wrap(label.clone(), font.clone(), INK).size().x + icon + 2. * padding;
            if ribbon {
                let overlap = if previous.is_some() { arrow } else { 0. };
                let r =
                    Rect::from_min_size(pos2(x - overlap, top + 0.5), vec2(w + overlap, line - 1.));
                p.rect_filled(r, 0., tint);
                if let Some(prev) = previous {
                    p.add(Shape::convex_polygon(
                        vec![
                            r.left_top(),
                            r.left_center() + vec2(arrow, 0.),
                            r.left_bottom(),
                        ],
                        prev,
                        Stroke::NONE,
                    ));
                }
                p.add(Shape::convex_polygon(
                    vec![
                        r.right_top(),
                        r.right_center() + vec2(arrow, 0.),
                        r.right_bottom(),
                    ],
                    tint,
                    Stroke::NONE,
                ));
                previous = Some(tint);
            }
            let color = if ribbon {
                if tint.intensity() < 0.52 {
                    Color32::WHITE
                } else {
                    BG
                }
            } else {
                tint
            };
            x += padding;
            if icon > 0. {
                let center = pos2(x + icon * 0.39, mid);
                if glyph == Glyph::Branch {
                    branch_icon(p, center, line, color);
                } else {
                    let name = match glyph {
                        Glyph::Server => "server",
                        Glyph::Folder => "folder",
                        _ => "file-code",
                    };
                    icons::draw(p, name, center, size, color);
                }
                x += icon;
            }
            x = p
                .text(
                    pos2(x, mid),
                    Align2::LEFT_CENTER,
                    label,
                    font.clone(),
                    color,
                )
                .right()
                + padding
                + gap;
            if ribbon {
                x += arrow;
            }
        }
        if let Some(label) = inline_status {
            x = p
                .text(
                    pos2(x, mid),
                    Align2::LEFT_CENTER,
                    label,
                    font.clone(),
                    status,
                )
                .right()
                + 10.;
        }
        let start = if single {
            pos2(x, top)
        } else {
            pos2(rect.left(), top + line)
        };
        if shell.root {
            p.text(
                start + vec2(0., line / 2.),
                Align2::LEFT_CENTER,
                "#",
                font,
                WARN,
            );
        } else {
            chevron(p, start + vec2(line * 0.29, line * 0.5), line, status);
        }
        start + vec2(line * 0.8, 0.)
    }
}

#[test]
fn shell_paths_and_late_results() {
    assert!(Prompt::parse("Password: ").is_none());
    assert!(Prompt::parse("100% ").is_none());
    assert!(Prompt::parse("custom # ").is_none());
    let root = Prompt::parse("[root@host app]# ").unwrap();
    assert!(root.root && root.query_path().is_none());
    let path = Prompt::parse("dev@host:~/a b$ ").unwrap();
    assert_eq!(path.query_path(), Some("~/a b"));
    let mut session = Session::default();
    let (id, _) = session.query(path.query_path()).unwrap();
    assert!(session.query(path.query_path()).is_none());
    session.start();
    session.finish(None);
    let (new_id, _) = session.query(Some("/tmp")).unwrap();
    let project = || Project {
        branch: "main".into(),
        ..Default::default()
    };
    session.receive(id, project());
    assert_eq!(session.metrics.project, Project::default());
    session.receive(new_id, project());
    assert_eq!(session.metrics.project, project());
    session.query(None);
    assert_eq!(session.metrics.project, Project::default());
}
