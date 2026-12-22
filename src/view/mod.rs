//! The text of every table. A cell is only written when it is about to be drawn or searched, so a
//! table of 16 million pages costs no more to show than one of ten rows.

pub mod files;
pub mod find;
pub mod pages;
pub mod summary;

use std::cmp::Ordering;
use std::fmt::Write;

use crate::memory::PAGE_SIZE;

/// Rows and columns of text. Asking for one that does not exist gives an empty cell.
pub trait Table: Send + Sync {
    fn rows(&self) -> usize;

    /// Appends the text of a cell to `out`.
    fn cell(&self, row: usize, column: usize, out: &mut String);

    /// What a row is about.
    fn key(&self, row: usize) -> Option<Key> {
        (row < self.rows()).then_some(Key::Row(row))
    }

    /// Where to find what `key` is about, if it is in this table.
    fn row_of(&self, key: Key) -> Option<usize> {
        match key {
            Key::Row(row) if row < self.rows() => Some(row),
            _ => None,
        }
    }
}

/// What a row is about. It stays the same when rows move, so it finds a selected row again after
/// the table is sorted, filtered or refreshed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A row that never moves.
    Row(usize),
    /// By process ID.
    Process(u32),
    /// By Windows' key for the file.
    File(u64),
    /// By index.
    Page(usize),
}

pub struct Column {
    pub title: &'static str,
    /// In pixels on a display at 100%.
    pub width: i32,
    /// Numbers are aligned right, and sorted largest first.
    pub is_number: bool,
}

const fn text(title: &'static str, width: i32) -> Column {
    Column { title, width, is_number: false }
}

const fn number(title: &'static str, width: i32) -> Column {
    Column { title, width, is_number: true }
}

/// Which column a table is sorted by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort {
    pub column: usize,
    pub descending: bool,
}

impl Sort {
    /// The order after a click on a column heading: a new column, or the same one reversed.
    #[must_use]
    pub fn clicked(self, column: usize, columns: &[Column]) -> Self {
        let descending =
            if self.column == column { !self.descending } else { columns.get(column).is_some_and(|c| c.is_number) };
        Self { column, descending }
    }

    fn apply(self, ordering: Ordering) -> Ordering {
        if self.descending { ordering.reverse() } else { ordering }
    }
}

/// A number with a comma after every three digits, such as `16,159,750`.
pub fn grouped(number: u64) -> String {
    let mut out = String::new();
    push_grouped(&mut out, number);
    out
}

/// Appends a number with a comma after every three digits.
fn push_grouped(out: &mut String, number: u64) {
    if number >= 1000 {
        push_grouped(out, number / 1000);
        push_text(out, format_args!(",{:03}", number % 1000));
    } else {
        push_text(out, format_args!("{number}"));
    }
}

/// Appends a number of pages as RAMMap writes sizes, such as `7,449,576 K`.
fn push_size(out: &mut String, pages: u64) {
    push_grouped(out, pages.saturating_mul(PAGE_SIZE / 1024));
    out.push_str(" K");
}

/// The same, but leaves the cell empty for zero.
fn push_size_or_blank(out: &mut String, pages: u64) {
    if pages > 0 {
        push_size(out, pages);
    }
}

/// Appends an address or offset, such as `0x7FF0`.
fn push_hex(out: &mut String, value: u64) {
    push_text(out, format_args!("0x{value:X}"));
}

fn push_text(out: &mut String, text: std::fmt::Arguments) {
    // Writing to a String cannot fail.
    let _ = out.write_fmt(text);
}

/// The text of one cell, for tests.
#[cfg(test)]
fn cell(table: &dyn Table, row: usize, column: usize) -> String {
    let mut out = String::new();
    table.cell(row, column, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_look_like_rammaps() {
        let size = |pages| {
            let mut out = String::new();
            push_size(&mut out, pages);
            out
        };
        assert_eq!(size(0), "0 K");
        assert_eq!(size(249), "996 K");
        assert_eq!(size(250), "1,000 K");
        assert_eq!(size(16_159_750), "64,639,000 K");
        assert_eq!(size(250_250), "1,001,000 K");
        assert_eq!(grouped(16_159_750), "16,159,750");
        assert!(size(u64::MAX).ends_with(" K"));
    }

    #[test]
    fn headings_toggle() {
        let columns = [text("Path", 1), number("Total", 1)];
        let sort = Sort { column: 0, descending: false };
        let sort = sort.clicked(1, &columns);
        assert_eq!(sort, Sort { column: 1, descending: true });
        assert_eq!(sort.clicked(1, &columns), Sort { column: 1, descending: false });
        assert_eq!(sort.clicked(0, &columns), Sort { column: 0, descending: false });
    }
}
