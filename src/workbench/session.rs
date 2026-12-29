//! What was open, so the next start can bring it back: names, positions, filters and query texts. Never rows,
//! and never whether production was unlocked.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use super::files;
use crate::filter::Condition;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedTab {
    Query {
        database: String,
        text: String,
        saved_as: Option<String>,
        /// Claude wrote it, which the review of a change tells also after a restart.
        #[serde(default)]
        is_claudes: bool,
    },
    Table {
        #[serde(flatten)]
        table: TableName,
        #[serde(default)]
        look: TableLook,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableName {
    pub database: String,
    pub schema: String,
    pub name: String,
}

/// How the person left a table.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TableLook {
    pub shows_structure: bool,
    /// The selected row as a form, beside the others.
    pub shows_row_form: bool,
    /// Rows under columns, where another view would be the usual one.
    pub shows_as_table: bool,
    pub filter: String,
    /// Picked, next to the typed one.
    pub conditions: Vec<Condition>,
    pub sort: Option<SavedSort>,
    /// By name, and only the ones that were changed by hand.
    pub column_widths: BTreeMap<String, f32>,
    pub columns: ColumnLayout,
}

/// Which columns the person sees and where, by name. Empty for a table as it comes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColumnLayout {
    /// Columns that are not in it come last.
    pub order: Vec<String>,
    pub hidden: BTreeSet<String>,
    /// They stay at the left while the others scroll.
    pub pinned: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSort {
    pub column: String,
    pub descending: bool,
}

/// What the tree on the left looked like. Its rows are known by their ids.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedTree {
    /// Rows that were opened or closed by hand.
    pub toggled: BTreeMap<String, bool>,
    pub first_visible_row: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RememberedTable {
    #[serde(flatten)]
    pub table: TableName,
    pub look: TableLook,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedTabs {
    /// The one chosen in the tree. Empty when the engine has only one.
    pub database: String,
    pub current: usize,
    pub tabs: Vec<SavedTab>,
    /// Also after their tabs were closed. The one opened last comes first.
    pub tables: Vec<RememberedTable>,
    pub tree: SavedTree,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Session {
    /// The connection that was open at the end. None when it was the list of connections.
    pub open_connection: Option<String>,
    /// By the id of the connection.
    tabs: BTreeMap<String, SavedTabs>,
}

impl Session {
    pub fn remember(&mut self, connection_id: &str, tabs: SavedTabs) {
        self.tabs.insert(connection_id.to_owned(), tabs);
    }

    pub fn tabs_of(&self, connection_id: &str) -> Option<&SavedTabs> {
        self.tabs.get(connection_id)
    }

    pub fn forget(&mut self, connection_id: &str) {
        self.tabs.remove(connection_id);
    }
}

#[derive(Clone)]
pub struct SessionFile {
    file: PathBuf,
}

impl SessionFile {
    pub fn in_data_folder(data_folder: &Path) -> Self {
        Self { file: data_folder.join("session.json") }
    }

    pub fn load(&self) -> Result<Session> {
        let content = files::read(&self.file)?;
        content.map_or_else(
            || Ok(Session::default()),
            |content| serde_json::from_str(&content).context(said!("The last session could not be read")),
        )
    }

    pub fn save(&self, session: &Session) -> Result<()> {
        files::write(&self.file, &serde_json::to_string(session)?)
    }
}

#[cfg(test)]
mod tests {
    use std::{env, fs};

    use super::*;
    use crate::filter::Operator;

    #[test]
    fn brings_back_what_was_saved() {
        let folder = env::temp_dir().join(format!("swale-session-{}", std::process::id()));
        let file = SessionFile::in_data_folder(&folder);
        assert_eq!(file.load().unwrap(), Session::default());
        let tabs = vec![
            SavedTab::Query {
                database: "shop".into(),
                text: "select 'ğ'\n".into(),
                saved_as: Some("Reports/a".into()),
                is_claudes: true,
            },
            SavedTab::Table {
                table: TableName { database: "crm".into(), schema: "public".into(), name: "orders".into() },
                look: TableLook {
                    filter: "total > 10".into(),
                    conditions: vec![Condition {
                        column: "id".into(),
                        operator: Operator::More,
                        value: "7".into(),
                    }],
                    sort: Some(SavedSort { column: "id".into(), descending: true }),
                    column_widths: BTreeMap::from([("note".into(), 212.5)]),
                    ..TableLook::default()
                },
            },
        ];
        let mut session = Session { open_connection: Some("a1".into()), ..Session::default() };
        session
            .remember("a1", SavedTabs { database: "shop".into(), current: 1, tabs, ..SavedTabs::default() });
        assert_eq!(session.tabs_of("a1").unwrap().tabs.len(), 2);
        file.save(&session).unwrap();
        assert_eq!(file.load().unwrap(), session);
        fs::write(&file.file, "{ half").unwrap();
        assert!(file.load().is_err());
        fs::remove_dir_all(folder).unwrap();
    }
}
