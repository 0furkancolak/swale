//! A design as cards and lines, in units that are pixels at full size. The window and the picture file draw the
//! same one.

use std::collections::{HashMap, HashSet};

use super::{
    layout::{Point, Size, arrange},
    model::{Column, Design, IndexValue, Name, Relation, RelationKind, Table},
    store::Places,
};

pub const HEADER_HEIGHT: f32 = 34.;
pub const ROW_HEIGHT: f32 = 24.;
/// Between the edge of a card and its text.
pub const PADDING: f32 = 12.;
const CARD_WIDTHS: std::ops::RangeInclusive<f32> = 180.0..=340.;
/// An average letter at the size of a row.
pub const LETTER_WIDTH: f32 = 7.;
/// How far a line runs straight out of a card. The sign for "many" is drawn there.
pub const STUB: f32 = 22.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mark {
    #[default]
    None,
    Added,
    Changed,
    Removed,
}

#[derive(Clone, Debug)]
pub struct Card {
    pub name: Name,
    pub title: String,
    /// Such as "#3498DB".
    pub color: Option<String>,
    pub rows: Vec<CardRow>,
    pub at: Point,
    pub size: Size,
    pub mark: Mark,
}

#[derive(Clone, Debug)]
pub struct CardRow {
    pub name: String,
    pub data_type: String,
    pub is_key: bool,
    pub mark: Mark,
}

#[derive(Clone, Debug)]
pub struct Line {
    pub from: Socket,
    pub to: Socket,
    pub is_many_from: bool,
    pub is_many_to: bool,
    pub is_dashed: bool,
    pub color: Option<String>,
    pub mark: Mark,
}

/// Where a line meets a card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Socket {
    pub card: usize,
    pub row: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Drawing {
    pub cards: Vec<Card>,
    pub lines: Vec<Line>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub at: Point,
    pub size: Size,
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.at.x + self.size.width
    }

    pub fn bottom(&self) -> f32 {
        self.at.y + self.size.height
    }

    pub fn contains(&self, point: Point) -> bool {
        (self.at.x..=self.right()).contains(&point.x) && (self.at.y..=self.bottom()).contains(&point.y)
    }

    pub fn touches(&self, other: &Self) -> bool {
        self.at.x <= other.right()
            && other.at.x <= self.right()
            && self.at.y <= other.bottom()
            && other.at.y <= self.bottom()
    }

    fn around(rects: impl Iterator<Item = Self>) -> Option<Self> {
        rects.reduce(|a, b| {
            let at = Point { x: a.at.x.min(b.at.x), y: a.at.y.min(b.at.y) };
            let size =
                Size { width: a.right().max(b.right()) - at.x, height: a.bottom().max(b.bottom()) - at.y };
            Self { at, size }
        })
    }
}

impl Drawing {
    /// Tables without a saved place go where they fit.
    pub fn of_design(design: &Design, places: &Places) -> Self {
        let cards = design.tables.iter().map(|table| card(table, design)).collect();
        Self::placed(cards, &design.relations, &[], places)
    }

    /// The new design with what it adds, changes and removes marked.
    pub fn of_difference(old: &Design, new: &Design, places: &Places) -> Self {
        let mut cards: Vec<_> = new
            .tables
            .iter()
            .map(|table| {
                let mut card = card(table, new);
                match old.table(&table.name) {
                    None => card.mark = Mark::Added,
                    Some(before) => mark_rows(&mut card, before, old, table),
                }
                card
            })
            .collect();
        let is_gone = |table: &&Table| new.table(&table.name).is_none();
        cards.extend(old.tables.iter().filter(is_gone).map(|table| {
            let mut card = card(table, old);
            card.mark = Mark::Removed;
            card
        }));
        let is_in = |design: &Design, relation: &Relation| {
            let ends = |one: &Relation| (one.from.clone(), one.to.clone(), one.kind);
            design.relations.iter().any(|one| ends(one) == ends(relation))
        };
        let removed = old.relations.iter().filter(|relation| !is_in(new, relation)).cloned();
        let added = new.relations.iter().filter(|relation| !is_in(old, relation)).cloned();
        let marked: Vec<_> = removed
            .map(|relation| (relation, Mark::Removed))
            .chain(added.map(|relation| (relation, Mark::Added)))
            .collect();
        let kept: Vec<_> = new.relations.iter().filter(|relation| is_in(old, relation)).cloned().collect();
        Self::placed(cards, &kept, &marked, places)
    }

