//! The kit's default icons, the few others Swale draws, the Swale mark and the logos of the databases.

use std::borrow::Cow;

use gpui_kit::{
    AssetSource, Result, SharedString,
    assets::{Assets, icon_assets},
};

pub const MARK: &str = "swale/mark.svg";

/// For everything that goes to Claude.
pub const ASK: &str = "swale/ask.svg";

icon_assets!(
    ExtraIcons,
    [
        Activity,
        ArrowLeftRight,
        Boxes,
        ChartLine,
        ChevronsLeftRight,
        ChevronsRightLeft,
        Clock,
        Columns3,
        Database,
        Download,
        HeartPulse,
        Key,
        LayoutGrid,
        Link,
        ListFilter,
        ListOrdered,
        Lock,
        Pencil,
        Pin,
        Play,
        Plug,
        RotateCcwClock,
        Shapes,
        SquareFunction,
        Table2,
        Terminal,
        Trash,
        X,
        Workflow
    ]
);

const ENGINE_LOGOS: &[(&str, &[u8])] = &[
    ("cassandra", include_bytes!("../brand/engines/cassandra.svg")),
    ("clickhouse", include_bytes!("../brand/engines/clickhouse.svg")),
    ("cockroachdb", include_bytes!("../brand/engines/cockroachdb.svg")),
    ("duckdb", include_bytes!("../brand/engines/duckdb.svg")),
    ("elasticsearch", include_bytes!("../brand/engines/elasticsearch.svg")),
    ("mariadb", include_bytes!("../brand/engines/mariadb.svg")),
    ("milvus", include_bytes!("../brand/engines/milvus.svg")),
    ("mongodb", include_bytes!("../brand/engines/mongodb.svg")),
    ("mysql", include_bytes!("../brand/engines/mysql.svg")),
    ("neon", include_bytes!("../brand/engines/neon.svg")),
    ("opensearch", include_bytes!("../brand/engines/opensearch.svg")),
    ("planetscale", include_bytes!("../brand/engines/planetscale.svg")),
    ("postgresql", include_bytes!("../brand/engines/postgresql.svg")),
    ("qdrant", include_bytes!("../brand/engines/qdrant.svg")),
    ("redis", include_bytes!("../brand/engines/redis.svg")),
    ("scylladb", include_bytes!("../brand/engines/scylladb.svg")),
    ("sqlite", include_bytes!("../brand/engines/sqlite.svg")),
    ("supabase", include_bytes!("../brand/engines/supabase.svg")),
    ("tidb", include_bytes!("../brand/engines/tidb.svg")),
    ("timescale", include_bytes!("../brand/engines/timescale.svg")),
];

pub struct SwaleAssets;

/// The asset path of a database's logo, such as "postgresql". None when Swale has no logo for it.
pub fn engine_logo(name: &str) -> Option<SharedString> {
    ENGINE_LOGOS.iter().any(|(known, _)| *known == name).then(|| format!("engines/{name}.svg").into())
}

impl AssetSource for SwaleAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let own: Option<&'static [u8]> = match path {
            MARK => Some(include_bytes!("../brand/logo/mark.svg")),
            ASK => Some(include_bytes!("../brand/ask.svg")),
            _ => None,
        };
        if let Some(svg) = own {
            return Ok(Some(Cow::Borrowed(svg)));
        }
        if let Some(name) = path.strip_prefix("engines/").and_then(|file| file.strip_suffix(".svg")) {
            let logo = ENGINE_LOGOS.iter().find(|(known, _)| *known == name);
            return Ok(logo.map(|(_, svg)| Cow::Borrowed(*svg)));
        }
        match ExtraIcons.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Assets.list(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_logo_path_loads_and_an_unknown_database_has_none() {
        let path = engine_logo("postgresql").unwrap();
        assert!(SwaleAssets.load(&path).unwrap().is_some());
        assert_eq!(engine_logo("unknown"), None);
    }

    /// A missing icon draws nothing and says nothing: the cross on the tabs was missing for a day.
    #[test]
    fn every_icon_in_the_code_is_in_the_app() {
        let mut folders = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut names = std::collections::BTreeSet::new();
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    let Ok(code) = std::fs::read_to_string(&path) else { continue };
                    for rest in code.split("IconName::").skip(1) {
                        let end = rest.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(rest.len());
                        names.insert(rest[..end].to_owned());
                    }
                }
            }
        }
        names.retain(|name| name.starts_with(|c: char| c.is_ascii_uppercase()));
        assert!(names.contains("X"));
        for name in names {
            let mut file = String::new();
            for c in name.chars() {
                if !file.is_empty() && (c.is_ascii_uppercase() || c.is_ascii_digit()) {
                    file.push('-');
                }
                file.push(c.to_ascii_lowercase());
            }
            let icon = SwaleAssets.load(&format!("icons/{file}.svg"));
            assert!(matches!(icon, Ok(Some(_))), "add {name} to ExtraIcons");
        }
    }
}
