//! Saved and earlier queries for the quick search.

use std::collections::HashSet;

use gpui_kit::{assets::IconName, component::WindowExt as _, component::notification::Notification, *};

use super::{About, QueryText, Workbench};
use crate::workbench::{
    history::{self, History},
    saved::SavedQueries,
};

/// The page of all earlier queries is for what is older.
const MAX_EARLIER: usize = 50;

/// A query that can be opened again. Opening never runs it.
#[derive(Clone)]
pub struct Recalled {
    pub icon: IconName,
    pub name: SharedString,
    pub detail: SharedString,
    source: Source,
}

#[derive(Clone)]
enum Source {
    Saved(String),
    Earlier { database: String, statement: String },
}

impl Workbench {
    /// The saved ones first. What cannot be read is left out here, the lists on the query page say why.
    pub fn recalled(&self) -> Vec<Recalled> {
        let saved = SavedQueries::in_data_folder(&self.data_folder).list().unwrap_or_default();
        let saved = saved.into_iter().map(|query| Recalled {
            icon: IconName::File,
            name: query.name.clone().into(),
            detail: tr!("Saved query").into(),
            source: Source::Saved(query.name),
        });
        let history = History::of_connection(&self.data_folder, &self.connection_id);
        let now = history::now();
        let mut known = HashSet::new();
        let entries = history.entries().unwrap_or_default().into_iter();
        let earlier = entries.filter(|entry| known.insert(entry.statement.clone())).take(MAX_EARLIER);
        let earlier = earlier.map(|entry| Recalled {
            icon: IconName::RotateCcwClock,
            name: entry.statement.split_whitespace().collect::<Vec<_>>().join(" ").into(),
            detail: tr!("Ran %{when}", when = history::age(entry.time, now)).into(),
            source: Source::Earlier { database: entry.database, statement: entry.statement },
        });
        saved.chain(earlier).collect()
    }

    pub fn open_recalled(
        &mut self,
        database: &str,
        recalled: Recalled,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (database, text, saved_as) = match recalled.source {
            Source::Earlier { database, statement } => (database, statement, None),
            Source::Saved(name) => match SavedQueries::in_data_folder(&self.data_folder).read(&name) {
                Ok(text) => (database.to_owned(), text, Some(name)),
                Err(error) => {
                    return window.push_notification(Notification::error(format!("{error:#}")), cx);
                }
            },
        };
        let query = QueryText { text: text.into(), saved_as, ..QueryText::default() };
        self.push(&database, About::Query(query), window, cx);
    }
}
