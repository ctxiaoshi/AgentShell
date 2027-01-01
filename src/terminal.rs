use crate::{
    ACCENT, BG, INK,
    ai::{self, Route},
    remote::Request,
};
use eframe::egui::{self, *};
use tokio::sync::mpsc::UnboundedSender;
use vt100::{Color, Parser};
type Sender = UnboundedSender<Request>;
const GOLD: Color32 = Color32::from_rgb(249, 207, 111);
const BLUE: Color32 = Color32::from_rgb(113, 183, 255);
use crate::markdown::{self, Part};
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};
type ResultTx = tokio::sync::oneshot::Sender<Option<String>>;
struct Run {
    prompt: String,
    windows_row: Option<u16>,
    capture: Parser,
    reply: ResultTx,
    seen_line: bool,
    done: bool,
    start: Instant,
    last: Instant,
}

// ConPTY sometimes pads a table or an echoed command to the last cell and
// relies on auto-wrap. Separate those rows when archiving the styled history.
fn windows_text(s: &vt100::Screen, skip: usize) -> String {
    let mut text = String::new();
    let cursor = usize::from(s.cursor_position().0);
    for (i, row) in s.rows(0, s.size().1).enumerate().skip(skip) {
        let padded = i != cursor && row.ends_with("  ");
        text.push_str(if padded {
            row.trim_end_matches(' ')
        } else {
            &row
        });
        if padded || !s.row_wrapped(i as u16) {
            text.push('\n');
        }
    }
    text.truncate(text.trim_end_matches('\n').len());
    text
}
type Point = (u16, u16);
#[derive(Default)]
struct Selection {
    grid: Option<(Point, Point)>,
    input: String,
    labels: bool,
    copying: bool,
}
impl Selection {
    fn handle(&mut self, ui: &Ui, rect: Rect, active: bool, screen: &vt100::Screen) -> bool {
        let inside = ui.rect_contains_pointer(rect);
        let (left, right, copy) = ui.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.secondary_pressed(),
                i.events.iter().any(|e| matches!(e, Event::Copy)),
            )
        });
        self.copying = false;
        if left {
            self.grid = None;
            self.input.clear();
            self.labels = inside;
        }
        let secondary = right && inside;
        if !(secondary || copy && active) {
            return false;
        }
        if let Some((a, b)) = self.grid.take() {
            let (start, end) = (a.min(b), a.max(b));
            let text = screen.contents_between(start.0, start.1, end.0, end.1);
            if !text.is_empty() {
                ui.ctx().copy_text(text);
                self.copying = true;
                return false;
            }
        }
        if !self.input.is_empty() {
            if secondary {
                ui.ctx().copy_text(self.input.clone());
            }
            self.copying = true;
        } else if self.labels
            && ui
                .ctx()
                .plugin::<egui::text_selection::LabelSelectionState>()
                .lock()
                .has_selection()
        {
            if secondary {
                ui.input_mut(|i| i.events.push(Event::Copy));
            }
            self.copying = true;
        }
        secondary && active && !self.copying
    }
    fn drag(
        &mut self,
        ui: &Ui,
        response: &Response,
        layout: &[GridRow],
        screen: &vt100::Screen,
        cell: f32,
    ) {
        if !(response.dragged_by(PointerButton::Primary)
            || response.drag_stopped_by(PointerButton::Primary))
        {
            return;
        }
        let (_, cols) = screen.size();
        let locate = |p: Pos2| {
            let row = layout.partition_point(|r| r.top <= p.y).saturating_sub(1);
            let origin = &layout[row];
            let row = row as u16;
            let mut col = if p.y < origin.start.y {
                0
            } else {
                origin
                    .col
                    .saturating_add(((p.x - origin.start.x) / cell).round() as u16)
                    .min(cols)
            };
            if screen
                .cell(row, col)
                .is_some_and(|v| v.is_wide_continuation())
            {
                col = col.saturating_sub(1);
            }
            (row, col)
        };
        let start = ui
            .input(|i| i.pointer.press_origin())
            .map(locate)
            .or(self.grid.map(|v| v.0));
        if let (Some(from), Some(pos)) = (start, response.interact_pointer_pos()) {
            self.grid = Some((from, locate(pos)));
        }
    }
}
// Preserve the prompt that accompanied a submission. A later cd or command
// result must not change the path, branch or exit status on earlier rows.
#[derive(Clone)]
struct Echo {
    text: String,
    question: bool,
    prefix: usize,
    col: u16,
    shell: crate::prompt::Prompt,
    metrics: crate::prompt::Metrics,
}
#[derive(Clone)]
struct TabCompletion {
    // The shell owns the edit buffer after Tab. Only the prompt is stable.
    echo: Echo,
    finishing: bool,
}
impl TabCompletion {
    fn matches(&self, row: &str) -> bool {
        row.starts_with(&self.echo.text[..self.echo.prefix])
    }
}
struct ClearEcho {
    line: String,
    command: String,
    saw_newline: bool,
}
struct Grid {
    rect: Rect,
    layout: Vec<GridRow>,
}
struct GridRow {
    top: f32,
    start: Pos2,
    col: u16,
    prefix: usize,
}

// Match actual submitted lines, not arbitrary program output resembling a prompt.
// Consume equal commands in order, including when a row moves into scrollback.
#[derive(Default)]
struct Echoes<'a>(HashMap<&'a str, VecDeque<&'a Echo>>);
impl<'a> Echoes<'a> {
    fn take(&mut self, line: &str) -> Option<&'a Echo> {
        self.0.get_mut(line.trim_end())?.pop_front()
    }
}
pub struct Terminal {
    pub(super) viewport: Vec2,
    selection: Selection,
    pub paths: crate::completion::Completer,
    vt: Parser<crate::prompt::ShellSignals>,
    cwd: Option<String>,
    cd_target: Option<String>,
    pub options: crate::prompt::Options,
    pub decoration: crate::prompt::Session,
    echoes: VecDeque<Echo>,
    echo_pending: bool,
    completion: Option<TabCompletion>,
    clear_echo: Option<ClearEcho>,
    parts: VecDeque<Part>,
    streaming: bool,
    back: String,
    // Rows reserved for ConPTY's absolute coordinates after an inline reply.
    padding: usize,
    hidden_rows: usize,
    ignore_scroll_tail: bool,
    dirty: bool,
    running: Option<Run>,
    offer: Option<(bool, ResultTx)>,
    pub size: f32,
    // Byte range of the active @ and its query, excluding any text after the caret.
    mention: std::ops::Range<usize>,
    pub cursor_target: Option<usize>,
    pub line: String,
    pub refs: Vec<String>,
    pub anchor: Pos2,
    pub commands: crate::commands::Commands,
    history: Vec<String>,
    draft: (String, Vec<String>),
    index: usize,
    pending: bool,
    executing: Option<Instant>,
    pub(super) user_exit: bool,
    pub focus: bool,
    pub picking: bool,
    composing: bool,
    pub busy: bool,
}
pub enum Action {
    Submit(Route),
    Pick,
    PickKey(Key),
}

fn color(c: Color, default: Color32) -> Color32 {
    match c {
        Color::Default => default,
        Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
        // ANSI 90 (bright black) is PowerShell's default parameter colour.
        // Mapping it to ANSI 30 made it almost invisible against our background.
        Color::Idx(8) if default == INK => Color32::from_rgb(170, 184, 205),
        Color::Idx(i @ 0..=15) => [
            Color32::from_gray(40),
            Color32::LIGHT_RED,
            ACCENT,
            GOLD,
            BLUE,
            Color32::from_rgb(205, 153, 254),
            Color32::LIGHT_BLUE,
            INK,
        ][(i % 8) as usize],
        Color::Idx(i @ 16..=231) => {
            let v = i - 16;
            let q = |i: u8| if i == 0 { 0 } else { 55 + i * 40 };
            Color32::from_rgb(q(v / 36), q(v / 6 % 6), q(v % 6))
        }
        Color::Idx(i) => Color32::from_gray(8 + (i - 232) * 10),
    }
}
fn prompt(s: &str) -> bool {
    s.trim_end()
        .ends_with(['$', '#', '%', '>', '❯', '➜', 'λ', '➤', '›'])
}

// Draw only in the transcript UI. These dots never enter the PTY or AI context.
fn show_activity(ui: &mut Ui, label: &str, size: f32) {
    let (rect, _) = ui.allocate_exact_size(
        vec2(ui.available_width(), (size * 1.6).max(24.)),
        Sense::hover(),
    );
    if !ui.is_rect_visible(rect) {
        return;
    }
    let phase = ui.input(|i| (i.time * 5.0) as f32);
    let pen = ui.painter_at(rect);
    for i in 0..3 {
        let pulse = 0.5 + 0.5 * (phase - i as f32 * 1.1).sin();
        let center = rect.left_center() + vec2(4. + 7. * i as f32, 1. - 2. * pulse);
        pen.circle_filled(
            center,
            1.8 + pulse * 0.6,
            ACCENT.gamma_multiply(0.4 + 0.6 * pulse),
        );
    }
    pen.text(
        rect.left_center() + vec2(28., 0.),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(markdown::reply_size(size).min(14.)),
        crate::MUTED,
    );
    ui.ctx().request_repaint_after(Duration::from_millis(32));
}
// Only infer literal cd arguments, and only use them after a matching prompt.
fn cd_target(command: &str, cwd: Option<&str>) -> Option<String> {
    let args = command
        .trim()
        .strip_prefix("cd")?
        .strip_prefix(char::is_whitespace)?
        .trim();
    let args = args.strip_prefix("-- ").unwrap_or(args).trim();
    let path = if let Some(inner) = args.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        if inner.contains('\'') {
            return None;
        }
        inner
    } else {
        let quoted = args.strip_prefix('"').and_then(|s| s.strip_suffix('"'));
        let literal = quoted.unwrap_or(args);
        if literal.contains(['$', '`', '\\', '"', '\''])
            || (quoted.is_none()
                && (literal.contains(char::is_whitespace)
                    || literal.contains([';', '|', '&', '>', '<', '*', '?', '{', '(', '['])))
        {
            return None;
        }
        literal
    };
    if path.is_empty() || path.starts_with('-') || path.contains(char::is_control) {
        return None;
    }
    if path.starts_with('/') || path.starts_with("~/") {
        Some(path.to_owned())
    } else if path == ".." {
        let (parent, _) = cwd?.trim_end_matches('/').rsplit_once('/')?;
        Some(if parent.is_empty() {
            "/".into()
        } else {
            parent.into()
        })
    } else {
        Some(crate::files::join(cwd?, path))
    }
}
fn command_input(event: &Event) -> bool {
    match event {
        Event::Text(text)
        | Event::Paste(text)
        | Event::Ime(ImeEvent::Commit(text) | ImeEvent::Preedit { text, .. }) => !text.is_empty(),
        Event::Cut => true,
        Event::Key {
            key:
                Key::Backspace
                | Key::Delete
                | Key::Enter
                | Key::Tab
                | Key::ArrowUp
                | Key::ArrowDown
                | Key::ArrowLeft
                | Key::ArrowRight
                | Key::Home
                | Key::End,
            pressed: true,
            modifiers,
            ..
        } => modifiers.is_none(),
        _ => false,
    }
}

