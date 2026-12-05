//! シェル出力を行に分け、末尾を保持する。
use std::collections::VecDeque;

const LIMIT: usize = 10 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct ShellRun {
    pub run_id: String,
    pub command: String,
    pub baseline_seq: u64,
    pub history_seq: Option<u64>,
    pub lines: VecDeque<String>,
    pub partial: String,
    pub truncated: bool,
    pub status: Option<(remoru_protocol::chat::ShellExitStatus, Option<i64>)>,
    bytes: usize,
}

impl ShellRun {
    pub fn append(&mut self, data: &str) {
        for segment in data.split_inclusive('\n') {
            self.partial.push_str(segment);
            if self.partial.ends_with('\n') {
                self.partial.pop();
                if self.partial.ends_with('\r') {
                    self.partial.pop();
                }
                let line = std::mem::take(&mut self.partial);
                self.bytes += line.len() + 1;
                self.lines.push_back(line);
            }
        }
        while self.bytes + self.partial.len() > LIMIT {
            if let Some(line) = self.lines.pop_front() {
                self.bytes -= line.len() + 1;
                self.truncated = true;
            } else {
                let mut start = self.partial.len() - LIMIT;
                while !self.partial.is_char_boundary(start) {
                    start += 1;
                }
                self.partial.drain(..start);
                self.truncated = true;
                break;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStyle {
    Ok,
    Err,
    Aborted,
}
pub fn exit_style(status: remoru_protocol::chat::ShellExitStatus, code: Option<i64>) -> ExitStyle {
    match (status, code) {
        (remoru_protocol::chat::ShellExitStatus::Aborted, _) => ExitStyle::Aborted,
        (_, Some(0)) => ExitStyle::Ok,
        _ => ExitStyle::Err,
    }
}
