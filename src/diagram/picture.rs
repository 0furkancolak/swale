//! A drawing as an SVG file.

use std::fmt::Write as _;

use super::{
    drawing::{Card, Drawing, HEADER_HEIGHT, LETTER_WIDTH, Mark, PADDING, ROW_HEIGHT, Rect},
    layout::{Point, Size},
};

/// Around everything.
const MARGIN: f32 = 32.;
const FONT: &str = "-apple-system, 'Helvetica Neue', Arial, sans-serif";

/// The colours of the window, without which a picture says less.
pub struct Colors {
    background: &'static str,
    card: &'static str,
    header: &'static str,
    border: &'static str,
    text: &'static str,
    muted: &'static str,
    line: &'static str,
}

pub const DARK: Colors = Colors {
    background: "#121212",
    card: "#181818",
    header: "#222222",
    border: "#333333",
    text: "#F2F2F2",
    muted: "#9A9A9A",
    line: "#6A6A6A",
};
pub const LIGHT: Colors = Colors {
    background: "#FFFFFF",
    card: "#FBFBFB",
    header: "#EAEAEA",
    border: "#CACACA",
    text: "#1A1A1A",
    muted: "#616161",
    line: "#8C8C8C",
};

/// The part of the drawing that a picture shows. None without any card.
pub fn frame(drawing: &Drawing) -> Option<Rect> {
    let bounds = drawing.bounds()?;
    // Lines run around the right side of cards that stand above each other.
    let paths = (0..drawing.lines.len()).flat_map(|line| drawing.path(line));
    let right = paths.map(|point| point.x).fold(bounds.right(), f32::max);
    let at = Point { x: bounds.at.x - MARGIN, y: bounds.at.y - MARGIN };
    let size = Size { width: right - at.x + MARGIN, height: bounds.size.height + 2. * MARGIN };
    Some(Rect { at, size })
}

pub fn svg(drawing: &Drawing, colors: &Colors) -> String {
    let Some(frame) = frame(drawing) else {
        return r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>"#.to_owned();
    };
    let Point { x: left, y: top } = frame.at;
    let Size { width, height } = frame.size;
    let Colors { background, line: line_color, .. } = colors;
    let mut text = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width:.0}\" height=\"{height:.0}\" \
         viewBox=\"{left:.1} {top:.1} {width:.1} {height:.1}\" font-family=\"{FONT}\" font-size=\"12.5\">\n\
         <rect x=\"{left:.1}\" y=\"{top:.1}\" width=\"{width:.1}\" height=\"{height:.1}\" fill=\"{background}\"/>\n"
    );
    for (position, line) in drawing.lines.iter().enumerate() {
        let path = drawing.path(position);
        let color = line.color.as_deref().filter(|color| is_color(color)).unwrap_or(line_color);
        let dash = if line.is_dashed { " stroke-dasharray=\"5 4\"" } else { "" };
        _ = write!(text, "<g fill=\"none\" stroke=\"{color}\" stroke-width=\"1.3\"><path{dash} d=\"M");
        for (position, point) in path.iter().enumerate() {
            _ = write!(text, "{}{:.1} {:.1}", if position == 0 { "" } else { " L" }, point.x, point.y);
        }
        text.push_str("\"/>");
        push_end(&mut text, path[0], path[1], line.is_many_from);
        push_end(&mut text, path[3], path[2], line.is_many_to);
        text.push_str("</g>\n");
    }
    for card in &drawing.cards {
        push_card(&mut text, card, colors);
    }
    text.push_str("</svg>\n");
    text
}

/// The points of the sign where a line meets a card: three toes for many, a bar for one.
pub fn end_strokes(at: Point, towards: Point, is_many: bool) -> Vec<[Point; 2]> {
    let direction = if towards.x >= at.x { 1. } else { -1. };
    let point = |x: f32, y: f32| Point { x: at.x + x * direction, y: at.y + y };
    if is_many {
        vec![[point(11., 0.), point(0., -6.)], [point(11., 0.), point(0., 6.)]]
    } else {
        vec![[point(8., -5.), point(8., 5.)]]
    }
}

