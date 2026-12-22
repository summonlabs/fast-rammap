//! Finds text in a table.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::Table;
use crate::parallel;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    pub match_case: bool,
    pub whole_word: bool,
    pub backwards: bool,
}

/// The next row with the text in one of its cells. The search starts beside row `from`, goes on
/// from the other end when it runs out of rows, and looks at `from` itself last.
pub fn find(table: &dyn Table, columns: usize, query: &Query, from: Option<usize>) -> Option<usize> {
    const PART: usize = 1 << 14;
    let rows = table.rows();
    if rows == 0 || query.text.is_empty() {
        return None;
    }
    let from = from.map_or(if query.backwards { 0 } else { rows - 1 }, |from| from.min(rows - 1));
    let visit = |step: usize| {
        if query.backwards { (from + rows - 1 - step) % rows } else { (from + 1 + step) % rows }
    };
    let needle = Needle::new(query);

    // The fewest steps to a match so far. Threads give up on stretches further away than that.
    let nearest = AtomicUsize::new(usize::MAX);
    parallel::map(rows, PART, |steps| {
        let mut cell = String::new();
        for step in steps {
            if step % 64 == 0 && step > nearest.load(Ordering::Relaxed) {
                return;
            }
            let found = (0..columns).any(|column| {
                cell.clear();
                table.cell(visit(step), column, &mut cell);
                needle.is_in(&mut cell)
            });
            if found {
                nearest.fetch_min(step, Ordering::Relaxed);
                return;
            }
        }
    });
    Some(nearest.into_inner()).filter(|&step| step < rows).map(visit)
}

/// The first row from `from` on whose first cell starts with this text, going round at the end.
/// This is for typing while a table has the keyboard, so capitals do not matter.
pub fn starting_with(table: &dyn Table, text: &str, from: usize) -> Option<usize> {
    let text = text.to_lowercase();
    let rows = table.rows();
    let mut cell = String::new();
    (0..rows).map(|step| (from + step) % rows).find(|&row| {
        cell.clear();
        table.cell(row, 0, &mut cell);
        cell.to_lowercase().starts_with(&text)
    })
}

struct Needle {
    text: String,
    match_case: bool,
    whole_word: bool,
}

impl Needle {
    fn new(query: &Query) -> Self {
        let text = if query.match_case { query.text.clone() } else { query.text.to_lowercase() };
        Self { text, match_case: query.match_case, whole_word: query.whole_word }
    }

    /// Changes `cell` to lower case when capitals do not matter.
    fn is_in(&self, cell: &mut String) -> bool {
        if cell.is_empty() {
            return false;
        }
        if !self.match_case {
            if cell.is_ascii() { cell.make_ascii_lowercase() } else { *cell = cell.to_lowercase() }
        }
        if !self.whole_word {
            return cell.contains(&self.text);
        }
        let in_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        cell.match_indices(&self.text).any(|(at, found)| {
            !in_word(cell[..at].chars().next_back()) && !in_word(cell[at + found.len()..].chars().next())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Words in one of the columns.
    struct Words(Vec<&'static str>, usize);

    impl Table for Words {
        fn rows(&self) -> usize {
            self.0.len()
        }
        fn cell(&self, row: usize, column: usize, out: &mut String) {
            if column == self.1 {
                out.push_str(self.0[row]);
            }
        }
    }

    fn query(text: &str) -> Query {
        Query { text: text.into(), ..Query::default() }
    }

    #[test]
    fn goes_round_from_the_selected_row() {
        let table = Words(vec!["one", "Two", "three", "two", "ÉTÉ"], 1);
        let next = |query: &Query, from| find(&table, 2, query, from);
        assert_eq!(next(&query("two"), None), Some(1));
        assert_eq!(next(&query("two"), Some(1)), Some(3));
        assert_eq!(next(&query("two"), Some(3)), Some(1));
        assert_eq!(next(&query("one"), Some(0)), Some(0));
        assert_eq!(next(&query("été"), Some(99)), Some(4));
        assert_eq!(next(&query("four"), None), None);
        assert_eq!(next(&query(""), None), None);

        let back = Query { backwards: true, ..query("two") };
        assert_eq!(next(&back, None), Some(3));
        assert_eq!(next(&back, Some(3)), Some(1));
        assert_eq!(next(&back, Some(1)), Some(3));
        assert_eq!(next(&Query { match_case: true, ..query("two") }, None), Some(3));
        assert_eq!(find(&Words(vec![], 1), 2, &query("two"), None), None);
    }

    #[test]
    fn typing_goes_to_the_next_row_that_starts_with_it() {
        let table = Words(vec!["System", "svchost.exe", "smss.exe", "SVCHOST.exe", ""], 0);
        assert_eq!(starting_with(&table, "sv", 0), Some(1));
        assert_eq!(starting_with(&table, "Sv", 2), Some(3));
        assert_eq!(starting_with(&table, "s", 4), Some(0));
        assert_eq!(starting_with(&table, "s", 99), Some(0));
        assert_eq!(starting_with(&table, "exe", 0), None);
        assert_eq!(starting_with(&Words(vec![], 0), "s", 0), None);
    }

    #[test]
    fn whole_words() {
        let table = Words(vec!["svchost.exe", "host-1", "a_host", "HOST"], 1);
        let whole = Query { whole_word: true, ..query("host") };
        assert_eq!(find(&table, 2, &whole, None), Some(1));
        assert_eq!(find(&table, 2, &whole, Some(1)), Some(3));
        assert_eq!(find(&table, 2, &query("host"), None), Some(0));
    }

    #[test]
    fn the_nearest_match_wins_in_a_long_table() {
        let mut words = vec!["no"; 200_000];
        for at in [70_000, 70_001, 150_000] {
            words[at] = "yes";
        }
        let table = Words(words, 1);
        for (from, forwards, backwards) in [(0, 70_000, 150_000), (70_000, 70_001, 150_000), (149_999, 150_000, 70_001)]
        {
            assert_eq!(find(&table, 2, &query("yes"), Some(from)), Some(forwards));
            let back = Query { backwards: true, ..query("yes") };
            assert_eq!(find(&table, 2, &back, Some(from)), Some(backwards));
        }
    }
}
