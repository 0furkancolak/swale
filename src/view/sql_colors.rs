//! Colors for statements, the same in the editor and wherever a statement is shown.

use std::{ops::Range, rc::Rc};

use gpui_kit::{
    base::input::{FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter, InputHighlighterFactory},
    component::input::{EditorState, Rope},
    *,
};

use crate::{
    db::Engine,
    workbench::coloring::{Kind, kinds},
};

/// Without gaps, as the editor and `StyledText` want them.
pub fn styles(
    kinds: &[(Range<usize>, Kind)],
    range: &Range<usize>,
    theme: &dyn HighlightStyleResolver,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut styles = Vec::new();
    let mut end = range.start;
    let first = kinds.partition_point(|(part, _)| part.end <= range.start);
    for (part, kind) in kinds[first..].iter().take_while(|(part, _)| part.start < range.end) {
        let part = part.start.max(range.start)..part.end.min(range.end);
        if end < part.start {
            styles.push((end..part.start, HighlightStyle::default()));
        }
        end = part.end;
        let style = kind.theme_name().and_then(|name| theme.style(name)).unwrap_or_default();
        styles.push((part, style));
    }
    if end < range.end {
        styles.push((end..range.end, HighlightStyle::default()));
    }
    styles
}

/// In place of the kit's grammar.
pub fn color_sql(editor: &mut EditorState, engine: Engine, cx: &mut Context<EditorState>) {
    let factory: InputHighlighterFactory = Rc::new(move |language| {
        (language == "sql")
            .then(|| Box::new(SqlColors { engine, kinds: Vec::new() }) as Box<dyn InputHighlighter>)
    });
    editor.set_highlighter_factory(factory, cx);
}

struct SqlColors {
    engine: Engine,
    kinds: Vec<(Range<usize>, Kind)>,
}

impl InputHighlighter for SqlColors {
    fn language(&self) -> SharedString {
        "sql".into()
    }

    // shortcut: reads the whole text for every key. Read from the changed statement on when long scripts get slow.
    fn update(
        &mut self,
        _: Option<InputEdit>,
        text: &Rope,
        _: bool,
        _: &mut Window,
        _: &mut Context<EditorState>,
    ) {
        self.kinds = kinds(&text.to_string(), self.engine);
    }

    fn styles(
        &self,
        range: &Range<usize>,
        theme: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        styles(&self.kinds, range, theme)
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}