fn raw_bytes(event: &Event, bracketed: bool) -> Option<Vec<u8>> {
    match event {
        Event::Paste(t) => {
            // Never synthesize Enter in an unbracketed shell or password prompt.
            let clean: String = t
                .chars()
                .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                .collect();
            Some(if bracketed {
                format!("\x1b[200~{clean}\x1b[201~").into_bytes()
            } else {
                clean
                    .trim_end_matches('\n')
                    .replace(['\n', '\t'], " ")
                    .into_bytes()
            })
        }
        Event::Text(t) | Event::Ime(egui::ImeEvent::Commit(t)) => Some(t.as_bytes().to_vec()),
        Event::Copy => Some(vec![3]),
        Event::Cut => Some(vec![24]),
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => {
            if modifiers.ctrl
                && let Some(c) = key.name().bytes().next()
                && key.name().len() == 1
                && c.is_ascii_alphabetic()
            {
                return Some(vec![c.to_ascii_uppercase() - 64]);
            }
            let s = match key {
                Key::Enter => "\r",
                Key::Backspace => "\x7f",
                Key::Tab => "\t",
                Key::Escape => "\x1b",
                Key::ArrowUp => "\x1b[A",
                Key::ArrowDown => "\x1b[B",
                Key::ArrowLeft => "\x1b[D",
                Key::ArrowRight => "\x1b[C",
                Key::Home => "\x1b[H",
                Key::End => "\x1b[F",
                Key::Delete => "\x1b[3~",
                Key::PageUp => "\x1b[5~",
                Key::PageDown => "\x1b[6~",
                _ => return None,
            };
            Some(s.as_bytes().to_vec())
        }
        _ => None,
    }
}
impl Default for Terminal {
    fn default() -> Self {
        Self {
            selection: Selection::default(),
            viewport: Vec2::ZERO,
            paths: Default::default(),
            size: 14.,
            parts: VecDeque::new(),
            streaming: false,
            back: String::new(),
            padding: 0,
            hidden_rows: 0,
            dirty: true,
            running: None,
            offer: None,
            mention: 0..0,
            cursor_target: None,
            vt: Parser::new_with_callbacks(30, 90, 1500, Default::default()),
            cwd: None,
            cd_target: None,
            options: Default::default(),
            decoration: Default::default(),
            echoes: Default::default(),
            echo_pending: false,
            completion: None,
            clear_echo: None,
            line: String::new(),
            refs: vec![],
            anchor: Pos2::ZERO,
            commands: Default::default(),
            ignore_scroll_tail: false,
            history: vec![],
            draft: Default::default(),
            index: 0,
            pending: true,
            executing: None,
            user_exit: false,
            focus: true,
            picking: false,
            composing: false,
            busy: false,
        }
    }
}
impl Terminal {
    // Readline can extend a word, print candidates and redraw the edited line
    // in one packet. Capture the *actual* echo before LF can scroll it away.
    fn process_output(&mut self, mut data: &[u8]) {
        while let Some(tab) = &self.completion {
            let Some(end) = data.iter().position(|&b| b == b'\n') else {
                break;
            };
            self.vt.process(&data[..end]);
            let screen = self.vt.screen();
            if screen.alternate_screen() || self.vt.callbacks().erased_history {
                self.completion = None;
                data = &data[end..];
                break;
            }
            let last = screen.cursor_position().0;
            let mut first = last;
            while first > 0 && screen.row_wrapped(first - 1) {
                first -= 1;
            }
            let text: String = screen
                .rows(0, screen.size().1)
                .skip(first.into())
                .take(usize::from(last - first) + 1)
                .collect();
            let finishing = tab.finishing;
            if tab.matches(&text) && text.len() <= tab.echo.prefix + 8192 {
                self.remember_echo(Echo {
                    text,
                    ..tab.echo.clone()
                });
            }
            self.vt.process(b"\n");
            data = &data[end + 1..];
            if finishing {
                self.completion = None;
            }
        }
        self.vt.process(data);
    }
    pub fn output(&mut self, data: &[u8]) {
        self.selection.grid = None;
        self.paths.reset();
        let previous_cursor = self.vt.screen().cursor_position();
        self.process_output(data);
        if std::mem::take(&mut self.vt.callbacks_mut().erased_history) {
            self.clear_history();
        }
        // OSC and the visible prompt can arrive in separate SSH packets.
        let reported = self.vt.callbacks().directory.as_ref();
        self.dirty = true;
        let s = self.vt.screen();
        let (r, c) = s.cursor_position();
        let row = s
            .rows(0, c.min(s.size().1))
            .nth(r.into())
            .unwrap_or_default();
        self.pending = !prompt(&row);
        if let Some(tab) = &self.completion {
            let full = s.rows(0, s.size().1).nth(r.into()).unwrap_or_default();
            if s.alternate_screen() {
                self.completion = None;
            } else if tab.matches(&full) && full.len() > tab.echo.prefix {
                // Home or a literal '#' at the end of a filename isn't a new prompt.
                self.pending = true;
                if full.len() >= tab.echo.text.len() || !tab.echo.text.starts_with(&full) {
                    self.echo_pending = false;
                }
            } else if !self.pending && !tab.matches(&full) && !tab.echo.text.starts_with(&full) {
                // The shell can redraw just the prompt in one packet, followed
                // by the edit buffer in another. Keep the template across both.
                self.completion = None;
            }
        }
        if !self.pending
            && !s.alternate_screen()
            && (previous_cursor != (r, c)
                || data.contains(&b'\n')
                || self.vt.callbacks().exit.is_some())
        {
            self.executing = None;
            self.user_exit = false;
        }
        if let Some(clear) = &mut self.clear_echo {
            clear.saw_newline |= data.contains(&b'\n');
        }
        if !self.pending || data.contains(&b'\n') || s.alternate_screen() {
            self.echo_pending = false;
        }
        let has_report = reported.is_some();
        if let Some(dir) = reported {
            self.cwd = Some(dir.clone());
            self.cd_target = None;
        }
        if !self.pending && !s.alternate_screen() {
            let mut first = r;
            while first > 0 && s.row_wrapped(first - 1) {
                first -= 1;
            }
            let mut full: String = s
                .rows(0, s.size().1)
                .skip(first.into())
                .take((r - first).into())
                .collect();
            full.push_str(&row);
            // Virtual environments commonly prepend the name to the shell prompt.
            let full = full
                .strip_prefix('(')
                .and_then(|p| p.split_once(") "))
                .map_or(full.as_str(), |(_, p)| p);
            if let Some(shell) = crate::prompt::Prompt::parse(full) {
                let code = self.vt.callbacks().exit;
                self.decoration.finish(code);
                if !has_report && let Some(path) = shell.query_path() {
                    self.cwd = Some(path.to_owned());
                } else if let Some(target) = self.cd_target.take()
                    && code.is_none_or(|n| n == 0)
                    && target.trim_end_matches('/').rsplit('/').next() == Some(&shell.path)
                {
                    // A short [user@host dir] prompt confirms the expected leaf.
                    self.cwd = Some(target);
                }
                self.cd_target = None;
            }
        }
        if let Some(run) = &mut self.running {
            run.capture.process(data);
            run.seen_line |=
                data.contains(&b'\n') || run.windows_row.is_some_and(|start| r != start);
            run.last = Instant::now();
            let prefix = run
                .prompt
                .split_once(':')
                .map_or(run.prompt.as_str(), |v| v.0);
            run.done = run.seen_line
                && !s.alternate_screen()
                && !self.pending
                && (row.trim_end() == run.prompt.trim_end()
                    || (crate::prompt::Prompt::parse(&run.prompt)
                        .is_some_and(|p| crate::prompt::windows_path(&p.path))
                        && crate::prompt::Prompt::parse(&row)
                            .is_some_and(|p| crate::prompt::windows_path(&p.path)))
                    || (prefix.contains('@')
                        && row.starts_with(prefix)
                        && row.trim_end().chars().last() == run.prompt.trim_end().chars().last()));
        }
        if s.alternate_screen() {
            self.clear_echo = None;
        } else if !self.pending {
            self.vt.callbacks_mut().directory = None;
            if self.clear_echo.is_some() {
                self.finish_clear();
            }
        }
    }
    pub fn awaiting(&self) -> bool {
        self.offer.as_ref().is_some_and(|p| !p.0)
    }
    fn activity(&self) -> Option<&'static str> {
        if self.vt.screen().alternate_screen() || self.offer.is_some() {
            return None;
        }
        if let Some(run) = &self.running {
            return Some(if run.done {
                "正在分析结果"
            } else {
                "正在执行命令"
            });
        }
        if self.pending
            && self
                .executing
                .is_some_and(|t| t.elapsed() >= Duration::from_millis(180))
        {
            return Some("正在执行命令");
        }
        if !self.busy {
            return None;
        }
        Some(if self.streaming {
            "正在回答"
        } else if matches!(self.parts.back(), Some(Part::Command(_, "已发送至终端"))) {
            "正在分析结果"
        } else {
            "等待模型回复"
        })
    }
    pub fn directory(&self) -> Option<&str> {
        self.cwd.as_deref()
    }
    pub fn run_automatic(&mut self, tx: &Sender) {
        if self.offer.as_ref().is_some_and(|p| p.0) {
            self.decide(tx, true);
        }
    }
    pub fn limit_permissions(&mut self, access: ai::Access) {
        if let Some((auto, _)) = &mut self.offer
            && let Some(Part::Command(cmd, _)) = self.parts.back()
        {
            *auto &= access.permits(cmd);
        }
    }
    pub fn direct(&self) -> bool {
        self.running.is_some() || self.vt.screen().alternate_screen() || self.pending
    }
    pub fn set_dimensions(&mut self, rows: u16, cols: u16) {
        self.selection.grid = None;
        self.vt.screen_mut().set_size(rows, cols);
        self.dirty = true;
    }
    pub fn mention_filter(&self) -> Option<&str> {
        self.line.get(self.mention.clone())?.strip_prefix('@')
    }
    pub fn replace_mention(&mut self, text: &str) {
        let start = self.mention.start;
        self.line.replace_range(self.mention.clone(), text);
        self.mention.end = start + text.len();
        self.cursor_target = Some(self.line[..self.mention.end].chars().count());
        self.focus = true;
    }
    pub fn dimensions(&self) -> (u16, u16) {
        self.vt.screen().size()
    }
    pub fn cursor_report(&mut self) -> Option<Vec<u8>> {
        self.vt
            .callbacks_mut()
            .cursor
            .take()
            .map(|(r, c)| format!("\x1b[{};{}R", r + 1, c + 1).into_bytes())
    }
    pub fn disconnected(&mut self) {
        self.completion = None;
        self.executing = None;
        self.user_exit = false;
        self.clear_echo = None;
        self.vt.callbacks_mut().directory = None;
        self.cwd = None;
        self.cd_target = None;
        self.decoration = Default::default();
        self.stop();
        self.paths.reset();
        if self.vt.screen().alternate_screen() {
            self.vt.process(b"\x1b[?1049l");
        }
        self.vt.process(b"\x1b[0m\x1b[?25h\r\n");
        self.dirty = true;
        self.pending = true;
        self.picking = false;
        self.focus = true;
    }

    fn backfill(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let s = self.vt.screen_mut();
        let (rows, cols) = s.size();
        let mut groups = vec![];
        let mut offset = 0;
        while offset < 1500 {
            s.set_scrollback(offset + rows as usize);
            let n = s.scrollback().saturating_sub(offset);
            if n == 0 {
                break;
            }
            groups.push(s.rows(0, cols).take(n).collect::<Vec<_>>().join("\n"));
            offset += n;
        }
        s.set_scrollback(0);
        groups.reverse();
        self.back = groups.join("\n");
        self.hidden_rows = 0;
        if self.padding > 0 && !s.alternate_screen() {
            let skip = offset
                .min(self.padding)
                .min(self.back.bytes().take_while(|&b| b == b'\n').count());
            self.back.drain(..skip);
            let visible = self
                .padding
                .saturating_sub(offset)
                .min(s.cursor_position().0.into());
            self.hidden_rows = s
                .rows(0, cols)
                .take(visible)
                .take_while(|row| row.is_empty())
                .count();
            if self.hidden_rows < self.padding.saturating_sub(offset) {
                self.padding = offset + self.hidden_rows;
            }
        }
    }
    fn visible_screen(&self) -> String {
        if !self.vt.screen().alternate_screen()
            && self.cwd.as_deref().is_some_and(crate::prompt::windows_path)
        {
            return windows_text(self.vt.screen(), self.hidden_rows);
        }
        let mut text = self.vt.screen().contents();
        let skip = text
            .bytes()
            .take(self.hidden_rows)
            .take_while(|&b| b == b'\n')
            .count();
        text.drain(..skip);
        text
    }
    fn live(&mut self) -> String {
        self.backfill();
        if self.back.is_empty() {
            self.visible_screen()
        } else {
            format!("{}\n{}", self.back, self.visible_screen())
        }
    }
    pub fn context(&mut self, limit: usize) -> String {
        let live = self.live();
        let mut count = live.chars().count();
        let mut sources = vec![live.as_str()];
        for part in self.parts.iter().rev() {
            if count >= limit {
                break;
            }
            count += part.source().chars().count() + 1;
            sources.push(part.source());
        }
        sources.reverse();
        ai::tail(&sources.join("\n"), limit).to_owned()
    }
    pub fn screen_text(&mut self, lines: Option<usize>) -> String {
        self.backfill();
        let s = self.vt.screen();
        if lines.is_none() && (s.alternate_screen() || self.parts.is_empty()) {
            return self.visible_screen();
        }
        let count = lines.unwrap_or(usize::from(s.size().0)).max(1);
        let text = if s.alternate_screen() {
            s.contents()
        } else {
            self.context(128 * 1024)
        };
        let start = text
            .rmatch_indices('\n')
            .nth(count - 1)
            .map_or(0, |(i, _)| i + 1);
        text[start..].to_owned()
    }
    // Capture a render-only copy. Never feed input to a live PTY, reveal an
    // unsent draft, or move the user's scroll position for an MCP screenshot.
    pub fn snapshot(&self) -> Self {
        let mut copy = Self {
            viewport: self.viewport,
            size: self.size,
            options: self.options,
            commands: self.commands.clone(),
            pending: self.direct(),
            busy: self.busy,
            parts: self.parts.clone(),
            echoes: self.echoes.clone(),
            echo_pending: self.echo_pending,
            completion: self.completion.clone(),
            padding: self.padding,
            ..Default::default()
        };
        *copy.vt.screen_mut() = self.vt.screen().clone();
        copy.decoration.metrics = self.decoration.metrics.clone();
        copy
    }
    fn prompt_line(&self) -> String {
        let s = self.vt.screen();
        let (r, c) = s.cursor_position();
        let mut text = s
            .rows(0, c.min(s.size().1))
            .nth(r.into())
            .unwrap_or_default();
        // ConPTY can advance over empty cells instead of printing the final
        // space. Those cells become spaces once the command is echoed.
        let blanks = (0..c.min(s.size().1))
            .rev()
            .take_while(|&x| {
                s.cell(r, x)
                    .is_some_and(|v| !v.has_contents() && !v.is_wide_continuation())
            })
            .count();
        text.extend(std::iter::repeat_n(' ', blanks));
        text
    }
    pub fn clear(&mut self) {
        if self.busy || self.vt.screen().alternate_screen() {
            return;
        }
        self.clear_display();
    }
    fn clear_display(&mut self) {
        self.clear_echo = None;
        let last = self.prompt_line();
        self.restart_grid(&last);
        self.clear_history();
    }
    fn restart_grid(&mut self, last: &str) {
        let modes = self.vt.screen().input_mode_formatted();
        let (r, c) = self.dimensions();
        let row = self.vt.screen().cursor_position().0;
        self.padding = if crate::prompt::Prompt::parse(last)
            .is_some_and(|p| crate::prompt::windows_path(&p.path))
        {
            usize::from(row)
        } else {
            0
        };
        self.vt = Parser::new_with_callbacks(r, c, 1500, Default::default());
        self.vt.process(&modes);
        if self.padding != 0 {
            self.vt
                .process(format!("\x1b[{};1H", self.padding + 1).as_bytes());
        }
        self.vt.process(last.as_bytes());
        self.back.clear();
        self.dirty = true;
    }
    // Some PTYs echo the command after the local clear, then only erase
    // scrollback or erase from the cursor down. Wait for the new prompt.
    fn finish_clear(&mut self) {
        let live = self.live();
        // A mode change alone can leave the old prompt in place before the
        // echo arrives. Don't consume the pending clear on that packet.
        let Some((above, _)) = live.rsplit_once('\n') else {
            if self
                .clear_echo
                .as_ref()
                .is_some_and(|echo| echo.saw_newline)
            {
                self.clear_echo = None;
            }
            return;
        };
        let Some(echo) = self.clear_echo.take() else {
            return;
        };
        let above = above.trim();
        if !above.is_empty() && above != echo.line.trim() && above != echo.command.trim() {
            return; // Keep errors, shell hooks and any unrelated output.
        }
        let s = self.vt.screen();
        let (r, c) = s.cursor_position();
        let (rows, cols) = s.size();
        if r > 0 && s.row_wrapped(r - 1) {
            return;
        }
        // Rebuild only the screen, never inject a synthetic escape into the
        // live decoder (a packet can end halfway through a control sequence).
        let mut fresh = Parser::new(rows, cols, 1500);
        fresh.process(&s.state_formatted());
        if r > 0 {
            fresh.process(format!("\x1b[H\x1b[{r}M\x1b[1;{}H", c + 1).as_bytes());
        }
        std::mem::swap(self.vt.screen_mut(), fresh.screen_mut());
        self.back.clear();
        self.dirty = true;
    }
    fn clear_history(&mut self) {
        self.streaming = false;
        self.back.clear();
        // Do not strand an AI approval if the remote sends ED 3 asynchronously.
        let keep = if self.offer.is_some() { 2 } else { 0 };
        self.parts.drain(..self.parts.len().saturating_sub(keep));
        self.echoes.clear();
        self.completion = None;
        self.echo_pending = false;
        self.selection = Selection::default();
        self.dirty = true;
    }
    fn freeze(&mut self, question: &str) {
        if self.vt.screen().alternate_screen() || self.pending {
            return;
        }
        let last = self.prompt_line();
        let mut body = self.live();
        if question.is_empty() {
            if body.trim_end() == last.trim_end() {
                return;
            }
            if let Some(prefix) = body.trim_end().strip_suffix(last.trim_end()) {
                body = prefix.trim_end().into();
            }
        } else {
            self.record_prompt(&last, question, true);
            while body.ends_with(' ') {
                body.pop();
            }
            body.extend(std::iter::repeat_n(
                ' ',
                last.len() - last.trim_end_matches(' ').len(),
            ));
            body.push_str(question)
        }
        if !body.is_empty() {
            self.parts.push_back(Part::Shell(body));
        }
        self.restart_grid(&last);
        let mut bytes = 0;
        for part in self.parts.iter().rev() {
            bytes += part.source().len()
        }
        while self.parts.len() > 60 || bytes > 384000 {
            if let Some(old) = self.parts.pop_front() {
                bytes -= old.source().len()
            } else {
                break;
            }
        }
    }
    pub fn begin_question(&mut self, question: &str) {
        self.freeze(question);
        self.busy = true;
    }
    pub fn append_answer(&mut self, chunk: &str) {
        if !self.streaming {
            // Only output produced since submission (e.g. an agent command).
            self.freeze("");
            self.parts.push_back(Part::Reply(String::new()));
            self.streaming = true;
        }
        if let Some(Part::Reply(text)) = self.parts.back_mut() {
            text.extend(
                chunk
                    .chars()
                    .filter(|c| !c.is_control() || matches!(c, '\n' | '\t')),
            );
        }
    }
    fn finish_reply(&mut self, text: &str) {
        if self.streaming
            && let Some(Part::Reply(partial)) = self.parts.back_mut()
        {
            partial.clear();
        }
        self.append_answer(text);
        self.streaming = false;
    }
    pub fn answer(&mut self, a: &str) {
        self.finish_reply(a);
        self.busy = false;
        self.focus = true;
    }
    pub fn propose(&mut self, proposal: ai::Command, auto: bool, reply: ResultTx) {
        self.finish_reply(if proposal.markdown.is_empty() {
            "在当前终端执行以下命令。"
        } else {
            &proposal.markdown
        });
        self.parts.push_back(Part::Command(proposal.command, ""));
        self.offer = Some((auto, reply));
    }
    pub fn decide(&mut self, tx: &Sender, execute: bool) {
        let prompt = self.prompt_line();
        if execute && (self.direct() || !self.line.is_empty()) {
            return;
        }
        let Some((_, reply)) = self.offer.take() else {
            return;
        };
        let Some(Part::Command(cmd, status)) = self.parts.back_mut() else {
            return;
        };
        if !execute || reply.is_closed() {
            *status = "已跳过";
            let _ = reply.send(None);
            return;
        }
        if tx
            .send(Request::Data(format!("{cmd}\r").into_bytes()))
            .is_err()
        {
            *status = "未发送";
            return;
        }
        *status = "已发送至终端";
        let command = cmd.clone();
        self.submitted(&prompt, &command);
        let mut capture = Parser::new(180.max(self.dimensions().0), self.dimensions().1, 0);
        let (row, col) = self.vt.screen().cursor_position();
        let windows_row = crate::prompt::Prompt::parse(&prompt)
            .is_some_and(|p| crate::prompt::windows_path(&p.path))
            .then_some(row);
        if windows_row.is_some() {
            capture.process(format!("\x1b[{};{}H", row + 1, col + 1).as_bytes());
        }
        self.running = Some(Run {
            prompt,
            windows_row,
            capture,
            reply,
            seen_line: false,
            done: false,
            start: Instant::now(),
            last: Instant::now(),
        });
    }
    pub fn tick(&mut self) {
        if let Some(run) = &self.running {
            if run.done && run.last.elapsed() >= Duration::from_millis(250) {
                let run = self.running.take().unwrap();
                let text = if run.windows_row.is_some() {
                    windows_text(run.capture.screen(), 0)
                } else {
                    run.capture.screen().contents()
                };
                let text = text.trim_start_matches('\n');
                let text = text
                    .trim_end()
                    .rsplit_once('\n')
                    .map_or(text.trim_end(), |v| v.0);
                let _ = run.reply.send(Some(text.into()));
            } else if run.start.elapsed() >= Duration::from_secs(90) {
                self.running = None;
            }
        }
    }
    pub fn stop(&mut self) {
        self.streaming = false;
        self.busy = false;
        if self.offer.take().is_some()
            && let Some(Part::Command(_, s)) = self.parts.back_mut()
        {
            *s = "已取消"
        }
        self.running = None;
    }
    pub fn reset_line(&mut self) {
        self.selection.input.clear();
        self.paths.reset();
        self.line.clear();
        self.refs.clear();
        self.picking = false;
        self.focus = true;
        self.index = self.history.len();
        self.cursor_target = None;
        self.draft = Default::default();
    }
    fn recall(&mut self, index: usize) {
        if index == self.index {
            return;
        }
        if self.index == self.history.len() {
            self.draft = (
                std::mem::take(&mut self.line),
                std::mem::take(&mut self.refs),
            );
        }
        self.paths.reset();
        self.index = index;
        if let Some(line) = self.history.get(index) {
            self.line.clone_from(line);
            self.refs.clear();
        } else {
            (self.line, self.refs) = std::mem::take(&mut self.draft);
        }
        self.cursor_target = Some(self.line.chars().count());
    }
    pub fn execute(&mut self, tx: &Sender) {
        let command = std::mem::take(&mut self.line);
        self.submitted(&self.prompt_line(), &command);
        if !command.trim().is_empty() {
            if self.history.len() >= 100 {
                self.history.remove(0);
            }
            self.history.push(command.clone());
        }
        // Only a submitted user command can close a tab. A nested shell
        // returning to its parent prompt clears this intent in output().
        let mut words = command.split_whitespace();
        let exit = match words.next() {
            Some(word) if word.eq_ignore_ascii_case("exit") => {
                words.next().is_none_or(|code| code.parse::<i32>().is_ok())
                    && words.next().is_none()
            }
            Some("logout") => words.next().is_none(),
            _ => false,
        };
        self.user_exit = tx
            .send(Request::Data(format!("{command}\r").into_bytes()))
            .is_ok()
            && exit;
        self.reset_line();
    }
    fn submitted(&mut self, prompt: &str, command: &str) {
        self.vt.callbacks_mut().directory = None;
        self.cd_target = cd_target(command, self.directory());
        self.user_exit = false;
        self.executing = (!command.trim().is_empty()).then(Instant::now);
        // Some terminfo entries only send ED 2, which leaves scrollback intact.
        self.clear_echo = None;
        if (command.trim().eq_ignore_ascii_case("clear")
            || command.trim().eq_ignore_ascii_case("cls")
            || command.trim().eq_ignore_ascii_case("Clear-Host"))
            && !self.direct()
        {
            self.clear_display();
            self.clear_echo = Some(ClearEcho {
                line: format!("{prompt}{command}"),
                command: command.to_owned(),
                saw_newline: false,
            });
        } else {
            self.echo_pending = self.record_prompt(prompt, command, false);
        }
        if !command.trim().is_empty() {
            self.decoration.start();
            self.vt.callbacks_mut().exit = None;
        }
        self.pending = true;
    }
    fn record_prompt(&mut self, prefix: &str, command: &str, question: bool) -> bool {
        self.completion = None;
        let Some(echo) = self.make_echo(prefix, command, question) else {
            return false;
        };
        self.remember_echo(echo);
        true
    }
    fn remember_echo(&mut self, echo: Echo) {
        if self.echoes.len() == 1500 {
            self.echoes.pop_front();
        }
        self.echoes.push_back(echo);
    }
    fn make_echo(&self, prefix: &str, command: &str, question: bool) -> Option<Echo> {
        if command.len() > 8192 {
            return None;
        }
        Some(Echo {
            question,
            text: format!("{prefix}{command}"),
            prefix: prefix.len(),
            col: self.vt.screen().cursor_position().1,
            shell: crate::prompt::Prompt::parse(prefix)?,
            metrics: self.decoration.metrics.clone(),
        })
    }
    fn styled_prompt(&self) -> Option<crate::prompt::Prompt> {
        let s = self.vt.screen();
        if !self.options.styled() || self.direct() || s.hide_cursor() || s.scrollback() != 0 {
            return None;
        }
        let (r, c) = s.cursor_position();
        let (rows, cols) = s.size();
        if s.rows(0, cols)
            .skip(r as usize + 1)
            .any(|v| !v.trim().is_empty())
            || (c < cols
                && s.rows(c, cols - c)
                    .nth(r.into())
                    .is_some_and(|v| !v.trim().is_empty()))
            || r >= rows
        {
            return None;
        }
        crate::prompt::Prompt::parse(&self.prompt_line())
    }
    fn suggestion(&self, range: Option<text::CCursorRange>) -> Option<&str> {
        if !self.options.styled()
            || !self.options.suggest
            || self.composing
            || self.picking
            || self.paths.visible()
            || self.line.trim().is_empty()
            || !self.refs.is_empty()
            || self.index != self.history.len()
            || !range.is_some_and(|r| {
                r.is_empty() && usize::from(r.primary.index) == self.line.chars().count()
            })
        {
            return None;
        }
        self.history.iter().rev().find_map(|s| {
            s.strip_prefix(&self.line)
                .filter(|v| !v.is_empty() && ai::redact(s) == *s)
        })
    }
    fn transcript_rows(&self, ui: &mut Ui, body: &str, line: f32, echoes: &mut Echoes<'_>) {
        let plain = |ui: &mut Ui, s: &str| {
            if !s.is_empty() {
                markdown::shell(ui, s, self.size, &self.commands);
            }
        };
        if echoes.0.is_empty() {
            plain(ui, body);
            return;
        }
        let mut from = 0;
        let mut offset = 0;
        for row in body.split_inclusive('\n') {
            let start = offset;
            offset += row.len();
            let Some(echo) = echoes.take(row) else {
                continue;
            };
            plain(ui, &body[from..start]);
            from = offset;
            let bounds = ui.available_rect_before_wrap();
            let at = self.options.paint(
                ui.painter(),
                bounds,
                self.size,
                line,
                &echo.shell,
                &echo.metrics,
            );
            let mut text =
                ui.new_child(UiBuilder::new().max_rect(Rect::from_min_max(at, bounds.max)));
            let cmd = &echo.text[echo.prefix..];
            if !cmd.is_empty() {
                text.add(
                    Label::new(self.commands.input_job(cmd, self.size, echo.question))
                        .wrap()
                        .selectable(true),
                );
            }
            let bottom = (at.y + line).max(text.min_rect().bottom());
            ui.advance_cursor_after_rect(Rect::from_min_max(
                bounds.min,
                pos2(bounds.right(), bottom),
            ));
        }
        plain(ui, &body[from..]);
    }

    // Transform the presentation coordinates only. The VT cells keep their
    // original columns for selection, copying and the model's plain transcript.
    fn layout_rows(
        &self,
        ui: &Ui,
        bounds: Rect,
        cell: Vec2,
        echoes: &mut Echoes<'_>,
        live_prompt: bool,
    ) -> Grid {
        let s = self.vt.screen();
        let (rows, cols) = s.size();
        let (cursor, _) = s.cursor_position();
        let mut input_row = cursor;
        while input_row > 0 && s.row_wrapped(input_row - 1) {
            input_row -= 1;
        }
        let mut layout = Vec::with_capacity(rows as usize);
        let mut top = bounds.top();
        let mut bottom = top;
        for (y, row) in s.rows(0, cols).enumerate() {
            if y < self.hidden_rows && !s.alternate_screen() {
                layout.push(GridRow {
                    top,
                    start: pos2(bounds.left(), top),
                    col: cols,
                    prefix: 0,
                });
                continue;
            }
            let current = y == cursor as usize;
            let mut start = pos2(bounds.left(), top);
            let mut col = 0;
            let mut prefix = 0;
            if !(s.alternate_screen() || current && live_prompt) {
                let echo = if y == usize::from(input_row)
                    && self.options.styled()
                    && let Some(tab) = &self.completion
                    && tab.matches(&row)
                {
                    Some(&tab.echo)
                } else if current
                    && self.echo_pending
                    && self.completion.is_none()
                    && self.options.styled()
                {
                    self.echoes
                        .back()
                        .filter(|e| row.len() >= e.prefix && e.text.starts_with(&row))
                } else {
                    echoes.take(&row).or_else(|| {
                        if !s.row_wrapped(y as u16) || !self.options.styled() {
                            return None;
                        }
                        self.echoes
                            .iter()
                            .rev()
                            .find(|e| row.len() >= e.prefix && e.text.starts_with(&row))
                    })
                };
                if let Some(echo) = echo {
                    start = self.options.paint(
                        ui.painter(),
                        Rect::from_min_max(start, bounds.max),
                        self.size,
                        cell.y,
                        &echo.shell,
                        &echo.metrics,
                    );
                    col = echo.col;
                    prefix = echo.prefix;
                    // Keep every cell of a long command visible in single-line themes.
                    let room = ((bounds.right() - start.x) / cell.x).floor() as u16;
                    if (col.saturating_add(room)..cols).any(|x| {
                        s.cell(y as u16, x)
                            .is_some_and(|c| c.has_contents() || c.is_wide_continuation())
                    }) {
                        start = pos2(bounds.left(), start.y + cell.y);
                    }
                }
            }
            layout.push(GridRow {
                top,
                start,
                col,
                prefix,
            });
            top = start.y + cell.y;
            if current || !row.is_empty() {
                bottom = top;
            }
        }
        if live_prompt {
            bottom += (self.options.rows() - 1) as f32 * cell.y;
        }
        let rect = if s.alternate_screen() {
            bounds
        } else {
            Rect::from_min_max(bounds.min, pos2(bounds.right(), bottom))
        };
        Grid { rect, layout }
    }
    pub fn show(&mut self, ui: &mut Ui, tx: &Sender, active: bool) -> Option<Action> {
        self.commands.mark_unknown = self.options.styled();
        let rect = ui.available_rect_before_wrap();
        self.viewport = rect.size();
        let font = FontId::monospace(self.size);
        let (cell, line) = ui.fonts_mut(|f| {
            (
                f.glyph_width(&font, 'M'),
                f.row_height(&font).max(self.size * 1.47).ceil(),
            )
        });
        let (rows, cols) = (
            ((rect.height() / line) as u16).max(3),
            (((rect.width() - 12.) / cell) as u16).max(8),
        );
        if self.dimensions() != (rows, cols) {
            self.set_dimensions(rows, cols);
            let _ = tx.send(Request::Resize(cols, rows));
        }
        self.tick();
        self.backfill();
        let paste = self.selection.handle(ui, rect, active, self.vt.screen());
        if active
            && (paste
                || ui.input_mut(|i| i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::V)))
            && (!self.busy || self.running.is_some())
        {
            self.focus = true;
            ui.ctx().send_viewport_cmd(ViewportCommand::RequestPaste);
        }
        if self.vt.screen().alternate_screen() {
            let grid = self.layout_rows(ui, rect, vec2(cell, line), &mut Echoes::default(), false);
            return self.grid(ui, tx, active, vec2(cell, line), grid, None);
        }
        let shell = self.styled_prompt();
        if active
            && !self.busy
            && !self.direct()
            && !self.composing
            && !self.picking
            && ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::L))
        {
            self.clear();
            self.focus = true;
        }
        let path = shell
            .as_ref()
            .filter(|_| self.options.project)
            .and_then(|p| p.query_path());
        if let Some((id, dir)) = self.decoration.query(path) {
            let _ = tx.send(Request::Project(id, dir));
        }
        let ready = active && !self.direct() && self.line.is_empty();
        // Check before history, completion and the line editor consume their events.
        let follow_input = active
            && (!self.busy || self.running.is_some())
            && ui.input(|i| i.events.iter().any(command_input));
        if follow_input && !self.direct() {
            self.focus = true;
        }
        // A wheel notch is spread over several frames. Discard its remaining
        // motion locally until the user scrolls again.
        if follow_input {
            self.ignore_scroll_tail = true;
        } else if self.ignore_scroll_tail {
            self.ignore_scroll_tail = ui.input(|i| {
                i.is_scrolling() && !i.events.iter().any(|e| {
                    matches!(e, Event::MouseWheel { source, .. } if *source != MouseWheelSource::Momentum)
                })
            });
        }
        let mut decision = None;
        let mut action = None;
        ScrollArea::vertical()
            .id_salt("transcript")
            .scroll_source(scroll_area::ScrollSource {
                mouse_wheel: !self.ignore_scroll_tail,
                ..Default::default()
            })
            .auto_shrink([false, false])
            .animated(false)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                ui.set_width((rect.width() - 12.).max(80.));
                ui.spacing_mut().item_spacing.y = 3.;
                let mut echoes = Echoes::default();
                if self.options.styled() {
                    for echo in &self.echoes {
                        echoes
                            .0
                            .entry(echo.text.trim_end())
                            .or_default()
                            .push_back(echo);
                    }
                }
                let mut parts = self.parts.iter().peekable();
                while let Some(part) = parts.next() {
                    match part {
                        Part::Shell(text) => self.transcript_rows(ui, text, line, &mut echoes),
                        Part::Reply(body) => {
                            let cmd = if let Some(Part::Command(s, state)) = parts.peek() {
                                let pair = Some((s.as_str(), *state));
                                parts.next();
                                pair
                            } else {
                                None
                            };
                            if let Some(choice) =
                                markdown::assistant(ui, body, cmd, self.size, ready, &self.commands)
                            {
                                decision = Some(choice)
                            }
                        }
                        Part::Command(..) => {}
                    }
                }
                if !self.back.is_empty() {
                    self.transcript_rows(ui, &self.back, line, &mut echoes);
                }
                let activity = self.activity();
                // A fresh prompt is not editable while the model is working.
                // Use its place for feedback without hiding live command output.
                let only_prompt = activity.is_some()
                    && self.busy
                    && !self.direct()
                    && self.vt.screen().cursor_position().0 as usize == self.hidden_rows
                    && self
                        .vt
                        .screen()
                        .rows(0, cols)
                        .skip(self.hidden_rows + 1)
                        .all(|row| row.is_empty());
                if !only_prompt {
                    let live = self.layout_rows(
                        ui,
                        ui.available_rect_before_wrap(),
                        vec2(cell, line),
                        &mut echoes,
                        shell.is_some(),
                    );
                    action = self.grid(ui, tx, active, vec2(cell, line), live, shell.as_ref());
                }
                if let Some(label) = activity {
                    show_activity(ui, label, self.size);
                }
                if follow_input {
                    ui.scroll_to_cursor(Some(Align::BOTTOM));
                }
            });
        if let Some(value) = decision {
            self.decide(tx, value);
        } else if ready {
            self.run_automatic(tx);
        }
        action
    }
    fn grid(
        &mut self,
        ui: &mut Ui,
        tx: &Sender,
        active: bool,
        cell_size: Vec2,
        Grid { rect, layout }: Grid,
        shell: Option<&crate::prompt::Prompt>,
    ) -> Option<Action> {
        let (cell_width, line_height) = (cell_size.x, cell_size.y);
        let (rows, cols) = self.dimensions();
        let response = ui
            .allocate_rect(rect, Sense::click_and_drag())
            .on_hover_cursor(CursorIcon::Text);
        self.selection
            .drag(ui, &response, &layout, self.vt.screen(), cell_width);
        if active && response.clicked() {
            self.focus = true
        }
        let raw = self.direct();
        let s = self.vt.screen();
        let pen = ui.painter_at(rect);
        let point = |r: u16, c: u16| {
            let row = &layout[r as usize];
            row.start + vec2(c.saturating_sub(row.col) as f32 * cell_width, 0.)
        };
        let (r, c) = s.cursor_position();
        let mut waiting_for_echo = false;
        for (y, row) in s.rows(0, cols).enumerate() {
            if y == r as usize && shell.is_some() {
                continue;
            }
            let mut colors = Vec::new();
            let origin = &layout[y];
            // Keep the submitted command visible while the SSH echo is in flight.
            // Replace it with the real cells as soon as the full echo arrives.
            if y == r as usize
                && self.echo_pending
                && origin.prefix != 0
                && let Some(echo) = self
                    .completion
                    .as_ref()
                    .map(|tab| &tab.echo)
                    .or_else(|| self.echoes.back())
                && row.len() < echo.text.len()
            {
                let job = self.commands.job(&echo.text[echo.prefix..], self.size);
                pen.galley(
                    origin.start,
                    ui.fonts_mut(|fonts| fonts.layout_job(job)),
                    INK,
                );
                waiting_for_echo = true;
                continue;
            }
            if origin.prefix != 0 {
                self.commands
                    .spans(row.get(origin.prefix..).unwrap_or_default(), |w, color| {
                        colors.extend(std::iter::repeat_n(color, w.chars().count()))
                    });
            } else if !s.alternate_screen()
                && let Some(end) = crate::commands::prompt_end(&row)
            {
                colors.resize(row[..end].chars().count(), ACCENT);
                self.commands.spans(&row[end..], |w, color| {
                    colors.extend(std::iter::repeat_n(color, w.chars().count()))
                });
            }
            let mut chars = colors.into_iter();
            for x in origin.col..cols {
                let Some(cell) = s.cell(y as u16, x) else {
                    continue;
                };
                let mut fg = color(cell.fgcolor(), INK);
                let mut bg = color(cell.bgcolor(), BG);
                if cell.inverse() {
                    std::mem::swap(&mut fg, &mut bg)
                }
                if !cell.is_wide_continuation()
                    && let Some(color) = chars.next()
                    && (cell.fgcolor() == Color::Default
                        || (color == crate::commands::FLAG && cell.bgcolor() == Color::Default))
                    && !cell.inverse()
                {
                    fg = color;
                }
                let pos = point(y as u16, x);
                if self
                    .selection
                    .grid
                    .is_some_and(|(a, b)| (a.min(b)..a.max(b)).contains(&(y as u16, x)))
                {
                    bg = Color32::from_rgb(56, 80, 116);
                }
                if bg != BG {
                    pen.rect_filled(
                        Rect::from_min_size(pos, vec2(cell_width, line_height)),
                        0.,
                        bg,
                    );
                }
                if cell.has_contents() {
                    pen.text(
                        pos,
                        Align2::LEFT_TOP,
                        cell.contents(),
                        FontId::monospace(self.size),
                        fg,
                    );
                }
            }
        }
        if s.scrollback() != 0 {
            return None;
        }
        let pos = if let Some(shell) = shell {
            let bounds = Rect::from_min_max(point(r, 0), rect.max);
            self.options.paint(
                &pen,
                bounds,
                self.size,
                line_height,
                shell,
                &self.decoration.metrics,
            )
        } else {
            point(r, c.min(cols - 1))
        };
        if raw || self.busy {
            self.paths.reset();
            if !s.hide_cursor() && !waiting_for_echo {
                pen.rect_filled(
                    Rect::from_min_size(pos, vec2(2., self.size + 2.)),
                    0.,
                    ACCENT,
                );
            }
            if active && (!self.busy || self.running.is_some()) {
                ui.input(|i| {
                    for e in &i.events {
                        if self.selection.copying && matches!(e, Event::Copy) {
                            continue;
                        }
                        if let Some(b) = raw_bytes(e, s.bracketed_paste()) {
                            self.running = None;
                            if matches!(b.as_slice(), b"\r" | [3] | [4])
                                && let Some(tab) = &mut self.completion
                            {
                                tab.finishing = true;
                            }
                            let _ = tx.send(Request::Data(b));
                        }
                    }
                });
            }
            return None;
        }
        let id = ui.scope_id().with("shell-line");
        if !active {
            ui.memory_mut(|m| m.surrender_focus(id));
        } else if self.focus || ui.memory(|m| m.focused().is_none()) {
            ui.memory_mut(|m| m.request_focus(id));
            self.focus = false;
        }
        let focused = active && ui.memory(|m| m.has_focus(id));
        let mut shell_tab = false;
        if focused {
            if !self.composing
                && !self.picking
                && let Some(pick) = self.paths.keys(ui.ctx())
            {
                self.cursor_target = Some(pick.apply(&mut self.line));
                self.focus = true;
            }
            if shell.is_some()
                && self.cursor_target.is_none()
                && let Some(suffix) = self.suggestion(
                    TextEdit::load_state(ui.ctx(), id).and_then(|state| state.cursor.char_range()),
                )
                && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowRight))
            {
                let suffix = suffix.to_owned();
                self.line.push_str(&suffix);
                self.cursor_target = Some(self.line.chars().count());
            }
            let mut interrupt = false;
            ui.input_mut(|i| {
                for e in &i.events {
                    match e {
                        Event::Ime(ImeEvent::Preedit { text: v, .. }) => {
                            self.composing = !v.is_empty()
                        }
                        Event::Ime(ImeEvent::Commit(_)) => self.composing = false,
                        _ => {}
                    }
                }
                if !self.composing && !self.picking {
                    if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                        self.recall(self.index.saturating_sub(1));
                    }
                    if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                        self.recall((self.index + 1).min(self.history.len()));
                    }
                    shell_tab = i.consume_key(Modifiers::NONE, Key::Tab);
                }
                if i.consume_key(Modifiers::CTRL, Key::C)
                    || i.events.iter().any(|e| matches!(e, Event::Copy))
                {
                    interrupt = true
                }
            });
            if interrupt && !self.selection.copying {
                self.reset_line();
                self.pending = true;
                let _ = tx.send(Request::Data(vec![3]));
                return None;
            }
        }
        let pos = if rect.right() - pos.x < 90. {
            point((r + 1).min(rows - 1), 0)
        } else {
            pos
        };
        let area = Rect::from_min_max(pos, pos2(rect.right(), pos.y + line_height));
        let mut child = ui.new_child(UiBuilder::new().max_rect(area));
        child
            .style_mut()
            .text_styles
            .insert(TextStyle::Monospace, FontId::monospace(self.size));
        if !active {
            child.disable()
        }
        // Consume navigation before TextEdit, but resolve the choice after any
        // text typed in this same frame has been applied.
        let picker_key = if active && self.picking && !self.composing {
            ui.input_mut(|i| {
                [
                    Key::Escape,
                    Key::ArrowLeft,
                    Key::ArrowRight,
                    Key::ArrowUp,
                    Key::ArrowDown,
                    Key::Enter,
                ]
                .into_iter()
                .find(|k| i.consume_key(Modifiers::NONE, *k))
            })
        } else {
            None
        };
        let before = self.line.matches('@').count();
        let suffix_len = self.line.len().saturating_sub(self.mention.end);
        if let Some(index) = self.cursor_target.take() {
            let mut state = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
            state
                .cursor
                .set_char_range(Some(text::CCursorRange::one(text::CCursor::new(index))));
            state.store(ui.ctx(), id);
        }
        let mut layout = |ui: &Ui, t: &dyn TextBuffer, _: f32| {
            let job = self.commands.input_job(
                t.as_str(),
                self.size,
                self.picking || !self.refs.is_empty(),
            );
            ui.fonts_mut(|f| f.layout_job(job))
        };
        let out = TextEdit::singleline(&mut self.line)
            .id(id)
            .font(FontId::monospace(self.size))
            .frame(Frame::NONE)
            .margin(0)
            .desired_width(area.width())
            .layouter(&mut layout)
            .show(&mut child);
        self.selection.input.clear();
        if let Some(cur) = out.cursor_range {
            if !cur.is_empty() && out.response.has_focus() {
                self.selection.input = cur.slice_str(&self.line).into();
            }
            self.anchor = out.galley_pos
                + out
                    .galley
                    .pos_from_cursor(cur.primary)
                    .left_bottom()
                    .to_vec2();
        }
        if focused && out.response.changed() {
            self.line.retain(|c| !c.is_control());
            self.refs.retain(|p| self.line.contains(&format!("@{p}")));
            let end = out.cursor_range.map_or(self.line.len(), |cur| {
                self.line
                    .char_indices()
                    .nth(cur.primary.index.into())
                    .map_or(self.line.len(), |p| p.0)
            });
            if self.line.matches('@').count() > before
                && !ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Paste(_))))
                && let Some(n) = self.line[..end].rfind('@')
            {
                self.mention = n..end;
                self.paths.reset();
                self.picking = true;
                return Some(Action::Pick);
            }
            if self.picking {
                self.mention.end = self.line.len().saturating_sub(suffix_len);
                self.picking = end > self.mention.start
                    && end <= self.mention.end
                    && self.mention_filter().is_some();
            }
        }
        if self.picking
            && let Some(key) = picker_key
        {
            return Some(Action::PickKey(key));
        }
        // Local path suggestions consume Tab first. Only hand control to the
        // shell after applying any text typed in this frame, without submitting.
        if shell_tab && !self.picking {
            if tx
                .send(Request::Data(format!("{}\t", self.line).into_bytes()))
                .is_ok()
            {
                self.completion =
                    self.make_echo(&self.prompt_line(), &self.line, false)
                        .map(|echo| TabCompletion {
                            echo,
                            finishing: false,
                        });
                self.echo_pending = self.completion.is_some();
                self.pending = true;
                self.reset_line();
            }
            return None;
        }
        if active && !self.composing && !self.picking {
            if focused
                && out.response.changed()
                && let Some(cur) = out.cursor_range
            {
                let q = crate::completion::Query::shell(
                    &self.line,
                    cur.primary.index.into(),
                    &self.prompt_line(),
                );
                self.paths.update(q, tx);
            } else if ui.input(|i| {
                [Key::ArrowLeft, Key::ArrowRight, Key::Home, Key::End, Key::A]
                    .iter()
                    .any(|&k| i.key_pressed(k) && (k != Key::A || i.modifiers.command))
            }) {
                self.paths.reset();
            }
            if let Some(pick) = self.paths.popup(ui, self.anchor) {
                self.cursor_target = Some(pick.apply(&mut self.line));
                self.focus = true;
            }
        } else {
            self.paths.reset();
        }
        if focused
            && shell.is_some()
            && let Some(suffix) = self.suggestion(out.cursor_range)
        {
            let x = self.anchor.x;
            if x < area.right() {
                pen.with_clip_rect(area.intersect(pen.clip_rect())).text(
                    pos2(x, out.galley_pos.y),
                    Align2::LEFT_TOP,
                    suffix,
                    FontId::monospace(self.size),
                    Color32::from_rgb(118, 126, 140),
                );
            }
        }
        if focused && !self.composing && !self.picking && ui.input(|i| i.key_pressed(Key::Enter)) {
            self.paths.reset();
            self.focus = true;
            let route = if !self.refs.is_empty() {
                Route::Ask
            } else {
                self.commands.route(&self.line)
            };
            return Some(Action::Submit(route));
        }
        None
    }
}

