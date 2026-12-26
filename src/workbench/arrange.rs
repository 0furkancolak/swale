//! The order of the connections page: favourites first, then the groups, and the way to move a connection.

use crate::connections::Connection;

#[derive(Debug, PartialEq, Eq)]
pub struct Section {
    /// Empty for connections without a group.
    pub title: String,
    /// Places in the list of connections.
    pub places: Vec<usize>,
}

/// A favourite stands only among the favourites. Groups come in the order in which they first appear, after the
/// connections that have none.
pub fn sections(connections: &[Connection], search: &str) -> Vec<Section> {
    let search = search.to_lowercase();
    let is_found = |connection: &Connection| {
        let text = format!("{} {} {}", connection.name, connection.group, connection.url).to_lowercase();
        search.split_whitespace().all(|word| text.contains(word))
    };
    let mut favourites = Section { title: "Favourites".into(), places: Vec::new() };
    let mut sections = vec![Section { title: String::new(), places: Vec::new() }];
    for (place, connection) in connections.iter().enumerate().filter(|(_, connection)| is_found(connection)) {
        if connection.is_favourite {
            favourites.places.push(place);
            continue;
        }
        match sections.iter_mut().find(|section| section.title == connection.group) {
            Some(section) => section.places.push(place),
            None => sections.push(Section { title: connection.group.clone(), places: vec![place] }),
        }
    }
    sections.insert(0, favourites);
    sections.retain(|section| !section.places.is_empty());
    sections
}

/// Each group once, in the order of the page.
pub fn groups(connections: &[Connection]) -> Vec<String> {
    let mut groups: Vec<String> = Vec::new();
    for connection in connections.iter().filter(|connection| !connection.group.is_empty()) {
        if !groups.contains(&connection.group) {
            groups.push(connection.group.clone());
        }
    }
    groups
}

/// Puts a connection in the place of another, into the same group or among the favourites like it. What stood
/// there moves away from where the connection came from.
pub fn move_to(connections: &mut Vec<Connection>, moved_id: &str, target_id: &str) {
    let place_of = |id: &str| connections.iter().position(|connection| connection.id == id);
    let (Some(from), Some(to)) = (place_of(moved_id), place_of(target_id)) else { return };
    let target = &connections[to];
    let (group, is_favourite) = (target.group.clone(), target.is_favourite);
    let mut moved = connections.remove(from);
    moved.is_favourite = is_favourite;
    if !is_favourite {
        moved.group = group;
    }
    connections.insert(to, moved);
}

/// The one shown just before or after it in the same section.
pub fn neighbour(connections: &[Connection], id: &str, steps: isize) -> Option<String> {
    sections(connections, "").into_iter().find_map(|section| {
        let place = section.places.iter().position(|place| connections[*place].id == id)?;
        let neighbour = section.places.get(place.checked_add_signed(steps)?)?;
        Some(connections[*neighbour].id.clone())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection(id: &str, group: &str, is_favourite: bool) -> Connection {
        let mut connection = Connection::new(format!("Name {id}"), format!("postgres://{id}.example"));
        connection.id = id.into();
        connection.group = group.into();
        connection.is_favourite = is_favourite;
        connection
    }

    fn shown(connections: &[Connection], search: &str) -> Vec<String> {
        let ids = |section: Section| {
            let ids: Vec<&str> = section.places.iter().map(|place| connections[*place].id.as_str()).collect();
            format!("{}: {}", section.title, ids.join(" "))
        };
        sections(connections, search).into_iter().map(ids).collect()
    }

    #[test]
    fn favourites_come_first_and_moving_joins_the_section() {
        let mut list = vec![
            connection("a", "Work", false),
            connection("b", "", false),
            connection("c", "Work", true),
            connection("d", "Work", false),
        ];
        assert_eq!(shown(&list, ""), ["Favourites: c", ": b", "Work: a d"]);
        assert_eq!(shown(&list, "work D.ex"), ["Work: d"]);
        assert_eq!(neighbour(&list, "a", 1), Some("d".into()));
        assert_eq!((neighbour(&list, "a", -1), neighbour(&list, "b", 1)), (None, None));

        move_to(&mut list, "a", "d");
        assert_eq!(shown(&list, ""), ["Favourites: c", ": b", "Work: d a"]);
        move_to(&mut list, "b", "d");
        assert_eq!(shown(&list, ""), ["Favourites: c", "Work: d b a"]);
        move_to(&mut list, "a", "c");
        assert_eq!(shown(&list, ""), ["Favourites: a c", "Work: d b"]);
        assert_eq!(groups(&list), ["Work"]);
    }
}
