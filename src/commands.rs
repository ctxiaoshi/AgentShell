use crate::{ACCENT, INK, ai};
use eframe::egui::{Color32, FontId, TextFormat, text::LayoutJob};
use std::{collections::HashSet, sync::LazyLock};

const VALID: Color32 = Color32::from_rgb(111, 232, 176);
pub(super) const FLAG: Color32 = Color32::from_rgb(139, 218, 255);
const OP: Color32 = Color32::from_rgb(243, 191, 115);
const BUILTINS: &str = "cd pwd alias bg break command continue echo eval exec exit export false fg getopts hash jobs kill printf read readonly return set shift test times trap true type ulimit umask unalias unset wait";

// Fixed request once per connection. No keystrokes are sent to query command names.
pub const LIST: &str = r#"if command -v compgen >/dev/null 2>&1; then
  compgen -c
else
  sh -c 'IFS=:; for d in $PATH; do for f in "$d"/*; do if [ -f "$f" ] && [ -x "$f" ]; then printf "%s\n" "${f##*/}"; fi; done; done'
fi"#;

#[derive(Default, Clone)]
pub struct Commands {
    names: Option<HashSet<String>>,
    windows: bool,
    pub mark_unknown: bool,
}
impl Commands {
    pub fn parse(data: &[u8]) -> Self {
        let names: HashSet<_> = String::from_utf8_lossy(data)
            .lines()
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 255
                    && !s.contains(char::is_whitespace)
                    && !s.contains(char::is_control)
            })
            .map(str::to_owned)
            .collect();
        Self {
            names: (!names.is_empty()).then_some(names),
            windows: false,
            mark_unknown: false,
        }
    }
    pub fn local(names: &str) -> Self {
        let mut commands = Self::parse(names.as_bytes());
        if cfg!(windows) {
            commands.windows = true;
            commands.names = commands
                .names
                .map(|names| names.into_iter().map(|n| n.to_ascii_lowercase()).collect());
        }
        commands
    }
    pub fn route(&self, line: &str) -> ai::Route {
        let first = line.split_whitespace().next().unwrap_or_default();
        if self.windows && !first.starts_with(['?', '？']) && self.known(first) {
            ai::Route::Shell
        } else {
            ai::route(line)
        }
    }
    fn known(&self, word: &str) -> bool {
        let lower;
        let word = if self.windows {
            lower = word.to_ascii_lowercase();
            lower.as_str()
        } else {
            word
        };
        BUILTINS.split_whitespace().any(|v| v == word)
            || self.names.as_ref().map_or_else(
                || ai::COMMON.split_whitespace().any(|v| v == word),
                |set| set.contains(word),
            )
    }
    pub fn spans<'a>(&self, line: &'a str, mut draw: impl FnMut(&'a str, Color32)) {
        static TOKENS: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(
                r#"\s+|[|&;()]+|(?:[^\\\s|&;()'"]|\\.|'[^']*'?|"(?:[^"\\]|\\.)*"?)+|."#,
            )
            .unwrap()
        });
        let question = self.route(line) == ai::Route::Ask;
        let mut command = true;
        for token in TOKENS.find_iter(line) {
            let word = token.as_str();
            let color = if word.trim().is_empty() {
                INK
            } else if question {
                if word.starts_with('@') { FLAG } else { ACCENT }
            } else if word.starts_with(['|', '&', ';', '(', ')']) {
                command = true;
                OP
            } else if word.starts_with(['-', '@']) {
                FLAG
            } else if command && !word.contains('=') {
                command = matches!(word, "sudo" | "env" | "command" | "exec" | "time" | "nohup");
                if self.known(word) {
                    VALID
                } else if self.mark_unknown
                    && self.names.is_some()
                    && !word.contains(['/', '$', '\\', '\'', '"'])
                {
                    Color32::from_rgb(255, 136, 136)
                } else {
                    INK
                }
            } else {
                INK
            };
            draw(word, color);
        }
    }
    pub fn job(&self, s: &str, size: f32) -> LayoutJob {
        let mut job = LayoutJob::default();
        self.spans(s, |w, c| {
            job.append(w, 0., TextFormat::simple(FontId::monospace(size), c))
        });
        job
    }

    // Attachments override command routing, even for a path containing spaces
    // or operators. Do not run those questions through the shell tokenizer.
    pub fn input_job(&self, s: &str, size: f32, question: bool) -> LayoutJob {
        if question {
            LayoutJob::simple_singleline(s.into(), FontId::monospace(size), ACCENT)
        } else {
            self.job(s, size)
        }
    }
}

pub fn prompt_end(line: &str) -> Option<usize> {
    for (i, c) in line.char_indices() {
        if "$#%>❯➜λ➤›".contains(c) && line[i + c.len_utf8()..].starts_with(' ') {
            let prefix = &line[..i];
            if i == 0
                || prefix.contains('@')
                || (c != '%' && !prefix.contains(char::is_whitespace))
                || (c == '>'
                    && prefix
                        .strip_prefix("PS ")
                        .is_some_and(crate::prompt::windows_path))
            {
                return Some(i + c.len_utf8() + 1);
            }
        }
    }
    None
}

#[test]
fn attachment_input_never_marks_prose_as_a_missing_command() {
    let mut commands = Commands::parse(b"git\n");
    commands.mark_unknown = true;
    let text = r"@C:\Program Files\日志.txt 帮忙分析这个错误 | 找一下原因";
    let input = commands.input_job(text, 14., true);
    assert_eq!(input.text, text);
    assert!(input.sections.iter().all(|s| s.format.color == ACCENT));
    let cmd = commands.input_job("unknown-executable", 14., false);
    assert_eq!(
        cmd.sections[0].format.color,
        Color32::from_rgb(255, 136, 136)
    );
}

#[test]
fn real_commands_and_flags() {
    let commands = Commands::parse(b"ls\nsudo\nremote-only\ngrep\n");
    let input = "sudo ls -la |remote-only 'a; ls'&&grep foo; not-a-command";
    let mut output = Vec::new();
    commands.spans(input, |s, c| output.push((s, c)));
    assert_eq!(output.iter().map(|(s, _)| *s).collect::<String>(), input);
    assert_eq!(
        output
            .iter()
            .filter_map(|(s, c)| (*c == VALID).then_some(*s))
            .collect::<Vec<_>>(),
        ["sudo", "ls", "remote-only", "grep"]
    );
    assert!(output.contains(&("-la", FLAG)) && output.contains(&("not-a-command", INK)));
    let line = "dev@node:~/项目$ ls";
    assert_eq!(&line[prompt_end(line).unwrap()..], "ls");
    assert!(prompt_end("Use% Mounted").is_none());
}