#[test]
fn dark_powershell_flags_are_readable_in_native_and_styled_rows() {
    let ctx = Context::default();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    for style in [crate::prompt::Style::Native, crate::prompt::Style::Minimal] {
        let mut t = Terminal::default();
        t.options.style = style;
        t.output(b"PS C:\\Program Files> ");
        t.line = "git -v --help".into();
        t.execute(&tx);
        t.output(b"git \x1b[90m-v \x1b[38;2;30;30;30m--help\x1b[m\r\nPS C:\\Program Files> ");
        let mut out = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(860., 400.))),
                ..Default::default()
            },
            |ui| {
                t.show(ui, &tx, true);
            },
        );
        let flags: String = out
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                Shape::Text(text)
                    if text
                        .galley
                        .job
                        .sections
                        .iter()
                        .any(|s| s.format.color == crate::commands::FLAG) =>
                {
                    Some(text.galley.job.text.as_str())
                }
                _ => None,
            })
            .collect();
        out.textures_delta.clear();
        assert_eq!(flags, "-v--help", "{style:?}");
    }
    assert!(color(Color::Idx(8), INK).r() >= 160);
}

#[test]
fn inline_feedback_follows_the_active_turn_without_entering_history() {
    let ctx = Context::default();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut t = Terminal::default();
    t.output(b"dev@box:~$ ");
    let frame = |term: &mut Terminal| {
        let mut out = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(840., 600.))),
                ..Default::default()
            },
            |ui| {
                term.show(ui, &tx, true);
            },
        );
        let labels: String = out
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                Shape::Text(text) => Some(text.galley.job.text.as_str()),
                _ => None,
            })
            .collect();
        out.textures_delta.clear();
        labels
    };
    t.begin_question("显示当前目录");
    let waiting = frame(&mut t);
    assert!(
        waiting.contains("显示当前目录") && waiting.contains("等待模型回复"),
        "{waiting}"
    );
    t.append_answer("查看路径");
    let partial = frame(&mut t);
    assert!(partial.contains("正在回答") && partial.matches("显示当前目录").count() == 1);
    let (reply, _answer) = tokio::sync::oneshot::channel();
    t.propose(
        ai::Command {
            command: "pwd".into(),
            markdown: "查看路径".into(),
        },
        false,
        reply,
    );
    assert!(t.activity().is_none());
    t.decide(&tx, true);
    assert!(frame(&mut t).contains("正在执行命令"));
    t.output(b"pwd\r\n/home/dev\r\ndev@box:~$ ");
    assert!(frame(&mut t).contains("正在分析结果"));
    t.running.as_mut().unwrap().last -= Duration::from_millis(300);
    t.tick();
    t.answer("已完成");
    assert!(t.activity().is_none());
    let history = t.context(8192);
    assert_eq!(history.matches("显示当前目录").count(), 1);
    assert!(!history.contains("等待模型回复") && !history.contains("正在"));
    t.line = "sleep 5".into();
    t.execute(&tx);
    t.executing = Some(Instant::now() - Duration::from_secs(1));
    t.output(b"sleep 5\r\n");
    assert!(frame(&mut t).contains("正在执行命令"));
    t.output(b"\x1b[?1049h");
    assert!(t.activity().is_none());
    t.output(b"\x1b[?1049ldev@box:~$ ");
    assert!(t.activity().is_none());
}

