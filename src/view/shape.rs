//! Which view shows a table. This is the only place that decides it.
//!
//! Every view draws the rows of the same `Grid`, so filter, paging, changes, saving and export are the ones of the
//! table. A view only decides how the rows look and which of them is selected.

use gpui_kit::{component::table::TableState, *};

use super::{documents::Documents, grid::Grid, key_tree::KeyTree};
use crate::db::Engine;

pub enum Shape {
    Keys(Entity<KeyTree>),
    Documents(Entity<Documents>),
}

impl Shape {
    /// None where rows under columns are the best view, which is every SQL database and Cassandra.
    pub fn of(grid: &Entity<TableState<Grid>>, window: &mut Window, cx: &mut App) -> Option<Self> {
        let source = grid.read(cx).delegate().source.as_ref()?;
        // A document is read again by its key, so a view without one stays a table.
        let has_key = !source.table.key.is_empty();
        match source.server.engine() {
            Engine::Redis => Some(Self::Keys(cx.new(|cx| KeyTree::new(grid.clone(), window, cx)))),
            Engine::MongoDb | Engine::Elasticsearch | Engine::Qdrant if has_key => {
                Some(Self::Documents(cx.new(|cx| Documents::new(grid.clone(), window, cx))))
            }
            _ => None,
        }
    }

    pub fn view(&self) -> AnyElement {
        match self {
            Self::Keys(view) => view.clone().into_any_element(),
            Self::Documents(view) => view.clone().into_any_element(),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Keys(view) => view.focus_handle(cx).focus(window, cx),
            Self::Documents(view) => view.focus_handle(cx).focus(window, cx),
        }
    }
}