    fn placed(
        mut cards: Vec<Card>,
        plain: &[Relation],
        marked: &[(Relation, Mark)],
        places: &Places,
    ) -> Self {
        let positions: HashMap<_, _> =
            cards.iter().enumerate().map(|(position, card)| (card.name.clone(), position)).collect();
        let all = plain.iter().map(|relation| (relation, Mark::None));
        let all = all.chain(marked.iter().map(|(relation, mark)| (relation, *mark)));
        let lines: Vec<_> =
            all.filter_map(|(relation, mark)| line(relation, mark, &cards, &positions)).collect();

        let mut is_new = Vec::new();
        for card in &mut cards {
            match places.get(&card.name.to_string()) {
                Some(place) => card.at = (*place).into(),
                None => is_new.push(card.name.clone()),
            }
        }
        let mut drawing = Self { cards, lines };
        if is_new.len() == drawing.cards.len() {
            drawing.arrange();
        } else {
            let is_new: HashSet<_> = is_new.into_iter().collect();
            drawing.place_beside(&is_new);
        }
        drawing
    }

    /// Finds a new place for every card.
    pub fn arrange(&mut self) {
        let sizes: Vec<_> = self.cards.iter().map(|card| card.size).collect();
        let links: Vec<_> = self.lines.iter().map(|line| (line.from.card, line.to.card)).collect();
        for (card, place) in self.cards.iter_mut().zip(arrange(&sizes, &links)) {
            card.at = place;
        }
    }

    /// Puts new cards where nothing is, and leaves the others where the person put them.
    fn place_beside(&mut self, is_new: &HashSet<Name>) {
        const GAP: f32 = 48.;
        for position in 0..self.cards.len() {
            if !is_new.contains(&self.cards[position].name) {
                continue;
            }
            let is_placed = |card: &Card, other: usize| !is_new.contains(&card.name) || other < position;
            let taken: Vec<Rect> = self
                .cards
                .iter()
                .enumerate()
                .filter(|(other, card)| *other != position && is_placed(card, *other))
                .map(|(_, card)| card.rect())
                .collect();
            let linked = self.lines.iter().find_map(|line| {
                let other = match (line.from.card == position, line.to.card == position) {
                    (true, false) => line.to.card,
                    (false, true) => line.from.card,
                    _ => return None,
                };
                is_placed(&self.cards[other], other).then(|| self.cards[other].rect())
            });
            let everything = Rect::around(taken.iter().copied());
            let mut at = match (linked, everything) {
                (Some(rect), _) => Point { x: rect.right() + 2. * GAP, y: rect.at.y },
                (None, Some(rect)) => Point { x: rect.at.x, y: rect.bottom() + GAP },
                (None, None) => Point::default(),
            };
            let size = self.cards[position].size;
            // Down until it is free.
            while let Some(hit) = taken.iter().find(|rect| rect.touches(&Rect { at, size })) {
                at.y = hit.bottom() + GAP / 2.;
            }
            self.cards[position].at = at;
        }
    }

    pub fn places(&self) -> Places {
        self.cards.iter().map(|card| (card.name.to_string(), card.at.into())).collect()
    }

    /// None without any card.
    pub fn bounds(&self) -> Option<Rect> {
        Rect::around(self.cards.iter().map(Card::rect))
    }

    /// The one drawn last lies on top.
    pub fn card_at(&self, point: Point) -> Option<usize> {
        self.cards.iter().rposition(|card| card.rect().contains(point))
    }