#[test]
fn transcript() {
    let mut t = Terminal::default();
    t.output(b"dev@host:~$ ");
    assert!(!t.pending);
    t.output(b"sudo ls\r\nPassword: ");
    assert!(t.pending);
    t.output(b"\r\n\x1b[31merror\x1b[0m\r\ndev@host:~$ ");
    t.begin_question("why");
    t.answer("\x1b[2Jresult");
    let c = t.context(12000);
    assert!(c.contains("error") && c.contains("result") && !c.contains('\x1b'));
}

#[test]
fn editing_returns_to_the_live_prompt() {
    let ctx = Context::default();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let frame = |term: &mut Terminal, active, events| {
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 320.))),
                events,
                ..Default::default()
            },
            |ui| {
                term.show(ui, &tx, active);
            },
        );
        output.textures_delta.clear();
    };
    let mut t = Terminal::default();
    frame(&mut t, true, vec![]);
    t.output("output\r\n".repeat(90).as_bytes());
    t.output(b"dev@demo:~$ ");
    t.history.push("pwd".into());
    t.reset_line();
    for _ in 0..4 {
        frame(&mut t, true, vec![]);
    }
    let bottom_line = 298.0..=320.;
    assert!(bottom_line.contains(&t.anchor.y), "{:?}", t.anchor);
    for (event, expected) in [
        (Event::Text("l".into()), "l"),
        (Event::Paste("s".into()), "ls"),
        (
            Event::Key {
                key: Key::ArrowUp,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            },
            "pwd",
        ),
    ] {
        frame(
            &mut t,
            true,
            vec![
                Event::PointerMoved(pos2(250., 130.)),
                Event::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    delta: vec2(0., 480.),
                    phase: TouchPhase::Move,
                    source: MouseWheelSource::Unknown,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        frame(&mut t, true, vec![]);
        assert!(t.anchor.y > 400., "{:?}", t.anchor);
        t.output(b"\r\ndev@demo:~$ ");
        frame(&mut t, false, vec![Event::Text("elsewhere".into())]);
        frame(&mut t, true, vec![]);
        assert!(t.anchor.y > 400., "{:?}", t.anchor);
        frame(&mut t, true, vec![event]);
        frame(&mut t, true, vec![]);
        assert_eq!(t.line, expected);
        assert!(bottom_line.contains(&t.anchor.y), "{:?}", t.anchor);
        t.output(b"\r\ndev@demo:~$ ");
        for _ in 0..4 {
            frame(&mut t, true, vec![]);
        }
        assert!(bottom_line.contains(&t.anchor.y), "{:?}", t.anchor);
    }
}

#[test]
fn input_at_prompt() {
    let ctx = Context::default();
    let mut t = Terminal::default();
    t.output(b"dev@demo:~$ ");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let frame = |t: &mut Terminal, events: Vec<Event>| {
        let mut action = None;
        let mut output = ctx.run_ui(
            RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 550.))),
                ..Default::default()
            },
            |ui| {
                action = t.show(ui, &tx, true);
            },
        );
        output.textures_delta.clear();
        action
    };
    let enter = || Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    frame(&mut t, vec![]);
    frame(&mut t, vec![Event::Text("ls -l".into())]);
    assert_eq!(t.line, "ls -l");
    assert!(matches!(
        frame(&mut t, vec![enter()]),
        Some(Action::Submit(Route::Shell))
    ));
    t.execute(&tx);
    assert!(matches!(rx.try_recv(), Ok(Request::Resize(..))));
    assert!(matches!(rx.try_recv(),Ok(Request::Data(b))if b==b"ls -l\r"));
    t.output(b"ls -l\r\nfile.txt\r\ndev@demo:~$ ");
    frame(&mut t, vec![]);
    frame(&mut t, vec![Event::Text("为什么".into())]);
    assert!(matches!(
        frame(&mut t, vec![enter()]),
        Some(Action::Submit(Route::Ask))
    ));
    frame(&mut t, vec![]);
    assert!(matches!(
        frame(&mut t, vec![Event::Text("@".into())]),
        Some(Action::Pick)
    ));
    t.disconnected();
    t.output(b"dev@demo:~$ ");
    let content = t.context(12000);
    assert!(content.contains("file.txt"), "{content:?}");
}

