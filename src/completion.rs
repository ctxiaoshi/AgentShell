use crate::{files::Entry, *};
use std::ops::Range;
use tokio::sync::mpsc::UnboundedSender;

#[derive(PartialEq)]
pub struct Query {
    dir: String,
    prefix: String,
    replace: Range<usize>,
    folders: bool,
    terminal: bool,
    windows: bool,
    separator: char,
    quote: Option<char>,
}

fn byte_pos(line: &str, index: usize) -> usize {
    line.char_indices().nth(index).map_or(line.len(), |v| v.0)
}

fn split(path: &str) -> (&str, &str) {
    path.rfind('/').map_or(("", path), |i| path.split_at(i + 1))
}
impl Query {
    pub fn address(path: &str, caret: usize) -> Option<Self> {
        let windows = prompt::windows_path(path);
        let separator = if windows && path.contains('\\') {
            '\\'
        } else {
            '/'
        };
        let normalized;
        let path = if windows {
            normalized = path.replace('\\', "/");
            normalized.as_str()
        } else {
            path
        };
        let end = byte_pos(path, caret);
        let (dir, prefix) = split(&path[..end]);
        if end == 0 || path[end..].starts_with('/') {
            return None;
        }
        Some(Self {
            dir: if dir.is_empty() {
                ".".into()
            } else {
                dir.into()
            },
            prefix: prefix.into(),
            replace: dir.len()..path.len(),
            folders: true,
            terminal: false,
            windows,
            separator,
            quote: None,
        })
    }
    pub fn shell(line: &str, caret: usize, prompt: &str) -> Option<Self> {
        let current = prompt::Prompt::parse(prompt);
        let windows = current
            .as_ref()
            .is_some_and(|p| prompt::windows_path(&p.path));
        let mut separator = if windows { '\\' } else { '/' };
        let end = byte_pos(line, caret);
        if line[end..].starts_with(|c: char| !c.is_whitespace() && !matches!(c, '\'' | '"')) {
            return None;
        }
        let mut start = 0;
        let mut quote = None;
        let mut escaped = false;
        let mut path = String::new();
        for (i, c) in line[..end].char_indices() {
            if escaped {
                path.push(c);
                escaped = false;
                continue;
            }
            if c == (if windows { '`' } else { '\\' }) && quote != Some('\'') {
                escaped = true;
                continue;
            }
            if quote == Some(c) {
                quote = None;
                path.clear();
                start = i + 1;
                continue;
            }
            if quote.is_none() {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                    path.clear();
                    start = i + 1;
                    continue;
                }
                if c.is_whitespace() || "|;&<>=".contains(c) {
                    start = i + c.len_utf8();
                    path.clear();
                    continue;
                }
            }
            if c == '/' || (windows && c == '\\') {
                start = i + 1;
                separator = c;
                path.push('/');
            } else {
                path.push(c);
            }
        }
        if escaped || path.is_empty() || path.starts_with(['@', '-', '$']) || path.contains("://") {
            return None;
        }
        let cmd = line
            .split_whitespace()
            .find(|t| !matches!(*t, "sudo" | "command" | "env"))?;
        let cmd_lower = cmd.to_ascii_lowercase();
        let cmd = if windows { cmd_lower.as_str() } else { cmd };
        let folders = matches!(cmd, "cd" | "pushd" | "rmdir" | "set-location" | "sl");
        let (parent, prefix) = split(&path);
        if parent.is_empty()
            && (start == 0
                || !folders
                    && !matches!(
                        cmd,
                        "ls" | "ll"
                            | "dir"
                            | "get-childitem"
                            | "gci"
                            | "get-content"
                            | "type"
                            | "get-item"
                            | "cat"
                            | "less"
                            | "head"
                            | "tail"
                            | "vim"
                            | "vi"
                            | "nano"
                            | "cp"
                            | "mv"
                            | "rm"
                            | "du"
                            | "stat"
                            | "source"
                            | "more"
                            | "find"
                            | "touch"
                            | "chmod"
                            | "chown"
                            | "mkdir"
                    ))
        {
            return None;
        }
        let dir = if parent.starts_with('/')
            || parent.starts_with("~/")
            || (windows && prompt::windows_path(parent))
        {
            parent.to_string()
        } else if let Some(cwd) = current.as_ref().and_then(|p| p.query_path()) {
            files::join(&cwd.replace('\\', "/"), parent)
        } else {
            let cwd = prompt
                .trim_end()
                .trim_end_matches(['$', '#', '%', '>', '❯'])
                .trim_end()
                .rsplit(':')
                .next()
                .unwrap_or(".");
            let base = if cwd == "~" || cwd.starts_with("~/") || cwd.starts_with('/') {
                cwd
            } else {
                "."
            };
            files::join(base, parent)
        };
        Some(Self {
            dir,
            prefix: prefix.into(),
            replace: start..end,
            folders,
            terminal: true,
            windows,
            separator,
            quote,
        })
    }
    fn replacement(&self, e: &Entry) -> String {
        let mut text = String::new();
        for c in e.name.chars() {
            match self.quote {
                _ if !self.terminal => {}
                Some('\'') if self.windows && c == '\'' => text.push('\''),
                Some('"') if self.windows && matches!(c, '$' | '`' | '"') => text.push('`'),
                None if self.windows && !(c.is_alphanumeric() || "_-.,:+/@%".contains(c)) => {
                    text.push('`')
                }
                _ if self.windows => {}
                Some('\'') if c == '\'' => {
                    text.push_str(r"'\''");
                    continue;
                }
                Some('"') if matches!(c, '$' | '`' | '"' | '\\') => text.push('\\'),
                None if !(c.is_alphanumeric() || "_-.,:+/@%".contains(c)) => text.push('\\'),
                _ => {}
            }
            text.push(c);
        }
        if e.dir {
            text.push(self.separator);
        }
        text
    }
}
#[derive(Default)]
pub struct Completer {
    query: Option<Query>,
    entries: Vec<Entry>,
    matches: Vec<usize>,
    chosen: Option<usize>,
    moved: bool,
}
pub struct Pick {
    range: Range<usize>,
    value: String,
    pub enter: bool,
}
impl Pick {
    pub fn apply(self, text: &mut String) -> usize {
        text.replace_range(self.range.clone(), &self.value);
        text[..self.range.start + self.value.len()].chars().count()
    }
}
impl Completer {
    pub fn visible(&self) -> bool {
        !self.matches.is_empty()
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    pub fn update(&mut self, q: Option<Query>, tx: &UnboundedSender<Request>) {
        let Some(q) = q else {
            self.reset();
            return;
        };
        if self.query.as_ref().is_none_or(|old| old.dir != q.dir) {
            self.entries.clear();
            let _ = tx.send(Request::Suggest(q.dir.clone(), q.terminal));
        }
        self.query = Some(q);
        self.filter();
    }
    pub fn receive(&mut self, dir: String, entries: Vec<Entry>) {
        if self.query.as_ref().is_some_and(|q| q.dir == dir) {
            self.entries = entries;
            self.filter();
        }
    }
    fn filter(&mut self) {
        self.chosen = None;
        self.matches.clear();
        let Some(q) = &self.query else { return };
        self.matches.extend(
            self.entries
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    (!q.folders || e.dir)
                        && (e.name.starts_with(&q.prefix)
                            || (q.windows
                                && e.name.to_lowercase().starts_with(&q.prefix.to_lowercase())))
                        && (!e.name.starts_with('.') || q.prefix.starts_with('.'))
                        && (e.dir || e.name != q.prefix)
                        && !e.name.contains(char::is_control)
                })
                .map(|(i, _)| i)
                .take(200),
        );
    }
    fn take(&mut self, index: usize, enter: bool) -> Option<Pick> {
        let q = self.query.as_ref()?;
        let e = &self.entries[*self.matches.get(index)?];
        let pick = Pick {
            range: q.replace.clone(),
            value: q.replacement(e),
            enter,
        };
        self.reset();
        Some(pick)
    }
    pub fn keys(&mut self, ctx: &Context) -> Option<Pick> {
        self.query.as_ref()?;
        let key = |k| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        if key(Key::Escape) {
            self.reset();
            return None;
        }
        let n = self.matches.len();
        if n == 0 {
            return None;
        }
        if key(Key::ArrowDown) {
            self.chosen = Some(self.chosen.map_or(0, |i| (i + 1) % n));
            self.moved = true;
        } else if key(Key::ArrowUp) {
            self.chosen = Some(self.chosen.map_or(n - 1, |i| (i + n - 1) % n));
            self.moved = true;
        } else if key(Key::Tab) {
            return self.take(self.chosen.unwrap_or(0), false);
        } else if let Some(i) = self.chosen
            && key(Key::Enter)
        {
            return self.take(i, true);
        }
        None
    }
    pub fn popup(&mut self, ui: &Ui, pos: Pos2) -> Option<Pick> {
        let ctx = ui.ctx();
        if self.matches.is_empty() {
            return None;
        }
        let terminal = self.query.as_ref()?.terminal;
        let width = if terminal { 300. } else { 238. };
        const ROW: f32 = 28.;
        let rows = self.matches.len().min(if terminal { 7 } else { 12 });
        let (pos, height) = popup_bounds(ctx, pos, width, ROW, rows);
        let mut picked = None;
        let area = Area::new(ui.scope_id().with(("paths", terminal)))
            .order(Order::Foreground)
            .movable(false)
            .fixed_pos(pos)
            .fade_in(false)
            .show(ctx, |ui| {
                Frame::popup(ui.style())
                    .fill(PANEL)
                    .inner_margin(5)
                    .stroke(Stroke::new(1., BORDER))
                    .show(ui, |ui| {
                        // Area remembers its last size. A max height alone cannot
                        // grow a popup that previously held just one or two rows.
                        ui.set_width(width);
                        ui.set_height(height);
                        ui.spacing_mut().item_spacing.y = 0.;
                        ScrollArea::vertical()
                            .min_scrolled_height(ROW)
                            .id_salt("suggest")
                            .show(ui, |ui| {
                                for (i, j) in self.matches.iter().enumerate() {
                                    let e = &self.entries[*j];
                                    let (r, response) = ui.allocate_exact_size(
                                        vec2(ui.available_width(), ROW),
                                        Sense::click(),
                                    );
                                    let selected = self.chosen == Some(i);
                                    if selected || response.hovered() {
                                        ui.painter().rect_filled(
                                            r,
                                            4.,
                                            if selected { SELECTED } else { BORDER },
                                        );
                                    }
                                    if selected && self.moved {
                                        response.scroll_to_me(None);
                                    }
                                    let (name, color) = panels::icon(e);
                                    icons::draw(
                                        ui.painter(),
                                        name,
                                        r.left_center() + vec2(15., 0.),
                                        15.,
                                        color,
                                    );
                                    ui.painter_at(r).text(
                                        r.left_center() + vec2(31., 0.),
                                        Align2::LEFT_CENTER,
                                        &e.name,
                                        FontId::monospace(13.),
                                        INK,
                                    );
                                    if response.on_hover_cursor(CursorIcon::PointingHand).clicked()
                                    {
                                        picked = Some(i);
                                    }
                                }
                            });
                    });
            });
        self.moved = false;
        if ctx.input(|i| i.pointer.primary_pressed()) && !area.response.contains_pointer() {
            self.reset();
        }
        picked.and_then(|i| self.take(i, false))
    }
}

