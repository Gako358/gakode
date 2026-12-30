#[derive(Clone, Debug, PartialEq)]
pub enum QuestionState {
    Options { selected: usize },
    Freeform { text: String },
}

pub struct AttentionState {
    pub question: QuestionState,
}

impl AttentionState {
    pub fn new() -> Self {
        Self {
            question: QuestionState::Options { selected: 0 },
        }
    }

    pub fn reset(&mut self) {
        self.question = QuestionState::Options { selected: 0 };
    }
}

impl Default for AttentionState {
    fn default() -> Self {
        Self::new()
    }
}
