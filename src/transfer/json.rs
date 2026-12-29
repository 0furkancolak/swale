//! Reads the objects of a JSON array, or of a file with one object per line, one at a time.

use std::{
    fmt,
    io::{BufRead, Read},
    ops::ControlFlow,
};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::de::{DeserializeSeed, Deserializer as _, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

/// The fields of one object in the order of the file. Numbers keep every digit, and objects and arrays inside
/// stay JSON.
pub type Object = Vec<(String, Option<String>)>;

/// Calls `each` with the number of the object, counted from 1, until the file ends or it breaks.
pub fn read_objects(
    mut input: impl BufRead,
    mut each: impl FnMut(u64, Object) -> Result<ControlFlow<()>>,
) -> Result<()> {
    let is_array = skip_to_content(&mut input)? == Some(b'[');
    if !is_array {
        return read_lines(input, each);
    }
    let mut stopped = None;
    let mut deserializer = serde_json::Deserializer::from_reader(input);
    let visitor = Elements { each: &mut each, stopped: &mut stopped };
    let read = deserializer.deserialize_seq(visitor);
    match stopped {
        Some(outcome) => outcome,
        None => {
            read.map_err(|error| anyhow!(said!("This is not an array of JSON objects: %{error}", error)))?;
            deserializer.end().context(said!("There is more text after the end of the array"))
        }
    }
}

fn read_lines(input: impl Read, mut each: impl FnMut(u64, Object) -> Result<ControlFlow<()>>) -> Result<()> {
    let objects = serde_json::Deserializer::from_reader(input).into_iter::<Fields>();
    for (number, object) in (1..).zip(objects) {
        let Fields(object) = object
            .map_err(|error| anyhow!(said!("Object %{number} is not valid: %{error}", number, error)))?;
        if each(number, object)?.is_break() {
            break;
        }
    }
    Ok(())
}

/// Skips a byte order mark and white space, and returns the first byte after them without reading it.
fn skip_to_content(input: &mut impl BufRead) -> Result<Option<u8>> {
    const BYTE_ORDER_MARK: &[u8] = b"\xef\xbb\xbf";
    if input.fill_buf()?.starts_with(BYTE_ORDER_MARK) {
        input.consume(BYTE_ORDER_MARK.len());
    }
    loop {
        match input.fill_buf()?.first().copied() {
            Some(byte) if byte.is_ascii_whitespace() => input.consume(1),
            first => return Ok(first),
        }
    }
}

struct Elements<'a, Each> {
    each: &'a mut Each,
    /// Set when the caller ended it. Leaving a sequence early is an error for the parser, but not for us.
    stopped: &'a mut Option<Result<()>>,
}

impl<'de, Each> Visitor<'de> for Elements<'_, Each>
where
    Each: FnMut(u64, Object) -> Result<ControlFlow<()>>,
{
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("an array of objects")
    }

    fn visit_seq<Sequence: SeqAccess<'de>>(self, mut elements: Sequence) -> Result<(), Sequence::Error> {
        let mut number = 0;
        while let Some(Fields(object)) = elements.next_element()? {
            number += 1;
            match (self.each)(number, object) {
                Ok(ControlFlow::Continue(())) => {}
                Ok(ControlFlow::Break(())) => {
                    *self.stopped = Some(Ok(()));
                    return Ok(());
                }
                Err(error) => {
                    *self.stopped = Some(Err(error));
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

struct Fields(Object);

impl<'de> serde::Deserialize<'de> for Fields {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(FieldsVisitor)
    }
}

struct FieldsVisitor;

impl<'de> Visitor<'de> for FieldsVisitor {
    type Value = Fields;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("an object")
    }

    fn visit_map<Map: MapAccess<'de>>(self, mut map: Map) -> Result<Fields, Map::Error> {
        let mut fields = Object::new();
        while let Some(name) = map.next_key::<String>()? {
            if fields.iter().any(|(earlier, _)| *earlier == name) {
                return Err(serde::de::Error::custom(tr!("the field %{name} is there twice", name)));
            }
            let value = map.next_value_seed(Text)?;
            fields.push((name, value));
        }
        Ok(Fields(fields))
    }
}

/// A value as the text a database reads: strings without quotes, everything else as it was written.
struct Text;

impl<'de> DeserializeSeed<'de> for Text {
    type Value = Option<String>;

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        let raw = <Box<RawValue> as serde::Deserialize>::deserialize(deserializer)?;
        let raw = raw.get();
        if raw == "null" {
            return Ok(None);
        }
        if raw.starts_with('"') {
            return serde_json::from_str(raw).map(Some).map_err(serde::de::Error::custom);
        }
        Ok(Some(raw.to_owned()))
    }
}

/// Puts the fields into the order of the columns. A field without a column is an error, so nothing gets lost.
pub fn arrange(object: Object, columns: &[String]) -> Result<Vec<Option<String>>> {
    let mut values = vec![None; columns.len()];
    for (name, value) in object {
        let Some(index) = columns.iter().position(|column| *column == name) else {
            bail!(said!("The field %{name} was not in the first records, so it has no column", name));
        };
        values[index] = value;
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Vec<Object>> {
        let mut objects = Vec::new();
        read_objects(text.as_bytes(), |_, object| {
            objects.push(object);
            Ok(ControlFlow::Continue(()))
        })?;
        Ok(objects)
    }

    #[test]
    fn arrays_and_lines_give_the_same_objects_with_every_digit() {
        let expected = vec![
            vec![
                ("id".to_owned(), Some("12345678901234567890.10".to_owned())),
                ("a".to_owned(), None),
                ("t".to_owned(), Some("x\"y".to_owned())),
            ],
            vec![("id".to_owned(), Some("{\"b\": [1]}".to_owned()))],
        ];
        let first = r#"{"id": 12345678901234567890.10, "a": null, "t": "x\"y"}"#;
        let second = r#"{"id": {"b": [1]}}"#;
        assert_eq!(read(&format!("\u{feff} [{first}, {second}]")).unwrap(), expected);
        assert_eq!(read(&format!("{first}\n{second}\n")).unwrap(), expected);
    }

    #[test]
    fn stops_early_and_passes_errors_on() {
        let mut seen = 0;
        read_objects("[{}, {}, broken".as_bytes(), |number, _| {
            seen = number;
            Ok(if number == 2 { ControlFlow::Break(()) } else { ControlFlow::Continue(()) })
        })
        .unwrap();
        assert_eq!(seen, 2);
        let error = read_objects("[{}]".as_bytes(), |_, _| bail!("no room")).unwrap_err();
        assert_eq!(error.to_string(), "no room");
        assert!(read("[{}, 5]").is_err());
        assert!(read(r#"{"a": 1, "a": 2}"#).is_err());
    }
}