#[test]
fn proposal_policy_keeps_the_pty_exclusive() {
    let ctx = Context::default();
    let (send, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let frame = |term: &mut Terminal, active| {
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(820., 620.))),
                ..Default::default()
            },
            |ui| {
                term.show(ui, &send, active);
            },
        );
        output.textures_delta.clear();
    };
    let mut term = Terminal::default();
    term.output(b"user@box:~$ ");
    frame(&mut term, true);
    assert!(matches!(rx.try_recv(), Ok(Request::Resize(..))));
    let command = || ai::Command {
        command: "pwd".into(),
        markdown: "**位置**".into(),
    };
    term.begin_question("查看目录");
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    term.propose(command(), false, reply);
    frame(&mut term, true);
    assert!(rx.try_recv().is_err());
    term.decide(&send, false);
    assert!(answer.try_recv().unwrap().is_none());
    let (reply, _result) = tokio::sync::oneshot::channel();
    term.propose(command(), true, reply);
    frame(&mut term, false);
    assert!(rx.try_recv().is_err());
    frame(&mut term, true);
    assert!(matches!(rx.try_recv(),Ok(Request::Data(b)) if b==b"pwd\r"));
    frame(&mut term, true);
    assert!(rx.try_recv().is_err());
    term.stop();
    term.output(b"sudo ls\r\nPassword: ");
    let (reply, _pending) = tokio::sync::oneshot::channel();
    term.propose(command(), true, reply);
    frame(&mut term, true);
    assert!(rx.try_recv().is_err());
}

