use gakode_core::{Key, KeyCode, Mods};
use gakode_vim::{Access, TextBuffer, VimMode};

use crate::attachment::{
    CLIPBOARD_LABEL, PendingImage, PendingImageState, Prepared, image_media_type,
};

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
        if self.pending_image.is_none()
            && !trimmed.contains(['\n', '\r'])
            && let Some(media_type) = image_media_type(trimmed)
        {
            self.pending_image = Some(PendingImage {
                path: trimmed.to_string(),
                media_type,
                state: PendingImageState::Loading,
            });
            return;
        }
        if self.buffer.mode() == VimMode::Insert {
            self.buffer.insert(text);
            return;
        }
        // Outside Insert mode the text goes after the cursor, like vim's `p`: a plain insert
        // would land before the last character of the draft.
        self.press(KeyCode::Esc);
        self.press(KeyCode::Char('a'));
        self.buffer.insert(text);
        self.press(KeyCode::Esc);
    }

    /// Feeds one unmodified, non-scrolling key to the buffer.
    pub fn press(&mut self, code: KeyCode) {
        self.buffer.handle(
            Key {
                code,
                mods: Mods::default(),
            },
            1,
        );
    }

    /// Starts attaching `path`; refuses a second image while one is already pending (loading,
    /// ready or failed) so the caller can offer a remove-first hint instead.
    pub fn begin_attach_path(&mut self, path: String) -> bool {
        if self.pending_image.is_some() {
            return false;
        }
        let media_type = image_media_type(&path).unwrap_or("image/*");
        self.pending_image = Some(PendingImage {
            path,
            media_type,
            state: PendingImageState::Loading,
        });
        true
    }

    /// Same single-slot rule as `begin_attach_path`, for an explicit clipboard paste.
    pub fn begin_attach_clipboard(&mut self) -> bool {
        if self.pending_image.is_some() {
            return false;
        }
        self.pending_image = Some(PendingImage {
            path: CLIPBOARD_LABEL.to_string(),
            media_type: "image/png",
            state: PendingImageState::Loading,
        });
        true
    }

    /// Clears the pending image, leaving any prompt text untouched; returns whether there was
    /// one to remove.
    pub fn remove_image(&mut self) -> bool {
        self.pending_image.take().is_some()
    }

    /// Applies an `attachment::prepare` result to the currently pending image, if any; a
    /// result for an image that was removed or replaced in the meantime is ignored.
    pub fn resolve_attach(&mut self, prepared: Result<Prepared, String>) {
        let Some(pending) = &mut self.pending_image else {
            return;
        };
        pending.state = match prepared {
            Ok(Prepared {
                image: Some(image),
                raster,
            }) => PendingImageState::Ready { image, raster },
            Ok(Prepared { image: None, .. }) => {
                PendingImageState::Error("image preview is not available in this build".into())
            }
            Err(message) => PendingImageState::Error(message),
        };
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
    use gakode_contracts::Part;

    #[test]
    fn pasting_an_image_path_attaches_instead_of_inserting_text() {
        let mut prompt = Prompt::new();
        prompt.paste("/tmp/screenshot.png");
        assert_eq!(prompt.buffer.text(), "");
        assert_eq!(
            prompt.pending_image.as_ref().map(|i| i.path.as_str()),
            Some("/tmp/screenshot.png")
        );
        assert_eq!(
            prompt.pending_image.as_ref().map(|i| &i.state),
            Some(&PendingImageState::Loading)
        );
    }

    #[test]
    fn pasting_plain_text_inserts_it() {
        let mut prompt = Prompt::new();
        prompt.paste("hello");
        assert_eq!(prompt.buffer.text(), "hello");
        assert!(prompt.pending_image.is_none());
    }

    #[test]
    fn pasting_twice_in_normal_mode_keeps_the_order() {
        let mut prompt = Prompt::new();
        prompt.paste("one\ntwo");
        prompt.paste(" three");
        assert_eq!(prompt.buffer.text(), "one\ntwo three");
        assert_eq!(prompt.buffer.mode(), VimMode::Normal);
    }

    #[test]
    fn pasting_multiline_text_inserts_it_even_if_it_looks_like_an_image_path() {
        let mut prompt = Prompt::new();
        prompt.paste("/tmp/screenshot.png\nand another line");
        assert_eq!(
            prompt.buffer.text(),
            "/tmp/screenshot.png\nand another line"
        );
        assert!(prompt.pending_image.is_none());
    }

    #[test]
    fn pasting_an_image_path_while_one_is_pending_inserts_text_instead_of_replacing_it() {
        let mut prompt = Prompt::new();
        prompt.paste("/tmp/first.png");
        prompt.paste("/tmp/second.png");
        assert_eq!(
            prompt.pending_image.as_ref().map(|i| i.path.as_str()),
            Some("/tmp/first.png")
        );
        assert_eq!(prompt.buffer.text(), "/tmp/second.png");
    }

    #[test]
    fn a_second_explicit_attach_is_rejected_while_one_is_pending() {
        let mut prompt = Prompt::new();
        assert!(prompt.begin_attach_path("/tmp/first.png".to_string()));
        assert!(!prompt.begin_attach_path("/tmp/second.png".to_string()));
        assert!(!prompt.begin_attach_clipboard());
        assert_eq!(
            prompt.pending_image.as_ref().map(|i| i.path.as_str()),
            Some("/tmp/first.png")
        );
    }

    #[test]
    fn removing_and_retrying_frees_the_slot_for_a_new_attach() {
        let mut prompt = Prompt::new();
        assert!(prompt.begin_attach_path("/tmp/first.png".to_string()));
        assert!(prompt.remove_image());
        assert!(prompt.pending_image.is_none());
        assert!(prompt.begin_attach_path("/tmp/second.png".to_string()));
        assert_eq!(
            prompt.pending_image.as_ref().map(|i| i.path.as_str()),
            Some("/tmp/second.png")
        );
    }

    #[test]
    fn resolving_a_successful_attach_marks_the_image_ready() {
        let mut prompt = Prompt::new();
        prompt.begin_attach_path("/tmp/first.png".to_string());
        prompt.resolve_attach(Ok(Prepared {
            image: Some(Part::Image {
                media_type: "image/png".into(),
                data: "AAAA".into(),
            }),
            raster: None,
        }));
        match &prompt.pending_image.as_ref().unwrap().state {
            PendingImageState::Ready { image, raster } => {
                assert_eq!(
                    image,
                    &Part::Image {
                        media_type: "image/png".into(),
                        data: "AAAA".into(),
                    }
                );
                assert!(raster.is_none());
            }
            other => panic!("expected Ready, got {other:?}"),
        }
        assert_eq!(
            prompt.pending_image.as_ref().unwrap().chip_label(),
            "/tmp/first.png (preview unavailable)"
        );
    }

    #[test]
    fn resolving_a_failed_attach_marks_the_image_errored_with_a_sanitized_message() {
        let mut prompt = Prompt::new();
        prompt.begin_attach_path("/tmp/first.png".to_string());
        prompt.resolve_attach(Err("image too large".to_string()));
        assert_eq!(
            prompt.pending_image.as_ref().unwrap().chip_label(),
            "/tmp/first.png: image too large"
        );
    }

    #[test]
    fn a_resolve_with_no_pending_image_is_ignored() {
        let mut prompt = Prompt::new();
        prompt.resolve_attach(Err("stale".to_string()));
        assert!(prompt.pending_image.is_none());
    }

    #[test]
    fn chip_label_sanitizes_control_characters_in_the_path() {
        let mut prompt = Prompt::new();
        prompt.begin_attach_path("/tmp/\u{7}evil\nname.png".to_string());
        let label = prompt.pending_image.as_ref().unwrap().chip_label();
        assert!(!label.contains('\u{7}'));
        assert!(!label.contains('\n'));
        assert!(label.starts_with("loading"));
    }

    #[test]
    fn clipboard_attach_uses_a_display_only_label_not_a_real_path() {
        let mut prompt = Prompt::new();
        assert!(prompt.begin_attach_clipboard());
        assert_eq!(
            prompt.pending_image.as_ref().map(|i| i.path.as_str()),
            Some(CLIPBOARD_LABEL)
        );
    }
}
