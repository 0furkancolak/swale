//! Who wrote the text in an editor, which the review of a change tells.

use gpui_kit::{App, Global};

/// Claude wrote a query since Swale was started. A text that comes from the history or a file may be that one.
struct ClaudeWrote;

impl Global for ClaudeWrote {}

/// Whether the text in the editor is Claude's. A person who edits it has not necessarily read all of it.
#[derive(Default)]
pub struct Origin {
    /// What Claude wrote last.
    claudes_text: Option<String>,
    began_as_claudes: bool,
}

impl Origin {
    pub fn claude_wrote(text: String, cx: &mut App) -> Self {
        cx.set_global(ClaudeWrote);
        Self::claudes(text)
    }

    /// For a text that was not typed into this editor.
    pub fn of_other_text(text: &str, is_claudes: bool, cx: &App) -> Self {
        let may_be_claudes = is_claudes || cx.has_global::<ClaudeWrote>();
        if may_be_claudes && !text.trim().is_empty() {
            Self::claudes(text.to_owned())
        } else {
            Self::default()
        }
    }

    fn claudes(text: String) -> Self {
        Self { began_as_claudes: true, claudes_text: Some(text) }
    }

    /// An editor that was emptied starts anew.
    pub fn on_change(&mut self, text: &str) {
        self.began_as_claudes &= !text.trim().is_empty();
    }

    pub fn is_claude(&self, text: &str) -> bool {
        // Undo can bring it back into an editor that was empty.
        let is_back = |written: &String| text.contains(written.trim());
        self.began_as_claudes || self.claudes_text.as_ref().is_some_and(is_back)
    }
}

#[cfg(test)]
mod tests {
    // Not everything, because gpui has a `test` of its own.
    use super::Origin;

    #[test]
    fn a_text_stays_claudes_until_the_editor_is_emptied() {
        let mut origin = Origin::default();
        assert!(!origin.is_claude("drop table orders"));
        origin = Origin::claudes("drop table orders".into());
        origin.on_change("drop table orders; select 1");
        assert!(origin.is_claude("drop table order_lines"));
        origin.on_change(" ");
        assert!(!origin.is_claude("create table mine (id)"));
        assert!(origin.is_claude("drop table orders"), "undo brought it back");
    }
}