#[test]
fn select_copy_paste_and_complete() {
    let ctx = Context::default();
    let mut t = Terminal::default();
    t.output(b"hello world\r\ndev@box:~/app$ ");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let frame = |t: &mut Terminal, events: Vec<Event>| {
        let mut action = None;
        let mut out = ctx.run_ui(
            RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 550.))),
                ..Default::default()
            },
            |ui| {
                action = t.show(ui, &tx, true);
            },
        );
        out.textures_delta.clear();
        assert!(action.is_none(), "completion must never submit");
        out
    };
    let mouse = |pos, button, pressed| {
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]
    };
    let a = pos2(1., 8.);
    let b = pos2(42., 8.);
    let r = pos2(280., 120.);
    let key = |key| Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    frame(&mut t, vec![]);
    frame(&mut t, mouse(a, PointerButton::Primary, true));
    frame(&mut t, vec![Event::PointerMoved(b)]);
    frame(&mut t, mouse(b, PointerButton::Primary, false));
    let out = frame(&mut t, mouse(r, PointerButton::Secondary, true));
    assert!(
        out.platform_output
            .commands
            .iter()
            .any(|c| matches!(c,OutputCommand::CopyText(s) if s=="hello")),
        "{:?}",
        out.platform_output.commands
    );
    frame(&mut t, mouse(r, PointerButton::Secondary, false));
    let out = frame(&mut t, mouse(r, PointerButton::Secondary, true));
    assert!(out.viewport_output.values().any(|v| {
        v.commands
            .iter()
            .any(|c| matches!(c, ViewportCommand::RequestPaste))
    }));
    frame(&mut t, mouse(r, PointerButton::Secondary, false));
    t.options.style = crate::prompt::Style::Powerline;
    t.line = "hello".into();
    t.execute(&tx);
    assert!(matches!(rx.try_recv(), Ok(Request::Resize(..))));
    assert!(matches!(rx.try_recv(), Ok(Request::Data(bytes)) if bytes == b"hello\r"));
    t.output(b"hello\r\ndev@box:~/app$ ");
    frame(&mut t, vec![]);
    // The command is on the third visual row, but the second VT row.
    let a = pos2(17., 50.);
    let b = pos2(58., 50.);
    frame(&mut t, mouse(a, PointerButton::Primary, true));
    frame(&mut t, vec![Event::PointerMoved(b)]);
    frame(&mut t, mouse(b, PointerButton::Primary, false));
    let out = frame(&mut t, mouse(r, PointerButton::Secondary, true));
    assert!(
        out.platform_output
            .commands
            .iter()
            .any(|c| matches!(c, OutputCommand::CopyText(s) if s == "hello")),
        "{:?}",
        out.platform_output.commands
    );
    frame(&mut t, mouse(r, PointerButton::Secondary, false));
    for accept in [Key::Enter, Key::Tab] {
        t.reset_line();
        frame(&mut t, vec![Event::Paste("cat ./re".into())]);
        assert_eq!(t.line, "cat ./re");
        assert!(matches!(rx.try_recv(),Ok(Request::Suggest(dir,true)) if dir=="~/app/./"));
        t.paths.receive(
            "~/app/./".into(),
            vec![crate::files::Entry {
                name: "report $(a).txt".into(),
                dir: false,
                link: false,
                size: 1,
            }],
        );
        frame(&mut t, vec![]);
        frame(&mut t, vec![key(Key::ArrowDown)]);
        frame(&mut t, vec![key(accept)]);
        assert_eq!(t.line, r"cat ./report\ \$\(a\).txt");
        assert!(!t.direct() && t.completion.is_none() && rx.try_recv().is_err());
    }
}

