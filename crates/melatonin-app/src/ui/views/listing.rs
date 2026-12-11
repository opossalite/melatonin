//! Pure list logic shared by the queue and playlist pages: filtering, sorting and reordering.
//! No GTK here, so it is unit-tested.

use melatonin_core::model::SortDirection;
use melatonin_core::text::fold;

/// What the filter and sort need to know about a row.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RowText {
    pub title: String,
    pub artists: String,
    pub album: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    /// The playlist's own order (the only one where drag and drop reorders).
    Custom,
    Title,
    Artist,
}

/// Indices into `rows` in the order they should be shown: filtered by `query` (every word must
/// appear in the title, artists or album, ignoring case and accents), then sorted. The sort is
/// stable, so equal rows keep their playlist order.
pub fn view_order(rows: &[RowText], query: &str, key: SortKey, dir: SortDirection) -> Vec<usize> {
    let q = fold(query);
    let words: Vec<&str> = q.split(' ').filter(|w| !w.is_empty()).collect();
    let mut order: Vec<usize> = (0..rows.len())
        .filter(|&i| {
            if words.is_empty() {
                return true;
            }
            let r = &rows[i];
            let hay = fold(&format!("{} {} {}", r.title, r.artists, r.album));
            words.iter().all(|w| hay.contains(w))
        })
        .collect();
    let sort_text = |i: usize| match key {
        SortKey::Title => fold(&rows[i].title),
        SortKey::Artist => fold(&rows[i].artists),
        SortKey::Custom => String::new(),
    };
    if key != SortKey::Custom {
        // Stable in both directions: rows with equal text keep their playlist order.
        match dir {
            SortDirection::Ascending => order.sort_by_cached_key(|&i| sort_text(i)),
            SortDirection::Descending => order.sort_by_cached_key(|&i| std::cmp::Reverse(sort_text(i))),
        }
    }
    order
}

/// Move the item at `from` so that it ends up at index `to` (both indices into the same list).
/// Dropping a row onto another puts it at the target's position and shifts the rest.
pub fn reorder<T>(items: &mut Vec<T>, from: usize, to: usize) {
    if from >= items.len() || to >= items.len() || from == to {
        return;
    }
    let item = items.remove(from);
    items.insert(to, item);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<RowText> {
        let r = |t: &str, a: &str, al: &str| RowText {
            title: t.into(),
            artists: a.into(),
            album: al.into(),
        };
        vec![
            r("Zebra", "Beta", "Stripes"),
            r("Árbol", "Alpha", "Trees"),
            r("apple", "Alpha", "Fruit"),
            r("Moon", "Gamma", "Night"),
        ]
    }

    #[test]
    fn custom_order_keeps_playlist_order() {
        assert_eq!(
            view_order(&rows(), "", SortKey::Custom, SortDirection::Ascending),
            [0, 1, 2, 3]
        );
        // The direction only matters for real sorts.
        assert_eq!(
            view_order(&rows(), "", SortKey::Custom, SortDirection::Descending),
            [0, 1, 2, 3]
        );
    }

    #[test]
    fn sorting_ignores_case_and_accents_and_is_stable() {
        assert_eq!(
            view_order(&rows(), "", SortKey::Title, SortDirection::Ascending),
            [2, 1, 3, 0]
        );
        assert_eq!(
            view_order(&rows(), "", SortKey::Title, SortDirection::Descending),
            [0, 3, 1, 2]
        );
        // Two rows by "Alpha": ties keep their original order (1 before 2) ascending.
        assert_eq!(
            view_order(&rows(), "", SortKey::Artist, SortDirection::Ascending),
            [1, 2, 0, 3]
        );
        assert_eq!(
            view_order(&rows(), "", SortKey::Artist, SortDirection::Descending),
            [3, 0, 1, 2]
        );
    }

    #[test]
    fn filter_needs_every_word_in_any_field() {
        let r = rows();
        assert_eq!(
            view_order(&r, "alpha", SortKey::Custom, SortDirection::Ascending),
            [1, 2]
        );
        assert_eq!(
            view_order(&r, "arbol trees", SortKey::Custom, SortDirection::Ascending),
            [1]
        );
        assert_eq!(
            view_order(&r, "alpha zebra", SortKey::Custom, SortDirection::Ascending),
            Vec::<usize>::new()
        );
        assert_eq!(view_order(&r, "  ", SortKey::Custom, SortDirection::Ascending).len(), 4);
    }

    #[test]
    fn reorder_moves_to_the_targets_position() {
        let mut v = vec!['a', 'b', 'c', 'd'];
        reorder(&mut v, 0, 2);
        assert_eq!(v, ['b', 'c', 'a', 'd']);
        reorder(&mut v, 3, 0);
        assert_eq!(v, ['d', 'b', 'c', 'a']);
        reorder(&mut v, 1, 1);
        reorder(&mut v, 9, 0);
        reorder(&mut v, 0, 9);
        assert_eq!(v, ['d', 'b', 'c', 'a'], "no-ops and out-of-range moves change nothing");
    }
}
