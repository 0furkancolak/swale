//! What one key holds, a page at a time and each type in its own columns.

use anyhow::{Context as _, Result, bail};
use redis::{Value, cmd};

use super::{Redis, pairs, readable, scanned_items, texts};
use crate::{
    db::{Column, QueryResult, Row},
    settings::page_rows,
};

/// A longer text is only shown up to here. The editor reads all of it.
const MAX_TEXT_BYTES: usize = 256 * 1024;

pub enum KeyContent {
    Text { text: String, is_cut: bool },
    Items(Items),
}

pub struct Items {
    pub page: QueryResult,
    /// How many the key holds in all.
    pub total: u64,
    /// Where the next page starts. None on the last one.
    pub next: Option<String>,
}

impl Redis {
    /// `start` is the `next` of the page before. None for the first page.
    ///
    /// shortcut: a small hash or set comes whole and one item can be large, because the server has no way to cut
    /// them. Upgrade when opening a key with huge items takes too much memory.
    pub async fn key_content(&self, key: &str, kind: &str, start: Option<&str>) -> Result<KeyContent> {
        let content = async {
            Ok(match kind {
                "string" => self.text_of(key).await?,
                "hash" | "set" => KeyContent::Items(self.scanned_page(key, kind, start).await?),
                "list" | "zset" => KeyContent::Items(self.counted_page(key, kind, start).await?),
                "stream" => KeyContent::Items(self.stream_page(key, start).await?),
                "none" => bail!(said!("This key is gone, or its name is not plain text")),
                other => bail!(said!(
                    "Swale cannot show a key of the type %{other}. Use its commands in a query",
                    other
                )),
            })
        };
        self.until_cancelled(content).await
    }

    async fn text_of(&self, key: &str) -> Result<KeyContent> {
        let length: usize = self.ask(cmd("STRLEN").arg(key)).await?;
        let mut bytes: Vec<u8> = self.ask(cmd("GETRANGE").arg(key).arg(0).arg(MAX_TEXT_BYTES - 1)).await?;
        let is_cut = length > bytes.len();
        // The cut can fall inside a character, whose first bytes would then look like broken text.
        if is_cut
            && let Err(error) = str::from_utf8(&bytes)
            && error.error_len().is_none()
        {
            bytes.truncate(error.valid_up_to());
        }
        Ok(KeyContent::Text { text: readable(&bytes), is_cut })
    }

    /// The server gives these in no order, and may repeat one while the key grows.
    async fn scanned_page(&self, key: &str, kind: &str, start: Option<&str>) -> Result<Items> {
        let (scan, count) = if kind == "hash" { ("HSCAN", "HLEN") } else { ("SSCAN", "SCARD") };
        let total: u64 = self.ask(cmd(count).arg(key)).await?;
        let mut cursor = start.unwrap_or("0").to_owned();
        let mut found = Vec::new();
        // One step can return nothing although more follows.
        while found.is_empty() {
            let mut command = cmd(scan);
            command.arg(key).arg(&cursor).arg("COUNT").arg(page_rows());
            let answer: Value = self.ask(&command).await?;
            cursor = cursor_of(&answer)?;
            found =
                scanned_items(answer).context(said!("The server answered in a way Swale does not know"))?;
            if cursor == "0" {
                break;
            }
        }
        let found = texts(&found);
        let page = if kind == "hash" {
            let rows = found.as_chunks().0.iter().map(|[name, value]| row([name, value])).collect();
            QueryResult { columns: vec![column("field"), column("value")], rows, is_cut: false }
        } else {
            let rows = found.iter().map(|member| row([member])).collect();
            QueryResult { columns: vec![column("member")], rows, is_cut: false }
        };
        Ok(Items { page, total, next: (cursor != "0").then_some(cursor) })
    }

    /// A list by its index, and a sorted set with the highest score first.
    async fn counted_page(&self, key: &str, kind: &str, start: Option<&str>) -> Result<Items> {
        let is_list = kind == "list";
        let total: u64 = self.ask(cmd(if is_list { "LLEN" } else { "ZCARD" }).arg(key)).await?;
        let first: usize = start.unwrap_or("0").parse()?;
        let last = first + page_rows() - 1;
        let mut command = cmd(if is_list { "LRANGE" } else { "ZREVRANGE" });
        command.arg(key).arg(first).arg(last);
        if !is_list {
            command.arg("WITHSCORES");
        }
        let found: Vec<Value> = self.ask(&command).await?;
        let found = texts(&found);
        let page = if is_list {
            let rows =
                found.iter().enumerate().map(|(place, item)| row([&(first + place).to_string(), item]));
            QueryResult {
                columns: vec![number("index"), column("value")],
                rows: rows.collect(),
                is_cut: false,
            }
        } else {
            let rows = found.as_chunks().0.iter().map(|[member, score]| row([score, member])).collect();
            QueryResult { columns: vec![number("score"), column("member")], rows, is_cut: false }
        };
        let next = first + page.rows.len();
        let has_more = !page.rows.is_empty() && (next as u64) < total;
        Ok(Items { page, total, next: has_more.then(|| next.to_string()) })
    }

    /// The newest entry first, as people look for what just happened.
    async fn stream_page(&self, key: &str, start: Option<&str>) -> Result<Items> {
        let total: u64 = self.ask(cmd("XLEN").arg(key)).await?;
        let newest = start.map_or("+".to_owned(), |id| format!("({id}"));
        let mut command = cmd("XREVRANGE");
        command.arg(key).arg(newest).arg("-").arg("COUNT").arg(page_rows());
        let entries: Vec<(String, Vec<Value>)> = self.ask(&command).await?;
        let has_more = entries.len() == page_rows();
        let next = entries.last().filter(|_| has_more).map(|(id, _)| id.clone());
        let rows = entries.iter().map(|(id, fields)| row([id, &pairs(fields).join(", ")])).collect();
        let page = QueryResult { columns: vec![column("entry"), column("fields")], rows, is_cut: false };
        Ok(Items { page, total, next })
    }
}

fn cursor_of(answer: &Value) -> Result<String> {
    let Value::Array(parts) = answer else { bail!(said!("The server sent no place to go on from")) };
    let cursor = parts.first().and_then(super::read::<String>);
    cursor.context(said!("The server sent no place to go on from"))
}

fn row<const COUNT: usize>(cells: [&String; COUNT]) -> Row {
    cells.into_iter().map(|cell| Some(cell.clone())).collect()
}

fn column(name: &str) -> Column {
    Column { name: name.into(), data_type: String::new(), is_numeric: false }
}

fn number(name: &str) -> Column {
    Column { is_numeric: true, ..column(name) }
}