    /// From one card to the other, with only level and upright parts.
    pub fn path(&self, position: usize) -> [Point; 4] {
        let line = &self.lines[position];
        let (from, to) = (self.cards[line.from.card].rect(), self.cards[line.to.card].rect());
        let height = |socket: Socket| {
            self.cards[socket.card].at.y + HEADER_HEIGHT + ROW_HEIGHT * (socket.row as f32 + 0.5)
        };
        let (from_y, to_y) = (height(line.from), height(line.to));
        // Lines beside each other instead of on top of each other.
        let shift = (position % 5) as f32 * 7. - 14.;
        let (from_x, middle, to_x) = if from.right() + 2. * STUB <= to.at.x {
            (from.right(), (from.right() + to.at.x) / 2., to.at.x)
        } else if to.right() + 2. * STUB <= from.at.x {
            (from.at.x, (to.right() + from.at.x) / 2., to.right())
        } else {
            // One above the other: around the right side.
            (from.right(), from.right().max(to.right()) + STUB + 14., to.right())
        };
        let room = ((to_x - from_x).abs() / 2. - STUB).max(0.);
        let middle = if from_x == from.right() && to_x == to.right() {
            middle + shift
        } else {
            middle + shift.clamp(-room, room)
        };
        [
            Point { x: from_x, y: from_y },
            Point { x: middle, y: from_y },
            Point { x: middle, y: to_y },
            Point { x: to_x, y: to_y },
        ]
    }
}

impl Card {
    pub fn rect(&self) -> Rect {
        Rect { at: self.at, size: self.size }
    }

    pub fn row_at(&self, point: Point) -> Option<usize> {
        let below_header = point.y - self.at.y - HEADER_HEIGHT;
        let row = (below_header / ROW_HEIGHT).floor();
        (below_header >= 0. && (row as usize) < self.rows.len()).then_some(row as usize)
    }
}

fn card(table: &Table, design: &Design) -> Card {
    let rows: Vec<_> = table
        .columns
        .iter()
        .map(|column| CardRow {
            name: one_line(&column.name),
            data_type: one_line(&short_type(column, design)),
            is_key: table.primary_key.contains(&column.name),
            mark: Mark::None,
        })
        .collect();
    let mut card = Card {
        name: table.name.clone(),
        title: one_line(&table.name.to_string()),
        color: table.color.clone(),
        rows,
        at: Point::default(),
        size: Size::default(),
        mark: Mark::None,
    };
    card.fit();
    card
}

impl Card {
    fn fit(&mut self) {
        let letters = |text: &str| text.chars().count() as f32 * LETTER_WIDTH;
        let widest = self
            .rows
            .iter()
            .map(|row| letters(&row.name) + letters(&row.data_type) + 2. * PADDING)
            .fold(letters(&self.title) * 1.1, f32::max);
        let width = (widest + 2. * PADDING).clamp(*CARD_WIDTHS.start(), *CARD_WIDTHS.end()).round();
        let height = HEADER_HEIGHT + ROW_HEIGHT * self.rows.len() as f32;
        self.size = Size { width, height };
    }
}

/// `timestamptz` for the long name of the standard. An enum shows its name.
fn short_type(column: &Column, design: &Design) -> String {
    if design.enum_of_type(&column.data_type).is_some() {
        return column.data_type.clone();
    }
    let short = column
        .data_type
        .replace("character varying", "varchar")
        .replace("timestamp without time zone", "timestamp")
        .replace("timestamp with time zone", "timestamptz")
        .replace("time without time zone", "time")
        .replace("double precision", "double");
    if short.starts_with("enum(") { "enum".to_owned() } else { short }
}

/// Text on a card has one line, and a name can hold anything.
fn one_line(text: &str) -> String {
    text.replace(char::is_control, " ")
}

/// Marks what is new and different, and adds what is gone.
fn mark_rows(card: &mut Card, before: &Table, old: &Design, after: &Table) {
    let is_indexed = |table: &Table, column: &str| {
        let uses = |value: &IndexValue| matches!(value, IndexValue::Column(name) if name == column);
        let indexes = table.indexes.iter().filter(|index| index.parts.iter().any(|part| uses(&part.value)));
        indexes.cloned().collect::<Vec<_>>()
    };
    for (row, column) in card.rows.iter_mut().zip(&after.columns) {
        let is_same = |found: &Column| {
            found == column
                && before.primary_key.contains(&column.name) == row.is_key
                && is_indexed(before, &column.name) == is_indexed(after, &column.name)
        };
        row.mark = match before.column(&column.name) {
            None => Mark::Added,
            Some(found) if is_same(found) => Mark::None,
            Some(_) => Mark::Changed,
        };
    }
    for (position, column) in before.columns.iter().enumerate() {
        if after.column(&column.name).is_none() {
            let row = CardRow {
                name: column.name.clone(),
                data_type: short_type(column, old),
                is_key: before.primary_key.contains(&column.name),
                mark: Mark::Removed,
            };
            card.rows.insert(position.min(card.rows.len()), row);
        }
    }
    let has_marked_row = card.rows.iter().any(|row| row.mark != Mark::None);
    let is_same_around =
        before.checks == after.checks && before.note == after.note && before.indexes == after.indexes;
    if has_marked_row || !is_same_around {
        card.mark = Mark::Changed;
    }
    card.fit();
}