pub(super) fn popup_bounds(
    ctx: &Context,
    mut pos: Pos2,
    width: f32,
    row: f32,
    rows: usize,
) -> (Pos2, f32) {
    const INSET: f32 = 12.; // Two 5-point margins and a 1-point border.
    let bounds = ctx.content_rect();
    let below = bounds.bottom() - pos.y - INSET - 4.;
    let above = pos.y - 32. - bounds.top() - INSET - 4.;
    let flip = below < row * rows as f32 && above > below;
    let space = if flip { above } else { below };
    let height = row * (space / row).floor().clamp(1., rows as f32);
    if flip {
        pos.y -= height + INSET + 32.;
    }
    pos.x = pos.x.min(bounds.right() - width - 22.);
    (pos, height)
}

#[test]
fn address_popup_grows_after_a_short_list() {
    let ctx = Context::default();
    let mut menu = Completer::default();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut draw = |count: usize, height| {
        menu.update(Query::address("/", 1), &tx);
        menu.receive(
            "/".into(),
            (0..count)
                .map(|i| Entry {
                    name: format!("dir{i}"),
                    link: false,
                    dir: true,
                    size: 0,
                })
                .collect(),
        );
        let mut rect = Rect::NOTHING;
        for _ in 0..3 {
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., height))),
                    ..Default::default()
                },
                |ui| {
                    let id = ui.scope_id().with(("paths", false));
                    menu.popup(ui, pos2(500., 80.));
                    rect = ctx.memory(|m| m.area_rect(id)).unwrap();
                },
            );
            out.textures_delta.clear();
        }
        rect
    };
    let short = draw(2, 700.);
    let long = draw(30, 700.);
    let small = draw(30, 280.);
    assert!(long.height() >= 12. * 28., "{short:?} -> {long:?}");
    assert!(small.top() >= 80. && small.bottom() <= 280., "{small:?}");
    assert_eq!(draw(2, 700.).height(), short.height());
}

