//! ライブの AI 実行のパートを組み立てる。
use remoru_protocol::part::Part;

#[derive(Debug, Clone, Default)]
pub struct ChatRun {
    pub parts: Vec<Part>,
}

impl ChatRun {
    pub fn push(&mut self, part: Part) {
        match part {
            Part::Text { text } => {
                if let Some(Part::Text { text: previous }) = self.parts.last_mut() {
                    previous.push_str(&text);
                } else {
                    self.parts.push(Part::Text { text });
                }
            }
            Part::Tool { ref tool_id, .. } => {
                if let Some(existing) = self
                    .parts
                    .iter_mut()
                    .find(|p| matches!(p, Part::Tool { tool_id: id, .. } if id == tool_id))
                {
                    *existing = part;
                } else {
                    self.parts.push(part);
                }
            }
            other => self.parts.push(other),
        }
    }
}