#[test]
fn shell_tab_keeps_the_theme_across_completion_redraw_and_scrollback() {
    use crate::prompt::Style;
    let ctx = Context::default();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut t = Terminal::default();
    t.options.style = Style::Minimal;
    let prompt = "root@VM-0-7-ubuntu:/var/app/nginx# ";
    t.output(prompt.as_bytes());
    let frame = |term: &mut Terminal, events| {
        let mut out = ctx.run_ui(
            RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(950., 400.))),
                ..Default::default()
            },
            |ui| {
                assert!(term.show(ui, &tx, true).is_none());
            },
        );
        out.textures_delta.clear();
        out.shapes
            .iter()
            .filter(|s| {
                matches!(&s.shape,
                    Shape::Text(t) if t.galley.job.text == "/var/app/nginx"
                )
            })
            .count()
    };
    let key = |key| Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    assert_eq!(frame(&mut t, vec![]), 1);
    assert!(matches!(rx.try_recv(), Ok(Request::Resize(..))));
    frame(&mut t, vec![Event::Text("vim con".into()), key(Key::Tab)]);
    assert!(matches!(rx.try_recv(), Ok(Request::Data(b)) if b == b"vim con\t"));
    assert!(t.direct() && t.history.is_empty() && t.activity().is_none());
    assert_eq!(frame(&mut t, vec![]), 1);
    t.output(b"vim conf.d/");
    assert_eq!(frame(&mut t, vec![key(Key::Tab)]), 1);
    assert!(matches!(rx.try_recv(), Ok(Request::Data(b)) if b == b"\t"));
    t.output(b"\r\nai.cc-star.cn.conf  cs.cc-star.cn.conf\r\n");
    t.output(prompt.as_bytes());
    assert_eq!(frame(&mut t, vec![]), 2);
    t.output(b"vim conf.d/");
    assert_eq!(frame(&mut t, vec![]), 2);
    t.output(format!("\r\na.conf  b.conf\r\n{prompt}vim conf.d/a.conf").as_bytes());
    assert_eq!(frame(&mut t, vec![key(Key::Enter)]), 3);
    assert!(matches!(rx.try_recv(), Ok(Request::Data(b)) if b == b"\r"));
    assert!(rx.try_recv().is_err());
    t.output(format!("\r\n\x1b[?1049h{prompt}vim buffer").as_bytes());
    assert_eq!(frame(&mut t, vec![]), 0);
    t.output(format!("\x1b[?1049l{prompt}").as_bytes());
    assert!(t.completion.is_none() && !t.direct());
    assert_eq!(t.echoes.len(), 3);
    for style in [Style::Minimal, Style::Powerline, Style::Starship] {
        t.options.style = style;
        assert_eq!(frame(&mut t, vec![]), 4);
    }
    let text = t.context(4096);
    assert_eq!(text.matches("vim conf.d/").count(), 3);
    assert!(text.contains("ai.cc-star.cn.conf  cs.cc-star.cn.conf"));
    t.output("output\r\n".repeat(30).as_bytes());
    t.output(prompt.as_bytes());
    assert_eq!(frame(&mut t, vec![]), 4);
    t.begin_question("test");
    t.answer("done");
    assert_eq!(frame(&mut t, vec![]), 5);
    t.options.style = Style::Native;
    assert_eq!(frame(&mut t, vec![]), 0);
    t.options.style = Style::Minimal;
    t.clear();
    frame(&mut t, vec![Event::Text("vim".into()), key(Key::Tab)]);
    t.output(b"vim conf.d/");
    frame(&mut t, vec![Event::Copy]); // Ctrl+C without a selection
    t.output(format!("^C\r\n{prompt}").as_bytes());
    assert!(t.completion.is_none() && !t.direct());
    assert_eq!(frame(&mut t, vec![]), 2);
}

#[test]
fn safe_paste_in_raw_mode() {
    let event = Event::Paste("abc\r\ndef\n".into());
    assert_eq!(raw_bytes(&event, false).unwrap(), b"abc def");
    assert_eq!(
        raw_bytes(&event, true).unwrap(),
        b"\x1b[200~abc\ndef\n\x1b[201~"
    );
}

#[test]
fn inline_single_click_execution() {
    let ctx = Context::default();
    crate::theme(&ctx);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut term = Terminal::default();
    term.output(b"dev@host:~$ ");
    let draw = |term: &mut Terminal, events, button: &str| {
        let mut action = None;
        let mut out = ctx.run_ui(
            RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(850., 600.))),
                ..Default::default()
            },
            |ui| {
                action = term.show(ui, &tx, true);
            },
        );
        out.textures_delta.clear();
        let point = out.shapes.iter().find_map(|shape| match &shape.shape {
            Shape::Text(t) if t.galley.job.text == button => Some(t.pos + vec2(5., 6.)),
            _ => None,
        });
        (action, point)
    };
    let click = |term: &mut Terminal, button: &str| {
        draw(term, vec![], button);
        let pos = draw(term, vec![], button).1.expect("inline button");
        let mouse = |pressed| {
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]
        };
        draw(term, mouse(true), button);
        draw(term, mouse(false), button).0
    };
    let (reply, _result) = tokio::sync::oneshot::channel();
    term.begin_question("查看工作目录");
    term.propose(
        ai::Command {
            command: "pwd".into(),
            markdown: "当前路径".into(),
        },
        false,
        reply,
    );
    assert!(click(&mut term, "立即执行").is_none());
    assert!(matches!(rx.try_recv(), Ok(Request::Resize(..))));
    assert!(matches!(rx.try_recv(),Ok(Request::Data(data)) if data==b"pwd\r"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn history_places_caret_after_unicode_and_restores_unsent_line() {
    let ctx = Context::default();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut t = Terminal::default();
    t.output(b"dev@host:~$ ");
    t.history = vec!["ls -al".into(), "echo 中文".into()];
    t.reset_line();
    let frame = |t: &mut Terminal, events| {
        let mut output = ctx.run_ui(
            RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(820., 600.))),
                ..Default::default()
            },
            |ui| {
                t.show(ui, &tx, true);
            },
        );
        output.textures_delta.clear();
    };
    let key = |key| Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    frame(&mut t, vec![]);
    frame(&mut t, vec![Event::Text("draft".into())]);
    frame(&mut t, vec![key(Key::Home)]);
    frame(&mut t, vec![key(Key::ArrowUp)]);
    frame(&mut t, vec![Event::Text("!".into())]);
    assert_eq!(t.line, "echo 中文!");
    frame(&mut t, vec![key(Key::ArrowUp)]);
    assert_eq!(t.line, "ls -al");
    frame(&mut t, vec![key(Key::Home)]);
    frame(&mut t, vec![key(Key::ArrowDown)]);
    frame(&mut t, vec![Event::Text("2".into())]);
    assert_eq!(t.line, "echo 中文2");
    frame(&mut t, vec![key(Key::ArrowDown)]);
    frame(&mut t, vec![Event::Text("3".into())]);
    assert_eq!(t.line, "draft3");
}

