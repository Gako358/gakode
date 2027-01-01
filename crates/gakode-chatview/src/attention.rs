use std::collections::BTreeSet;

use gakode_contracts::QuestionOption;

#[derive(Clone, Debug, PartialEq)]
pub enum QuestionState {
    Options { selected: usize },
    Freeform { text: String },
}

pub struct AttentionState {
    pub question: QuestionState,
    /// Options ticked in a question that accepts several.
    pub checked: BTreeSet<usize>,
}

impl AttentionState {
    pub fn new() -> Self {
        Self {
            question: QuestionState::Options { selected: 0 },
            checked: BTreeSet::new(),
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn checked_labels(&self, options: &[QuestionOption]) -> Vec<String> {
        self.checked
            .iter()
            .filter_map(|i| options.get(*i))
            .map(|o| o.label.clone())
            .collect()
    }
}

impl Default for AttentionState {
    fn default() -> Self {
        Self::new()
    }
}
