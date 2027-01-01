use anyhow::{Result, ensure};
use serde_json::Value;

// Decode complete SSE events, never individual HTTP chunks: either an SSE
// field or a UTF-8 code point can straddle two transport reads.
#[derive(Default)]
pub(super) struct Reply {
    line: Vec<u8>,
    data: String,
    text: String,
    sent: usize,
    finished: bool,
    truncated: bool,
    pub done: bool,
}

impl Reply {
    pub fn push(&mut self, bytes: &[u8]) -> Result<()> {
        for fragment in bytes.split_inclusive(|b| *b == b'\n') {
            if self.done {
                break;
            }
            self.line.extend_from_slice(fragment);
            if !fragment.ends_with(b"\n") {
                continue;
            }
            let line = std::str::from_utf8(&self.line)?
                .trim_end_matches(['\r', '\n'])
                .trim_start_matches('\u{feff}');
            if line.is_empty() {
                self.event()?;
            } else if let Some(value) = line.strip_prefix("data:") {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(value.strip_prefix(' ').unwrap_or(value));
            }
            self.line.clear();
        }
        Ok(())
    }

    fn event(&mut self) -> Result<()> {
        let raw = self.data.trim();
        if raw.is_empty() {
            return Ok(());
        }
        if raw == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let value: Value = serde_json::from_str(raw)?;
        ensure!(
            value.get("error").is_none_or(Value::is_null),
            "模型流返回错误"
        );
        let choice = &value["choices"][0];
        if let Some(chunk) = choice["delta"]["content"]
            .as_str()
            .or_else(|| choice["message"]["content"].as_str())
        {
            self.text.push_str(chunk);
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finished = true;
            self.truncated = reason == "length";
            ensure!(matches!(reason, "length" | "stop"), "模型未正常完成回答");
        }
        self.data.clear();
        Ok(())
    }

    pub fn delta(&mut self) -> Option<String> {
        let trimmed = self.text.trim_start();
        if trimmed.is_empty() {
            return None;
        }
        // Stream only the human-readable part of a potential command. Never
        // expose partial JSON as a runnable proposal or interpret a prefix.
        let markdown;
        let visible = if let Some(obj) = trimmed.strip_prefix('{') {
            let field = obj
                .trim_start()
                .strip_prefix("\"markdown\"")?
                .trim_start()
                .strip_prefix(':')?
                .trim_start();
            if !field.starts_with('"') || field.len() > 64 * 1024 {
                return None;
            }
            let quoted = format!("{field}\"");
            markdown = serde_json::Deserializer::from_str(&quoted)
                .into_iter::<String>()
                .next()?
                .ok()?;
            &markdown
        } else {
            &self.text
        };
        let next = visible.get(self.sent..)?;
        if next.is_empty() {
            return None;
        }
        self.sent = visible.len();
        Some(next.to_owned())
    }

    pub fn finish(mut self) -> Result<String> {
        self.push(b"\n\n")?;
        ensure!(self.finished || self.done, "模型流意外中断");
        ensure!(!self.text.is_empty(), "模型未返回文本");
        if self.truncated {
            self.text.push_str("\n\n[模型达到输出上限，回答已截断]");
        }
        Ok(self.text)
    }
}

#[test]
fn split_utf8_and_json_commands() -> Result<()> {
    let mut stream = Reply::default();
    let mut visible = String::new();
    for fragment in [
        r#"{"markdown":"检查"#,
        r#"路径","command":"Get-"#,
        r#"Location"}"#,
    ] {
        let data = serde_json::json!({"choices":[{"delta":{"content":fragment}}]});
        for byte in format!(": ping\r\ndata: {data}\r\n\r\n").bytes() {
            stream.push(&[byte])?;
            if let Some(delta) = stream.delta() {
                visible.push_str(&delta);
            }
        }
    }
    assert_eq!(visible, "检查路径");
    stream.push(b"data: [DONE]\n\n")?;
    let answer = stream.finish()?;
    assert_eq!(super::instruction(&answer).unwrap().command, "Get-Location");
    let mut broken = Reply::default();
    broken.push(b"data: {\"choices\":[{\"delta\":{\"content\":\"incomplete\"}}]}\n\n")?;
    assert!(broken.finish().is_err());
    Ok(())
}