#[test]
fn windows_paths_and_spaces() {
    let prompt = r"PS C:\Users\dev> ";
    let line = r"cd C:\Pro";
    let q = Query::shell(line, line.chars().count(), prompt).unwrap();
    assert!(q.folders && q.windows);
    assert_eq!((&*q.dir, &*q.prefix), ("C:/", "Pro"));
    let entry = Entry {
        name: "Program Files".into(),
        dir: true,
        size: 0,
        link: false,
    };
    assert_eq!(q.replacement(&entry), "Program\x60 Files\\");
    let q = Query::address(r"C:\Pro", 6).unwrap();
    assert_eq!(q.replacement(&entry), "Program Files\\");
    let line = r"Set-Location .\Pro";
    let q = Query::shell(line, line.chars().count(), prompt).unwrap();
    assert_eq!(q.dir, "C:/Users/dev/./");
    assert!(q.folders);
}

#[test]
fn address_selection() {
    let mut m = Completer::default();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut text = "/用户/数".to_owned();
    m.update(Query::address(&text, text.chars().count()), &tx);
    assert!(matches!(rx.try_recv(),Ok(Request::Suggest(d,false)) if d=="/用户/"));
    let entries = ["数据", "数字", "数学"]
        .into_iter()
        .map(|name| Entry {
            name: name.into(),
            link: false,
            dir: name != "数学",
            size: 0,
        })
        .collect();
    m.receive("/用户/".into(), entries);
    m.receive("/old".into(), vec![]);
    let ctx = Context::default();
    for key in [Key::ArrowUp, Key::Enter] {
        let mut out = ctx.run_ui(
            RawInput {
                events: vec![Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                if let Some(pick) = m.keys(ui.ctx()) {
                    assert!(pick.enter);
                    pick.apply(&mut text);
                }
            },
        );
        out.textures_delta.clear();
    }
    assert_eq!(text, "/用户/数字/");
}
