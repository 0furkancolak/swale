//! Shows the suggestions of `suggest` in the editor's menu.

use std::sync::Arc;

use gpui_kit::{
    App, Task, Window,
    component::input::{CompletionProvider, Rope, RopeExt as _},
};
use lsp_types::{CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, Range, TextEdit};

use crate::{
    db::Engine,
    filter::suggest::{KnownColumn, suggest_filter},
    schema::Schema,
    suggest::{Suggestions, suggest},
};

pub struct Completion {
    pub engine: Engine,
    pub schema: Arc<Schema>,
}

impl CompletionProvider for Completion {
    fn completions(
        &self,
        text: &Rope,
        cursor: usize,
        _: CompletionContext,
        _: &mut Window,
        _: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        let suggestions = suggest(&text.to_string(), cursor, self.engine, &self.schema);
        answer(suggestions, text, cursor)
    }

    /// Any typed character, because one that ends a word also has to close the menu. Pasted text and new lines
    /// ask for nothing.
    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        new_text.chars().count() == 1 && new_text != "\n"
    }
}

/// The same for the filter of one table.
pub struct FilterCompletion {
    pub engine: Engine,
    pub columns: Vec<KnownColumn>,
}

impl CompletionProvider for FilterCompletion {
    fn completions(
        &self,
        text: &Rope,
        cursor: usize,
        _: CompletionContext,
        _: &mut Window,
        _: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        let before = text.slice(..cursor).to_string();
        answer(suggest_filter(&before, self.engine, &self.columns), text, cursor)
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        new_text.chars().count() == 1 && new_text != "\n"
    }
}

fn answer(suggestions: Suggestions, text: &Rope, cursor: usize) -> Task<anyhow::Result<CompletionResponse>> {
    // What the menu highlights in each label.
    let typed = text.slice(suggestions.word_start..cursor).to_string();
    let word = Range::new(text.offset_to_position(suggestions.word_start), text.offset_to_position(cursor));
    let items = suggestions.list.into_iter().map(|suggestion| CompletionItem {
        label: suggestion.label,
        detail: Some(suggestion.detail).filter(|detail| !detail.is_empty()),
        filter_text: Some(typed.clone()),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(word, suggestion.inserted))),
        ..CompletionItem::default()
    });
    Task::ready(Ok(CompletionResponse::Array(items.collect())))
}