fn line(relation: &Relation, mark: Mark, cards: &[Card], positions: &HashMap<Name, usize>) -> Option<Line> {
    let socket = |table: &Name, columns: &[String]| {
        let card = *positions.get(table)?;
        let column = one_line(columns.first()?);
        let row = cards[card].rows.iter().position(|row| row.name == column)?;
        Some(Socket { card, row })
    };
    Some(Line {
        from: socket(&relation.from.table, &relation.from.columns)?,
        to: socket(&relation.to.table, &relation.to.columns)?,
        is_many_from: relation.kind != RelationKind::OneToOne,
        is_many_to: relation.kind == RelationKind::ManyToMany,
        is_dashed: relation.is_inactive,
        color: relation.color.clone(),
        mark,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagram::dbml::read;

    fn design(text: &str) -> Design {
        read(text).unwrap().design
    }

    const OLD: &str = "Table a {\n id int [pk]\n name text\n gone text\n}\nTable b {\n a_id int [ref: > a.id]\n}\nTable c {\n id int\n}";

    #[test]
    fn a_difference_marks_what_changes() {
        let new = "Table a {\n id int [pk]\n name text [unique]\n more text\n}\nTable b {\n a_id int\n}\nTable d {\n id int\n}";
        let drawing = Drawing::of_difference(&design(OLD), &design(new), &Places::new());
        let marks: Vec<_> = drawing.cards.iter().map(|card| (card.title.as_str(), card.mark)).collect();
        assert_eq!(
            marks,
            [("a", Mark::Changed), ("b", Mark::None), ("d", Mark::Added), ("c", Mark::Removed)]
        );
        let rows: Vec<_> = drawing.cards[0].rows.iter().map(|row| (row.name.as_str(), row.mark)).collect();
        let expected =
            [("id", Mark::None), ("name", Mark::Changed), ("gone", Mark::Removed), ("more", Mark::Added)];
        assert_eq!(rows, expected);
        assert_eq!(drawing.lines[0].mark, Mark::Removed);
        let same = Drawing::of_difference(&design(OLD), &design(OLD), &Places::new());
        assert!(same.cards.iter().all(|card| card.mark == Mark::None));
    }

    #[test]
    fn a_new_table_leaves_the_others_where_they_are() {
        let mut drawing = Drawing::of_design(&design(OLD), &Places::new());
        drawing.cards[0].at = Point { x: 1000., y: 500. };
        let more = format!("{OLD}\nTable d {{\n id int [ref: > a.id]\n}}\nTable e {{\n id int\n}}");
        let again = Drawing::of_design(&design(&more), &drawing.places());
        assert_eq!(again.cards[0].at, Point { x: 1000., y: 500. });
        for (position, card) in again.cards.iter().enumerate() {
            let is_free = |other: &Card| !card.rect().touches(&other.rect());
            assert!(again.cards[..position].iter().all(is_free), "{} lies on another", card.title);
        }
        // The line starts and ends at the edges of its cards.
        let path = again.path(0);
        let line = &again.lines[0];
        let edges = |card: usize| [again.cards[card].rect().at.x, again.cards[card].rect().right()];
        assert!(edges(line.from.card).contains(&path[0].x) && edges(line.to.card).contains(&path[3].x));
        assert_eq!(again.card_at(Point { x: 1010., y: 510. }), Some(0));
        assert_eq!(again.cards[0].row_at(Point { x: 1010., y: 500. + HEADER_HEIGHT + 30. }), Some(1));
        assert_eq!(again.cards[0].row_at(Point { x: 1010., y: 505. }), None);
    }
}