#[test]
fn themed_prompt_preserves_pty_and_history() {
    use crate::prompt::Style;
    let ctx = Context::default();
    let mut t = Terminal::default();
    t.output(b"dev@host:~/app$ ");
    assert!(t.styled_prompt().is_none());
    t.options.style = Style::Powerline;
    t.history = vec!["git status".into(), "git config token secret".into()];
    t.reset_line();
    assert!(t.styled_prompt().is_some());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let frame = |t: &mut Terminal, events| {
        let mut output = ctx.run_ui(
            RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(840., 500.))),
                ..Default::default()
            },
            |ui| {
                t.show(ui, &tx, true);
            },
        );
        output.textures_delta.clear();
    };
    frame(&mut t, vec![]);
    frame(&mut t, vec![Event::Text("git".into())]);
    frame(
        &mut t,
        vec![Event::Key {
            key: Key::ArrowRight,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert_eq!(t.line, "git status");
    while let Ok(req) = rx.try_recv() {
        assert!(matches!(req, Request::Resize(..)));
    }
    t.execute(&tx);
    assert!(matches!(rx.try_recv(),Ok(Request::Data(data)) if data == b"git status\r"));
    t.output(b"git status\r\n100%");
    assert_eq!(t.decoration.metrics.exit, None);
    t.output(b"\r\n\x1b]133;D;1\x07dev@host:~/app$ ");
    assert_eq!(t.decoration.metrics.exit, Some(1));
    assert!(t.context(4096).contains("dev@host:~/app$ git status"));
    assert!(!t.context(4096).contains("exit 1"));
    t.options.project = true;
    frame(&mut t, vec![]);
    frame(&mut t, vec![]);
    assert!(matches!(rx.try_recv(), Ok(Request::Project(_, dir)) if dir == "~/app"));
    assert!(rx.try_recv().is_err());
    t.line = "unsent".into();
    frame(
        &mut t,
        vec![Event::Key {
            key: Key::L,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::CTRL,
        }],
    );
    assert_eq!(t.line, "unsent");
    assert_eq!(t.context(4096).trim_end(), "dev@host:~/app$");
    assert!(rx.try_recv().is_err());
    t.reset_line();
    t.output(b"sudo pwd\r\nPassword: ");
    assert!(t.styled_prompt().is_none());
    t.output(b"\x1b[?1049hdev@host:~$ ");
    assert!(t.direct() && t.styled_prompt().is_none());
}

#[test]
fn clear_removes_scrollback_and_ai_but_keeps_shell_and_recall() {
    let mut t = Terminal::default();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    t.options.style = crate::prompt::Style::Powerline;
    t.output(b"old text\r\ndev@box:~$ ");
    t.begin_question("question");
    t.answer("old reply");
    t.output("older\r\n".repeat(50).as_bytes());
    t.output(b"\x1b[?2004hdev@box:~$ ");
    assert!(t.context(16384).contains("old reply") && !t.back.is_empty());
    t.line = "clear".into();
    t.execute(&tx);
    assert!(matches!(rx.try_recv(), Ok(Request::Data(bytes)) if bytes == b"clear\r"));
    t.output(b"clear\r\n\x1b[H\x1b[2Jdev@box:~$ ");
    assert_eq!(t.context(16384).trim_end(), "dev@box:~$");
    assert!(t.parts.is_empty() && t.back.is_empty() && t.styled_prompt().is_some());
    assert!(t.vt.screen().bracketed_paste());
    t.recall(0);
    assert_eq!(t.line, "clear");
    t.line = "clear && pwd".into();
    t.execute(&tx);
    assert!(matches!(rx.try_recv(), Ok(Request::Data(bytes)) if bytes == b"clear && pwd\r"));
}

#[test]
fn clear_with_delayed_echo_and_partial_erases() {
    for (prompt, cmd, erase) in [
        ("dev@box:~$ ", "clear", "\x1b[3J"),
        ("dev@box:~$ ", "clear", "\x1b[J"),
        ("PS C:\\demo> ", "Clear-Host", ""),
        ("C:\\demo>", "cls", "\x1b[2J"),
        ("dev@box:~$ ", "clear", "\x1b[H\x1b[2J\x1b[3J"),
    ] {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut t = Terminal::default();
        t.output(format!("previous output\r\n\x1b[?2004h{prompt}").as_bytes());
        t.line = cmd.into();
        t.execute(&tx);
        let response = format!("\x1b[?25l{cmd}\r\n{erase}\x1b[?25h\x1b[32m{prompt}\x1b[0m");
        for byte in response.bytes() {
            t.output(&[byte]);
        }
        assert_eq!(t.context(4096), prompt, "{cmd:?} / {erase:?}");
        assert!(t.clear_echo.is_none());
        assert_eq!(t.vt.screen().cursor_position().0, 0);
        assert!(t.vt.screen().bracketed_paste() && !t.direct());
        assert!(t.vt.screen().cell(0, 0).unwrap().fgcolor() == Color::Idx(2));
        t.output(b"echo clear\r\nclear\r\n");
        assert!(t.context(4096).contains("echo clear\nclear"));
    }
}

#[test]
fn failed_clear_keeps_real_output() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut t = Terminal::default();
    t.output(b"dev@box:~$ ");
    t.line = "clear".into();
    t.execute(&tx);
    t.output(b"clear\r\nclear: command not found\r\ndev@box:~$ ");
    assert!(t.context(4096).contains("clear: command not found"));
}

#[test]
fn erase_saved_lines_respects_alternate_screen_and_ssh_chunk_boundaries() {
    let mut t = Terminal::default();
    t.output(b"dev@box:~$ ");
    t.begin_question("test");
    t.answer("retained");
    t.output("before\r\n".repeat(50).as_bytes());
    t.output(b"\x1b[?1049h\x1b[H\x1b[2J\x1b[3J\x1b[?1049l");
    assert!(t.context(16384).contains("retained") && !t.back.is_empty());
    t.output(b"\x1b[H\x1b[2Jvisible\x1b[3");
    t.output(b"J after\r\ndev@box:~$ ");
    assert_eq!(t.context(16384).trim_end(), "visible after\ndev@box:~$");
    assert!(t.parts.is_empty() && t.back.is_empty() && !t.pending);
}

#[test]
fn powershell_padded_history_keeps_the_prompt_on_its_own_row() {
    let mut t = Terminal::default();
    t.set_dimensions(10, 32);
    t.output(b"PS C:\\work> ");
    t.line = "pwd".into();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    t.execute(&tx);
    t.output(
        format!(
            "{:<32}{:<32}{:<32}PS C:\\work> ",
            r"PS C:\work> pwd", "Path", "----"
        )
        .replacen(r"PS C:\work> ", "", 1)
        .as_bytes(),
    );
    t.begin_question("question");
    t.answer("answer");
    assert!(
        t.context(4096).contains("PS C:\\work> pwd\nPath\n----\n"),
        "{:?}",
        t.context(4096)
    );
}

#[test]
fn powershell_redraw_after_inline_answer_preserves_commands_and_theme() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut t = Terminal::default();
    t.options.style = crate::prompt::Style::Minimal;
    t.output(b"PS C:\\work>\x1b[1C");
    t.line = "pwd".into();
    t.execute(&tx);
    assert!(matches!(rx.try_recv(),Ok(Request::Data(b)) if b==b"pwd\r"));
    t.output(b"\x1b[93mpwd\x1b[m\r\nPath\r\n----\r\nC:\\work\r\n\r\nPS C:\\work> ");
    assert_eq!(t.echoes.front().unwrap().text, r"PS C:\work> pwd");
    let (reply, _result) = tokio::sync::oneshot::channel();
    t.begin_question("检查目录");
    t.append_answer("检查");
    t.propose(
        ai::Command {
            command: "Get-Location".into(),
            markdown: "检查目录信息".into(),
        },
        false,
        reply,
    );
    assert_eq!(t.vt.screen().cursor_position(), (5, 12));
    t.decide(&tx, true);
    assert!(matches!(rx.try_recv(),Ok(Request::Data(b)) if b==b"Get-Location\r"));
    assert!(rx.try_recv().is_err());
    // Simulate a PSReadLine history prediction, followed by an absolute redraw.
    t.output(b"\x1b[?25lG\x1b[90mit pull");
    t.output(b"\x1b[6;13H\x1b[93mGet-Location\x1b[m\x1b[K\r\nC:\\work\r\nPS C:\\work> \x1b[?25h");
    let text = t.context(8192);
    assert!(
        !text.contains("Git pull") && !text.contains("\n\n\n"),
        "{text:?}"
    );
    assert!(text.contains(r"PS C:\work> Get-Location"), "{text:?}");
    assert!(
        !t.running
            .as_ref()
            .unwrap()
            .capture
            .screen()
            .contents()
            .contains("Git pull")
    );
    assert_eq!(t.echoes.back().unwrap().text, r"PS C:\work> Get-Location");
    t.stop();
    let ctx = Context::default();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1024., 780.))),
            ..Default::default()
        },
        |ui| {
            t.show(ui, &tx, true);
        },
    );
    let paths = out
        .shapes
        .iter()
        .filter(|shape| matches!(&shape.shape,Shape::Text(t) if t.galley.job.text == r"C:\work"))
        .count();
    out.textures_delta.clear();
    assert_eq!(
        paths, 4,
        "pwd, question, proposed command and live prompt must all use the theme"
    );
}

#[test]
fn submitted_prompts_keep_their_own_metrics_on_screen_in_scrollback_and_around_ai() {
    let ctx = Context::default();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut t = Terminal::default();
    t.options.style = crate::prompt::Style::Powerline;
    t.output(b"dev@box:~/app$ ");
    let frame = |t: &mut Terminal| {
        let mut out = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 500.))),
                ..Default::default()
            },
            |ui| {
                t.show(ui, &tx, true);
            },
        );
        let mut rendered = Vec::new();
        for shape in &out.shapes {
            if let Shape::Text(s) = &shape.shape {
                rendered.push(s.galley.job.text.clone());
            }
        }
        out.textures_delta.clear();
        rendered
    };
    frame(&mut t);
    for (code, label) in [(0, "OK"), (1, "exit 1")] {
        t.decoration.metrics.exit = Some(code);
        t.line = "pwd".into();
        t.execute(&tx);
        assert!(frame(&mut t).iter().any(|s| s == label));
        t.output(b"pwd\r\n/home/dev/app\r\ndev@box:~/app$ ");
    }
    let check = |rendered: Vec<String>| {
        let statuses = rendered
            .iter()
            .filter(|s| matches!(s.as_str(), "OK" | "exit 1"))
            .collect::<Vec<_>>();
        assert_eq!(statuses, ["OK", "exit 1"], "{rendered:?}");
    };
    check(frame(&mut t));
    t.output("more\r\n".repeat(32).as_bytes());
    t.output(b"dev@box:~/app$ ");
    check(frame(&mut t));
    t.begin_question("question");
    t.answer("reply");
    check(frame(&mut t));
    let raw = t.context(16384);
    assert_eq!(raw.matches("dev@box:~/app$ pwd").count(), 2);
    assert!(!raw.contains("exit 1") && raw.contains("reply"));
}

#[test]
fn file_directory_tracks_remote_prompts_without_changing_the_shell() {
    let mut t = Terminal::default();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    t.output(b"\x1b[32mdev@box:~/app files$ \x1b[0m");
    assert_eq!(t.directory(), Some("~/app files"));
    t.line = "cd /srv/api".into();
    t.execute(&tx);
    t.output(b"cd /srv/api\r\n[dev@box api]$ ");
    assert_eq!(t.directory(), Some("/srv/api"));
    assert!(matches!(rx.try_recv(),Ok(Request::Data(b)) if b==b"cd /srv/api\r"));
    assert!(rx.try_recv().is_err());
    t.line = "cd missing".into();
    t.execute(&tx);
    t.output(b"cd missing\r\nNo such directory\r\n[dev@box api]$ ");
    assert_eq!(t.directory(), Some("/srv/api"));
    t.output(b"\r\n\x1b]7;file://box/srv/my%20");
    t.output(b"app/%E4%B8%AD\x1b\\custom $ ");
    assert_eq!(t.directory(), Some("/srv/my app/中"));
    t.output(b"\x1b[?1049h\x1b]7;file://box/tmp\x07fake@demo:/tmp$ \x1b[?1049l");
    t.clear();
    assert_eq!(t.directory(), Some("/srv/my app/中"));
    t.disconnected();
    assert!(t.directory().is_none());
    t.output(b"dev@box:~$ ");
    assert_eq!(t.directory(), Some("~"));
}
