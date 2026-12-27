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
    collections::VecDeque,
    time::{Duration, Instant},
};
type ResultTx = tokio::sync::oneshot::Sender<Option<String>>;
struct Run {
    prompt: String,
    capture: Parser,
    reply: ResultTx,
    seen_line: bool,
    done: bool,
    start: Instant,
    last: Instant,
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
        rect: Rect,
        screen: &vt100::Screen,
        cell: f32,
        line: f32,
    ) {
        if !(response.dragged_by(PointerButton::Primary)
            || response.drag_stopped_by(PointerButton::Primary))
        {
            return;
        }
        let (rows, cols) = screen.size();
        let locate = |p: Pos2| {
            let row = (((p.y - rect.top()) / line).floor() as u16).min(rows - 1);
            let mut col = (((p.x - rect.left()) / cell).round() as u16).min(cols);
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
pub struct Terminal {
    selection: Selection,
    pub paths: crate::completion::Completer,
    vt: Parser,
    parts: VecDeque<Part>,
    back: String,
    dirty: bool,
    running: Option<Run>,
    offer: Option<(bool, ResultTx)>,
    pub size: f32,
    pub mention: usize,
    pub after_pick: Option<usize>,
    pub line: String,
    pub refs: Vec<String>,
    pub anchor: Pos2,
    history: Vec<String>,
    index: usize,
    pub mode: Mode,
    pub raw: bool,
    pending: bool,
    pub focus: bool,
    pub picking: bool,
    composing: bool,
    pub busy: bool,
}
#[derive(Default, Clone, Copy, PartialEq)]
pub enum Mode {
    #[default]
    Auto,
    Inline,
    Direct,
}
pub enum Action {
    Send,
    Cancel,
    Submit(Route),
    Pick,
}

fn color(c: Color, default: Color32) -> Color32 {
    match c {
        Color::Default => default,
        Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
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
fn layout(ui: &Ui, t: &dyn TextBuffer, _: f32) -> std::sync::Arc<Galley> {
    let mut job = text::LayoutJob::default();
    let mut first = true;
    let line = t.as_str();
    for w in line.split_inclusive(char::is_whitespace) {
        let c = if w.starts_with('@') {
            BLUE
        } else if first && !w.trim().is_empty() {
            if ai::route(line) == Route::Ask {
                ACCENT
            } else {
                GOLD
            }
        } else if w.starts_with('-') {
            BLUE
        } else {
            INK
        };
        job.append(
            w,
            0.,
            TextFormat::simple(TextStyle::Monospace.resolve(ui.style()), c),
        );
        if !w.trim().is_empty() {
            first = matches!(w.trim(), "|" | "&&" | ";" | "sudo")
        }
    }
    ui.fonts_mut(|f| f.layout_job(job))
}
impl Default for Terminal {
    fn default() -> Self {
        Self {
            selection: Selection::default(),
            paths: Default::default(),
            size: 14.,
            parts: VecDeque::new(),
            back: String::new(),
            dirty: true,
            running: None,
            offer: None,
            mention: 0,
            after_pick: None,
            vt: Parser::new(30, 90, 1500),
            line: String::new(),
            refs: vec![],
            anchor: Pos2::ZERO,
            history: vec![],
            index: 0,
            mode: Mode::Auto,
            raw: true,
            pending: true,
            focus: true,
            picking: false,
            composing: false,
            busy: false,
        }
    }
}
impl Terminal {
    pub fn output(&mut self, data: &[u8]) {
        self.selection.grid = None;
        self.paths.reset();
        self.vt.process(data);
        self.dirty = true;
        let s = self.vt.screen();
        let (r, c) = s.cursor_position();
        let row = s
            .rows(0, c.min(s.size().1))
            .nth(r.into())
            .unwrap_or_default();
        self.pending = !prompt(&row);
        if let Some(run) = &mut self.running {
            run.capture.process(data);
            run.seen_line |= data.contains(&b'\n');
            run.last = Instant::now();
            let prefix = run
                .prompt
                .split_once(':')
                .map_or(run.prompt.as_str(), |v| v.0);
            run.done = run.seen_line
                && !s.alternate_screen()
                && (!self.pending || self.mode == Mode::Inline)
                && (row.trim_end() == run.prompt.trim_end()
                    || (prefix.contains('@')
                        && row.starts_with(prefix)
                        && row.trim_end().chars().last() == run.prompt.trim_end().chars().last()));
        }
    }
    pub fn awaiting(&self) -> bool {
        self.offer.as_ref().is_some_and(|p| !p.0)
    }
    pub fn direct(&self) -> bool {
        self.running.is_some()
            || self.vt.screen().alternate_screen()
            || self.mode == Mode::Direct
            || (self.mode == Mode::Auto && self.pending)
    }
    pub fn dimensions(&self) -> (u16, u16) {
        self.vt.screen().size()
    }
    pub fn disconnected(&mut self) {
        self.stop();
        self.paths.reset();
        if self.vt.screen().alternate_screen() {
            self.vt.process(b"\x1b[?1049l");
        }
        self.vt.process(b"\x1b[0m\x1b[?25h\r\n");
        self.output("\x1b[33m--- 已断开 · 可以重新连接 ---\x1b[0m\r\n".as_bytes());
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
    }
    fn live(&mut self) -> String {
        self.backfill();
        if self.back.is_empty() {
            self.vt.screen().contents()
        } else {
            format!("{}\n{}", self.back, self.vt.screen().contents())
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
    fn prompt_line(&self) -> String {
        let s = self.vt.screen();
        let (r, c) = s.cursor_position();
        s.rows(0, c.min(s.size().1))
            .nth(r.into())
            .unwrap_or_default()
    }
    pub fn clear(&mut self) {
        if self.busy || self.vt.screen().alternate_screen() {
            return;
        }
        let last = self.prompt_line();
        let (r, c) = self.dimensions();
        self.vt = Parser::new(r, c, 1500);
        self.vt.process(last.as_bytes());
        self.back.clear();
        self.parts.clear();
        self.selection = Selection::default();
        self.dirty = true;
    }
    fn freeze(&mut self, question: &str) {
        if self.vt.screen().alternate_screen() || (self.pending && self.mode != Mode::Inline) {
            return;
        }
        let last = self.prompt_line();
        let mut body = self.live();
        if question.is_empty() {
            if let Some(prefix) = body.trim_end().strip_suffix(last.trim_end()) {
                body = prefix.trim_end().into();
            }
        } else {
            body.push_str(question)
        }
        if !body.is_empty() {
            self.parts.push_back(Part::Shell(body));
        }
        let (r, c) = self.dimensions();
        self.vt = Parser::new(r, c, 1500);
        self.vt.process(last.as_bytes());
        self.back.clear();
        self.dirty = true;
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
    pub fn answer(&mut self, q: &str, a: &str) {
        self.freeze(q);
        self.parts.push_back(Part::Reply(
            a.chars()
                .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                .collect(),
        ));
        self.busy = false;
        self.focus = true;
    }
    pub fn propose(&mut self, q: &str, proposal: ai::Command, auto: bool, reply: ResultTx) {
        self.freeze(q);
        self.parts
            .push_back(Part::Reply(if proposal.markdown.is_empty() {
                "在当前终端执行以下命令。".into()
            } else {
                proposal.markdown
            }));
        self.parts.push_back(Part::Command(proposal.command, ""));
        self.offer = Some((auto, reply));
    }
    pub fn decide(&mut self, tx: &Sender, execute: bool) {
        let prompt = self.prompt_line();
        if execute
            && (self.direct()
                || (self.pending && self.mode != Mode::Inline)
                || !self.line.is_empty())
        {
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
        self.pending = true;
        self.running = Some(Run {
            prompt,
            capture: Parser::new(180, self.dimensions().1, 0),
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
                let text = run.capture.screen().contents();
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
    }
    pub fn execute(&mut self, tx: &Sender) {
        if !self.line.trim().is_empty() {
            if self.history.len() >= 100 {
                self.history.remove(0);
            }
            self.history.push(self.line.clone());
        }
        let _ = tx.send(Request::Data(format!("{}\r", self.line).into_bytes()));
        self.pending = true;
        self.reset_line();
    }
    pub fn show(&mut self, ui: &mut Ui, tx: &Sender, active: bool) -> Option<Action> {
        self.show_inline(ui, tx, active, None)
    }
    pub fn show_inline(
        &mut self,
        ui: &mut Ui,
        tx: &Sender,
        active: bool,
        preview: Option<(&mut String, &crate::Model)>,
    ) -> Option<Action> {
        let active_line = active && preview.is_none();
        let rect = ui.available_rect_before_wrap();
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
            self.selection.grid = None;
            self.vt.screen_mut().set_size(rows, cols);
            self.dirty = true;
            let _ = tx.send(Request::Resize(cols, rows));
        }
        self.tick();
        self.backfill();
        let paste = preview.is_none()
            && self
                .selection
                .handle(ui, rect, active_line, self.vt.screen());
        if active_line
            && (paste
                || ui.input_mut(|i| i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::V)))
            && (!self.busy || self.running.is_some())
        {
            self.focus = true;
            ui.ctx().send_viewport_cmd(ViewportCommand::RequestPaste);
        }
        if self.vt.screen().alternate_screen() {
            return self.grid(ui, tx, active, cell, line, rect);
        }
        let ready = active_line
            && !self.direct()
            && (!self.pending || self.mode == Mode::Inline)
            && self.line.is_empty();
        let auto = self.offer.as_ref().is_some_and(|p| p.0);
        let mut decision = None;
        let mut action = None;
        ScrollArea::vertical()
            .id_salt("transcript")
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                ui.set_width((rect.width() - 12.).max(80.));
                ui.spacing_mut().item_spacing.y = 3.;
                let mut parts = self.parts.iter().peekable();
                while let Some(part) = parts.next() {
                    match part {
                        Part::Shell(text) => markdown::shell(ui, text, self.size),
                        Part::Reply(body) => {
                            let cmd = if let Some(Part::Command(s, state)) = parts.peek() {
                                let pair = Some((s.as_str(), *state));
                                parts.next();
                                pair
                            } else {
                                None
                            };
                            if let Some(choice) =
                                markdown::assistant(ui, body, cmd, self.size, ready)
                            {
                                decision = Some(choice)
                            }
                        }
                        Part::Command(..) => {}
                    }
                }
                if !self.back.is_empty() {
                    markdown::shell(ui, &self.back, self.size);
                }
                let s = self.vt.screen();
                let visible =
                    (s.cursor_position().0 as usize + 1).max(s.contents().lines().count());
                let live = Rect::from_min_size(
                    ui.available_rect_before_wrap().min,
                    vec2(ui.available_width(), visible as f32 * line),
                );
                action = self.grid(ui, tx, active_line, cell, line, live);
                if let Some((prompt, model)) = preview {
                    ui.add_space(5.);
                    action = ui
                        .add_enabled_ui(active, |ui| {
                            review_prompt(ui, prompt, model, rect.height(), self.size)
                        })
                        .inner;
                }
            });
        if let Some(value) = decision.or((auto && ready).then_some(true)) {
            self.decide(tx, value);
        }
        action
    }
    fn grid(
        &mut self,
        ui: &mut Ui,
        tx: &Sender,
        active: bool,
        cell_width: f32,
        line_height: f32,
        rect: Rect,
    ) -> Option<Action> {
        let (rows, cols) = self.dimensions();
        let response = ui
            .allocate_rect(rect, Sense::click_and_drag())
            .on_hover_cursor(CursorIcon::Text);
        self.selection.drag(
            ui,
            &response,
            rect,
            self.vt.screen(),
            cell_width,
            line_height,
        );
        if active && response.clicked() {
            self.focus = true
        }
        self.raw = self.direct();
        let s = self.vt.screen();
        let pen = ui.painter_at(rect);
        let point = |r: u16, c: u16| rect.min + vec2(c as f32 * cell_width, r as f32 * line_height);
        let (r, c) = s.cursor_position();
        for (y, row) in s.rows(0, cols).enumerate() {
            let range = row
                .find(
                    ["$ ", "# ", "% ", "> ", "❯ "]
                        .iter()
                        .find(|p| {
                            row.starts_with(**p)
                                || row.split_once(**p).is_some_and(|(s, _)| {
                                    s.contains('@')
                                        || !s.contains(char::is_whitespace) && **p != "% "
                                })
                        })
                        .copied()
                        .unwrap_or("\0"),
                )
                .map(|i| {
                    let start = row[..i].chars().count() + 2;
                    let end = start
                        + row
                            .chars()
                            .skip(start)
                            .take_while(|c| !c.is_whitespace())
                            .count();
                    start..end
                });
            for x in 0..cols {
                let Some(cell) = s.cell(y as u16, x) else {
                    continue;
                };
                let mut fg = color(cell.fgcolor(), INK);
                let mut bg = color(cell.bgcolor(), BG);
                if cell.inverse() {
                    std::mem::swap(&mut fg, &mut bg)
                }
                if cell.fgcolor() == Color::Default
                    && let Some(ref cmd) = range
                {
                    if cmd.contains(&(x as usize)) {
                        fg = GOLD
                    } else if (x as usize) < cmd.start && row.contains('@') {
                        fg = ACCENT
                    }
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
        let pos = point(r, c.min(cols - 1));
        if self.raw || self.busy {
            self.paths.reset();
            if !s.hide_cursor() {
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
                            let _ = tx.send(Request::Data(b));
                        }
                    }
                });
            }
            return None;
        }
        let id = ui.scope_id().with("shell-line");
        if active && (self.focus || ui.memory(|m| m.focused().is_none())) {
            ui.memory_mut(|m| m.request_focus(id));
            self.focus = false;
        }
        let focused = active && ui.memory(|m| m.has_focus(id));
        if focused {
            if !self.composing
                && !self.picking
                && let Some(pick) = self.paths.keys(ui.ctx())
            {
                self.after_pick = Some(pick.apply(&mut self.line));
                self.focus = true;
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
                        self.paths.reset();
                        self.index = self.index.saturating_sub(1);
                        self.line = self.history.get(self.index).cloned().unwrap_or_default();
                    }
                    if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                        self.paths.reset();
                        self.index = (self.index + 1).min(self.history.len());
                        self.line = self.history.get(self.index).cloned().unwrap_or_default();
                    }
                    if i.consume_key(Modifiers::NONE, Key::Tab) {
                        let _ = tx.send(Request::Data(format!("{}\t", self.line).into_bytes()));
                        self.pending = true;
                        self.reset_line();
                    }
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
            if self.picking && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.picking = false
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
        let before = self.line.matches('@').count();
        if let Some(index) = self.after_pick.take()
            && let Some(mut state) = TextEdit::load_state(ui.ctx(), id)
        {
            state
                .cursor
                .set_char_range(Some(text::CCursorRange::one(text::CCursor::new(index))));
            state.store(ui.ctx(), id);
        }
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
            if self.line.matches('@').count() > before
                && !ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Paste(_))))
            {
                let end = out.cursor_range.map_or(self.line.len(), |cur| {
                    self.line
                        .char_indices()
                        .nth(cur.primary.index.into())
                        .map_or(self.line.len(), |p| p.0)
                });
                if let Some(n) = self.line[..end].rfind('@') {
                    self.mention = n;
                    self.paths.reset();
                    self.picking = true;
                    return Some(Action::Pick);
                }
            }
            if !self.line.contains('@') {
                self.picking = false;
            }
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
            if let Some(pick) = self.paths.popup(ui.ctx(), self.anchor) {
                self.after_pick = Some(pick.apply(&mut self.line));
                self.focus = true;
            }
        } else {
            self.paths.reset();
        }
        if focused && !self.composing && ui.input(|i| i.key_pressed(Key::Enter)) {
            self.picking = false;
            self.paths.reset();
            self.focus = true;
            let route = if !self.refs.is_empty() {
                Route::Ask
            } else {
                ai::route(&self.line)
            };
            return Some(Action::Submit(route));
        }
        None
    }
}

fn review_prompt(
    ui: &mut Ui,
    prompt: &mut String,
    model: &crate::Model,
    height: f32,
    size: f32,
) -> Option<Action> {
    use crate::{BORDER, MUTED, PANEL, PasteTarget, WARN, icons};
    let mut action = None;
    Frame::new()
        .fill(PANEL)
        .corner_radius(6.)
        .inner_margin(12)
        .stroke(Stroke::new(1., BORDER))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.;
            ui.horizontal(|ui| {
                icons::mark(ui, "braces", 16., ACCENT);
                ui.add(
                    Label::new(
                        RichText::new(format!(
                            "{}   ·   {}   ·   {}",
                            model.name,
                            model.access.label(),
                            model.url
                        ))
                        .size(13.)
                        .color(MUTED),
                    )
                    .truncate(),
                )
                .on_hover_text(&model.url);
            });
            if model.access == ai::Access::Full {
                ui.colored_label(WARN, "完全访问已开启，模型可直接执行命令。");
            }
            ui.horizontal_wrapped(|ui| {
                if icons::button(ui, "play", "发送给模型", ACCENT, BG) {
                    action = Some(Action::Send);
                }
                if ui.button("取消").clicked() {
                    action = Some(Action::Cancel);
                }
                ui.weak("将附带近期输出及所选附件");
            });
            ui.collapsing("查看或修改发送内容", |ui| {
                ui.weak("请检查敏感信息。执行结果会继续发给此模型。");
                ScrollArea::vertical()
                    .id_salt("review")
                    .max_height((height * 0.32).max(100.))
                    .show(ui, |ui| {
                        ui.add(
                            TextEdit::multiline(prompt)
                                .font(FontId::monospace(size - 1.))
                                .desired_width(f32::INFINITY),
                        )
                        .paste_on_right_click();
                    });
            });
        });
    if ui.is_enabled() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        action = Some(Action::Cancel);
    }
    action
}
#[test]
fn transcript() {
    let mut t = Terminal::default();
    t.output(b"dev@host:~$ ");
    assert!(!t.pending);
    t.output(b"sudo ls\r\nPassword: ");
    assert!(t.pending);
    t.output(b"\r\n\x1b[31merror\x1b[0m\r\ndev@host:~$ ");
    t.answer("why", "\x1b[2Jresult");
    let c = t.context(12000);
    assert!(c.contains("error") && c.contains("result") && !c.contains('\x1b'));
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
    term.busy = true;
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    term.propose("查看目录", command(), false, reply);
    frame(&mut term, true);
    assert!(rx.try_recv().is_err());
    term.decide(&send, false);
    assert!(answer.try_recv().unwrap().is_none());
    let (reply, _result) = tokio::sync::oneshot::channel();
    term.propose("查看目录", command(), true, reply);
    frame(&mut term, false);
    assert!(rx.try_recv().is_err());
    frame(&mut term, true);
    assert!(matches!(rx.try_recv(),Ok(Request::Data(b)) if b==b"pwd\r"));
    frame(&mut term, true);
    assert!(rx.try_recv().is_err());
    term.stop();
    term.output(b"sudo ls\r\nPassword: ");
    let (reply, _pending) = tokio::sync::oneshot::channel();
    term.propose("查看目录", command(), true, reply);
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
    frame(&mut t, vec![Event::Paste("cat ./re".into())]);
    assert_eq!(t.line, "cat ./re");
    assert!(matches!(rx.try_recv(), Ok(Request::Resize(..))));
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
    frame(&mut t, vec![key(Key::Enter)]);
    assert_eq!(t.line, r"cat ./report\ \$\(a\).txt");
    assert!(rx.try_recv().is_err());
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
fn inline_review_and_single_click_execution() {
    let ctx = Context::default();
    crate::theme(&ctx);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut term = Terminal::default();
    term.output(b"dev@host:~$ ");
    let mut prompt = "recent output".to_string();
    let model = crate::Model::default();
    let mut draw = |term: &mut Terminal, events, review: bool, button: &str| {
        let mut action = None;
        let mut out = ctx.run_ui(
            RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(850., 600.))),
                ..Default::default()
            },
            |ui| {
                action = term.show_inline(ui, &tx, true, review.then_some((&mut prompt, &model)));
            },
        );
        out.textures_delta.clear();
        let point = out.shapes.iter().find_map(|shape| match &shape.shape {
            Shape::Text(t) if t.galley.job.text == button => Some(t.pos + vec2(5., 6.)),
            _ => None,
        });
        (action, point)
    };
    let mut click = |term: &mut Terminal, review: bool, button: &str| {
        draw(term, vec![], review, button);
        let pos = draw(term, vec![], review, button).1.expect("inline button");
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
        draw(term, mouse(true), review, button);
        draw(term, mouse(false), review, button).0
    };
    assert!(matches!(
        click(&mut term, true, "发送给模型"),
        Some(Action::Send)
    ));
    assert!(matches!(rx.try_recv(), Ok(Request::Resize(..))));
    assert!(rx.try_recv().is_err());
    let (reply, _result) = tokio::sync::oneshot::channel();
    term.busy = true;
    term.propose(
        "查看工作目录",
        ai::Command {
            command: "pwd".into(),
            markdown: "当前路径".into(),
        },
        false,
        reply,
    );
    assert!(click(&mut term, false, "立即执行").is_none());
    assert!(matches!(rx.try_recv(),Ok(Request::Data(data)) if data==b"pwd\r"));
    assert!(rx.try_recv().is_err());
}
