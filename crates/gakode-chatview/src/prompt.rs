use gakode_vim::{Access, TextBuffer};

use crate::attachment::{PendingImage, image_media_type};

pub struct Prompt {
    pub buffer: TextBuffer,
    pub pending_image: Option<PendingImage>,
    pub pending_ctrl_c: bool,
    pub pending_ctrl_x: bool,
}

impl Prompt {
    pub fn new() -> Self {
        Self {
            buffer: TextBuffer::new(Access::Editable),
            pending_image: None,
            pending_ctrl_c: false,
            pending_ctrl_x: false,
        }
    }

    pub fn paste(&mut self, text: &str) {
        let trimmed = text.trim();
        if !trimmed.contains(['\n', '\r'])
            && let Some(media_type) = image_media_type(trimmed)
        {
            self.pending_image = Some(PendingImage {
                path: trimmed.to_string(),
                media_type,
            });
            return;
        }
        self.buffer.insert(text);
    }
}

impl Default for Prompt {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasting_an_image_path_attaches_instead_of_inserting_text() {
        let mut prompt = Prompt::new();
        prompt.paste("/tmp/screenshot.png");
        assert_eq!(prompt.buffer.text(), "");
        assert_eq!(
            prompt.pending_image.as_ref().map(|i| i.path.as_str()),
            Some("/tmp/screenshot.png")
        );
    }

    #[test]
    fn pasting_plain_text_inserts_it() {
        let mut prompt = Prompt::new();
        prompt.paste("hello");
        assert_eq!(prompt.buffer.text(), "hello");
        assert!(prompt.pending_image.is_none());
    }
}
