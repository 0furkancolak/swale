//! Finds a place for every table: connected ones side by side, the others below. Cards never overlap.

use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

/// Room for the lines and their ends.
const GAP_X: f32 = 96.;
const GAP_Y: f32 = 32.;
/// Windows are wider than high.
const WIDTH_PER_HEIGHT: f32 = 1.6;

/// Tables that are connected, placed on their own from 0, 0.
struct Island {
    places: Vec<(usize, Point)>,
    size: Size,
}

/// One place per size. `links` are pairs of positions in `sizes`.
pub fn arrange(sizes: &[Size], links: &[(usize, usize)]) -> Vec<Point> {
    let mut neighbours = vec![Vec::new(); sizes.len()];
    for &(from, to) in links {
        if from != to {
            neighbours[from].push(to);
            neighbours[to].push(from);
        }
    }
    let mut islands = Vec::new();
    let mut is_placed = vec![false; sizes.len()];
    let mut by_links: Vec<_> = (0..sizes.len()).collect();
    by_links.sort_by_key(|&table| std::cmp::Reverse(neighbours[table].len()));
    for start in by_links {
        if !is_placed[start] {
            let layers = layers_from(start, &neighbours, &mut is_placed);
            islands.push(place_island(layers, sizes, &neighbours));
        }
    }
    islands.sort_by(|a, b| b.size.height.total_cmp(&a.size.height));
    place_islands(&islands, sizes.len())
}

/// The table itself, then what it is linked to, then what those are linked to.
fn layers_from(start: usize, neighbours: &[Vec<usize>], is_placed: &mut [bool]) -> Vec<Vec<usize>> {
    let mut layers: Vec<Vec<usize>> = Vec::new();
    let mut waiting = VecDeque::from([(start, 0)]);
    is_placed[start] = true;
    while let Some((table, depth)) = waiting.pop_front() {
        if layers.len() == depth {
            layers.push(Vec::new());
        }
        layers[depth].push(table);
        for &next in &neighbours[table] {
            if !is_placed[next] {
                is_placed[next] = true;
                waiting.push_back((next, depth + 1));
            }
        }
    }
    layers
}

fn place_island(layers: Vec<Vec<usize>>, sizes: &[Size], neighbours: &[Vec<usize>]) -> Island {
    let area: f32 = layers.iter().flatten().map(|&table| footprint(sizes[table])).sum();
    let tallest = layers.iter().flatten().map(|&table| sizes[table].height).fold(0., f32::max);
    let column_height = (area / WIDTH_PER_HEIGHT).sqrt().max(tallest);

    let mut columns: Vec<Vec<usize>> = Vec::new();
    let mut centres = vec![0_f32; sizes.len()];
    let mut is_done = vec![false; sizes.len()];
    for mut layer in layers {
        // Next to what a table is linked to, so that lines stay short and cross less.
        let wanted = |table: usize| {
            let done = neighbours[table].iter().filter(|&&other| is_done[other]);
            let (sum, count) =
                done.fold((0_f32, 0_f32), |(sum, count), &other| (sum + centres[other], count + 1.));
            if count == 0. { 0. } else { sum / count }
        };
        layer.sort_by(|&a, &b| wanted(a).total_cmp(&wanted(b)));
        for column in into_columns(layer, sizes, column_height) {
            let height = height_of(&column, sizes);
            let mut y = -height / 2.;
            for &table in &column {
                centres[table] = y + sizes[table].height / 2.;
                is_done[table] = true;
                y += sizes[table].height + GAP_Y;
            }
            columns.push(column);
        }
    }

    let height = columns.iter().map(|column| height_of(column, sizes)).fold(0., f32::max);
    let mut places = Vec::new();
    let mut x = 0.;
    for column in columns {
        let width = column.iter().map(|&table| sizes[table].width).fold(0., f32::max);
        for table in column {
            let y = height / 2. + centres[table] - sizes[table].height / 2.;
            places.push((table, Point { x, y }));
        }
        x += width + GAP_X;
    }
    Island { places, size: Size { width: x - GAP_X, height } }
}

fn footprint(size: Size) -> f32 {
    (size.width + GAP_X) * (size.height + GAP_Y)
}

fn height_of(column: &[usize], sizes: &[Size]) -> f32 {
    column.iter().map(|&table| sizes[table].height + GAP_Y).sum::<f32>() - GAP_Y
}

fn into_columns(layer: Vec<usize>, sizes: &[Size], column_height: f32) -> Vec<Vec<usize>> {
    let mut columns: Vec<Vec<usize>> = vec![Vec::new()];
    let mut height = 0.;
    for table in layer {
        let added = sizes[table].height + GAP_Y;
        if height > 0. && height + added > column_height + GAP_Y {
            columns.push(Vec::new());
            height = 0.;
        }
        height += added;
        columns.last_mut().expect("there is always a column").push(table);
    }
    columns
}

/// In rows, from the highest island to the lowest.
fn place_islands(islands: &[Island], table_count: usize) -> Vec<Point> {
    let area: f32 = islands.iter().map(|island| footprint(island.size)).sum();
    let widest = islands.iter().map(|island| island.size.width).fold(0., f32::max);
    let row_width = (area * WIDTH_PER_HEIGHT).sqrt().max(widest);
    let mut places = vec![Point::default(); table_count];
    let (mut x, mut y, mut row_height) = (0., 0., 0_f32);
    for island in islands {
        if x > 0. && x + island.size.width > row_width {
            (x, y) = (0., y + row_height + 2. * GAP_Y);
            row_height = 0.;
        }
        for (table, place) in &island.places {
            places[*table] = Point { x: x + place.x, y: y + place.y };
        }
        x += island.size.width + GAP_X;
        row_height = row_height.max(island.size.height);
    }
    places
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_never_overlap_and_linked_ones_are_beside_each_other() {
        // A hub with 80 tables around it, a chain, a table that refers to itself, and loose ones.
        let sizes: Vec<_> = (0..220)
            .map(|table| Size {
                width: 200. + (table % 7) as f32 * 20.,
                height: 60. + (table % 13) as f32 * 40.,
            })
            .collect();
        let mut links: Vec<_> = (1..=80).map(|table| (table, 0)).collect();
        links.extend((100..120).map(|table| (table, table + 1)));
        links.push((130, 130));
        let places = arrange(&sizes, &links);
        for a in 0..sizes.len() {
            for b in 0..a {
                let is_apart = places[a].x + sizes[a].width <= places[b].x
                    || places[b].x + sizes[b].width <= places[a].x
                    || places[a].y + sizes[a].height <= places[b].y
                    || places[b].y + sizes[b].height <= places[a].y;
                assert!(is_apart, "{a} and {b} overlap");
            }
        }
        let two = arrange(&sizes[..2], &[(0, 1)]);
        assert!(two[0].x != two[1].x);
        assert_eq!(arrange(&[], &[]), []);
    }
}