fn push_end(text: &mut String, at: Point, towards: Point, is_many: bool) {
    for [from, to] in end_strokes(at, towards, is_many) {
        _ = write!(text, "<path d=\"M{:.1} {:.1} L{:.1} {:.1}\"/>", from.x, from.y, to.x, to.y);
    }
}

fn push_card(output: &mut String, card: &Card, colors: &Colors) {
    let Colors { card: fill, header, border, text, muted, .. } = colors;
    let (x, y, width, height) = (card.at.x, card.at.y, card.size.width, card.size.height);
    let title_room = ((width - 2. * PADDING) / (LETTER_WIDTH * 1.1)) as usize;
    let bottom = y + HEADER_HEIGHT;
    _ = write!(
        output,
        "<g><rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{width:.1}\" height=\"{height:.1}\" fill=\"{fill}\" \
         stroke=\"{border}\"/>\
         <rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{width:.1}\" height=\"{HEADER_HEIGHT:.1}\" fill=\"{header}\"/>\
         <text x=\"{:.1}\" y=\"{:.1}\" font-weight=\"600\" font-size=\"13\" fill=\"{text}\">{}</text>",
        x + PADDING,
        y + HEADER_HEIGHT / 2. + 4.5,
        escaped(&shortened(&card.title, title_room))
    );
    if let Some(color) = card.color.as_deref().filter(|color| is_color(color)) {
        let line = bottom - 2.;
        _ = write!(
            output,
            "<rect x=\"{x:.1}\" y=\"{line:.1}\" width=\"{width:.1}\" height=\"2\" fill=\"{color}\"/>"
        );
    }
    for (position, row) in card.rows.iter().enumerate() {
        let line = bottom + ROW_HEIGHT * (position as f32 + 0.5) + 4.5;
        let type_room = row.data_type.chars().count().min(24);
        let name_room = ((width - 3. * PADDING) / LETTER_WIDTH) as usize;
        let name_room = name_room.saturating_sub(type_room);
        let weight = if row.is_key { " font-weight=\"600\"" } else { "" };
        let strike = if row.mark == Mark::Removed { " text-decoration=\"line-through\"" } else { "" };
        _ = write!(
            output,
            "<text x=\"{:.1}\" y=\"{line:.1}\" fill=\"{text}\"{weight}{strike}>{}</text>\
             <text x=\"{:.1}\" y=\"{line:.1}\" fill=\"{muted}\" text-anchor=\"end\">{}</text>",
            x + PADDING,
            escaped(&shortened(&row.name, name_room)),
            x + width - PADDING,
            escaped(&shortened(&row.data_type, type_room)),
        );
    }
    output.push_str("</g>\n");
}

fn shortened(text: &str, room: usize) -> String {
    if text.chars().count() <= room {
        return text.to_owned();
    }
    text.chars().take(room.saturating_sub(1)).chain(['…']).collect()
}

/// Names come from a database, so they are text here and nothing else.
fn escaped(text: &str) -> String {
    let mut escaped = String::new();
    for next in text.chars() {
        match next {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            _ if next.is_control() => escaped.push(' '),
            _ => escaped.push(next),
        }
    }
    escaped
}

/// `#rgb` or `#rrggbb`, and nothing that could end the attribute.
pub fn is_color(text: &str) -> bool {
    text.strip_prefix('#').is_some_and(|digits| {
        matches!(digits.len(), 3 | 6) && digits.chars().all(|digit| digit.is_ascii_hexdigit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagram::{dbml::read, store::Places};

    #[test]
    fn hostile_names_stay_text() {
        let text =
            "Table \"<script>alert('&')</script>\" [headercolor: 'red\" onload=\"x'] {\n id int [pk]\n}
            Table b {\n a int [ref: > \"<script>alert('&')</script>\".id]\n}";
        let design = read(text).unwrap().design;
        let picture = svg(&Drawing::of_design(&design, &Places::new()), &DARK);
        assert!(!picture.contains("<script") && !picture.contains("onload"));
        assert!(picture.contains("&lt;script&gt;alert('&amp;')"));
        assert_eq!(picture.matches("<g fill=\"none\"").count(), 1);
        assert!(svg(&Drawing::default(), &LIGHT).starts_with("<svg"));
    }
}
