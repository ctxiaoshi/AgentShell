use std::{ops::Range, sync::Arc};
pub const TEXT_LIMIT: u64 = 64 << 20;
const PAGE_BYTES: usize = 256 << 10;
const PAGE_LINES: usize = 4096;

// Give egui a bounded amount of text to shape, even for a minified, single-line file.
// Page breaks are only for display. They must never add or remove a byte on save.
struct Page {
    source: Range<usize>,
    text: String,
    breaks: usize,
    changed: bool,
}
pub struct Editor {
    pub original: Arc<String>,
    pages: Vec<Page>,
    pub current: usize,
}
impl Editor {
    pub fn new(text: String) -> Self {
        let mut pages = Vec::new();
        let mut start = 0;
        loop {
            let stop = text.floor_char_boundary((start + PAGE_BYTES).min(text.len()));
            let mut end = stop;
            let mut last = start;
            let mut breaks = 0;
            for (i, _) in text[start..stop].match_indices('\n') {
                last = start + i + 1;
                breaks += 1;
                if breaks == PAGE_LINES {
                    end = last;
                    break;
                }
            }
            if stop < text.len() && last > start {
                end = last;
            }
            if text[..end].ends_with('\r') && text[end..].starts_with('\n') {
                end += 1;
                breaks += 1;
            }
            pages.push(Page {
                source: start..end,
                text: text[start..end].into(),
                breaks,
                changed: false,
            });
            if end == text.len() {
                break;
            }
            start = end;
        }
        Self {
            original: Arc::new(text),
            pages,
            current: 0,
        }
    }
    pub fn count(&self) -> usize {
        self.pages.len()
    }
    pub fn first_line(&self) -> usize {
        1 + self.pages[..self.current]
            .iter()
            .map(|p| p.breaks)
            .sum::<usize>()
    }
    pub fn page(&mut self) -> &mut String {
        &mut self.pages[self.current].text
    }
    pub fn update(&mut self) -> bool {
        let page = &mut self.pages[self.current];
        page.changed = page.text != self.original[page.source.clone()];
        page.breaks = page.text.matches('\n').count();
        self.pages.iter().any(|p| p.changed)
    }
    pub fn contents(&self) -> String {
        let mut out = String::with_capacity(self.pages.iter().map(|p| p.text.len()).sum());
        for p in &self.pages {
            out.push_str(&p.text);
        }
        out
    }
}

#[test]
fn large_file_roundtrip() {
    let input = format!(
        "{}\r\n{}{}",
        "a".repeat(PAGE_BYTES - 1),
        "中文🧰".repeat(325000),
        "line\r\n".repeat(10000)
    );
    assert!(input.len() > 2 << 20 && input.len() <= TEXT_LIMIT as usize);
    let mut editor = Editor::new(input.clone());
    assert!(editor.count() > 3);
    assert_eq!(editor.contents(), input);
    assert!(editor.page().ends_with("\r\n"));
    editor.page().insert_str(0, "新增\n");
    assert!(editor.update());
    editor.current = 1;
    assert_eq!(editor.first_line(), 3);
    assert!(editor.update());
    editor.current = editor.count() - 1;
    editor.page().push_str("end");
    assert_eq!(editor.contents(), format!("新增\n{input}end"));
    assert_eq!(editor.original.as_str(), input);
    let mut empty = Editor::new(String::new());
    assert!(!empty.update());
}
