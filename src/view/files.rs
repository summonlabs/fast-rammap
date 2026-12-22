//! File Summary and File Details: which files are in memory, and which of their pages.
//!
//! RAMMap leaves out the file system's own files, such as directories and `$Mft`. They are listed
//! here too, because Windows does give their names; they make up the Metafile row of Use Counts.

use std::sync::Arc;

use super::{Column, Key, Sort, Table, number, push_hex, push_size, push_size_or_blank, push_text, text};
use crate::memory::pages::{OFFSET_STEP, Page};
use crate::memory::snapshot::{Names, Snapshot};
use crate::memory::{list, row, use_row};

/// The files that own pages, with their names once those are known.
#[derive(Clone, Default)]
pub struct Files {
    pub snapshot: Arc<Snapshot>,
    pub names: Arc<Names>,
}

impl Files {
    /// The name of a file by its number, or an empty string if it is not known.
    pub fn name(&self, file: u32) -> &str {
        self.names.get(file as usize).map_or("", |name| name)
    }

    /// File numbers in order. `value` gives the number to sort by, or `None` to sort by name.
    fn sorted(&self, descending: bool, value: Option<impl Fn(u32) -> u64>) -> Vec<u32> {
        let mut order: Vec<u32> = (0..self.snapshot.scan.files.len() as u32).collect();
        let sort = Sort { column: 0, descending };
        match value {
            Some(value) => order.sort_unstable_by(|&a, &b| {
                sort.apply(value(a).cmp(&value(b))).then_with(|| self.name(a).cmp(self.name(b))).then(a.cmp(&b))
            }),
            None => order.sort_unstable_by(|&a, &b| sort.apply(self.name(a).cmp(self.name(b))).then(a.cmp(&b))),
        }
        order
    }

    fn key(&self, file: u32) -> Option<u64> {
        self.snapshot.scan.files.get(file as usize).map(|file| file.key)
    }

    fn push_name(&self, file: u32, out: &mut String) {
        match self.name(file) {
            // Every file has a name once the names are in, unless Windows has let go of the file.
            "" if !self.names.is_empty() => out.push_str("(no name)"),
            name => out.push_str(name),
        }
    }
}

pub const FILE_SUMMARY: [Column; 6] = [
    text("Path", 480),
    number("Total", 100),
    number("Standby", 100),
    number("Modified", 100),
    number("Modified No-Write", 130),
    number("Active", 100),
];

/// Files, largest first, with their pages by list.
pub struct FileSummary {
    files: Files,
    order: Vec<u32>,
}

impl FileSummary {
    pub const FIRST_SORT: Sort = Sort { column: 1, descending: true };

    pub fn new(files: Files, sort: Sort) -> Self {
        let value = |file| summary_pages(&files.snapshot, file, sort.column);
        let order = files.sorted(sort.descending, (sort.column > 0).then_some(value));
        Self { files, order }
    }
}

/// Pages of a file for one of the size columns.
fn summary_pages(snapshot: &Snapshot, file: u32, column: usize) -> u64 {
    let Some(file) = snapshot.scan.files.get(file as usize) else { return 0 };
    let on = |list: u8| u64::from(file.lists[list as usize]);
    match column {
        1 => file.total(),
        2 => on(list::STANDBY),
        3 => on(list::MODIFIED),
        4 => on(list::MODIFIED_NO_WRITE),
        5 => on(list::ACTIVE),
        _ => 0,
    }
}

impl Table for FileSummary {
    fn rows(&self) -> usize {
        self.order.len()
    }

    fn cell(&self, row: usize, column: usize, out: &mut String) {
        match self.order.get(row) {
            Some(&file) if column == 0 => self.files.push_name(file, out),
            Some(&file) => push_size_or_blank(out, summary_pages(&self.files.snapshot, file, column)),
            None => {}
        }
    }

    fn key(&self, row: usize) -> Option<Key> {
        self.files.key(*self.order.get(row)?).map(Key::File)
    }

    fn row_of(&self, key: Key) -> Option<usize> {
        self.order.iter().position(|&file| self.files.key(file).map(Key::File) == Some(key))
    }
}

pub const FILE_DETAILS: [Column; 8] = [
    text("Path", 480),
    number("Size", 100),
    number("Physical Address", 130),
    text("List", 90),
    text("Type", 90),
    text("Priority", 60),
    text("Image", 60),
    number("Offset", 110),
];

/// Files, each of which can be opened to list its pages.
#[derive(Default)]
pub struct FileDetails {
    files: Files,
    order: Vec<u32>,
    /// Open files from the top of the table down.
    open: Vec<OpenFile>,
}

struct OpenFile {
    /// Where the file is in `order`.
    position: usize,
    /// The row of the file itself. Its pages are in the rows below.
    row: usize,
    pages: Vec<u32>,
}

/// What a row of File Details shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    File {
        number: u32,
        is_open: bool,
    },
    /// The index of a page.
    Page(u32),
}

impl FileDetails {
    pub const FIRST_SORT: Sort = Sort { column: 1, descending: true };

    /// `open` holds the keys of the files to show opened.
    pub fn new(files: Files, sort: Sort, open: &[u64]) -> Self {
        // Only the name and the size belong to a file. The other columns are about single pages.
        let size = |file: u32| files.snapshot.scan.files.get(file as usize).map_or(0, |file| file.total());
        let order = files.sorted(sort.descending, (sort.column > 0).then_some(size));
        let is_open = |file: u32| files.key(file).is_some_and(|key| open.contains(&key));
        let positions: Vec<usize> = (0..order.len()).filter(|&at| is_open(order[at])).collect();
        let numbers: Vec<u32> = positions.iter().map(|&at| order[at]).collect();
        let mut pages_above = 0;
        let open = positions
            .into_iter()
            .zip(files.snapshot.scan.pages.of_files(&numbers))
            .map(|(position, pages)| {
                let row = position + pages_above;
                pages_above += pages.len();
                OpenFile { position, row, pages }
            })
            .collect();
        Self { files, order, open }
    }

    pub fn line(&self, row: usize) -> Option<Line> {
        let above = self.open.partition_point(|open| open.row <= row);
        let Some(open) = above.checked_sub(1).map(|at| &self.open[at]) else {
            return self.file_line(row, false);
        };
        match row - open.row {
            0 => self.file_line(open.position, true),
            below if below <= open.pages.len() => Some(Line::Page(open.pages[below - 1])),
            below => self.file_line(open.position + below - open.pages.len(), false),
        }
    }

    fn file_line(&self, position: usize, is_open: bool) -> Option<Line> {
        self.order.get(position).map(|&number| Line::File { number, is_open })
    }

    /// The row of the file that a page row belongs to. For a file it is the row itself.
    pub fn file_row(&self, row: usize) -> usize {
        match self.line(row) {
            Some(Line::Page(_)) => self.open[self.open.partition_point(|open| open.row <= row) - 1].row,
            _ => row,
        }
    }

    /// Windows' key for the file in this row, which is what [`new`](Self::new) opens files by.
    pub fn file_key(&self, row: usize) -> Option<u64> {
        match self.line(row)? {
            Line::File { number, .. } => self.files.key(number),
            Line::Page(_) => None,
        }
    }
}

impl Table for FileDetails {
    fn rows(&self) -> usize {
        self.order.len() + self.open.iter().map(|open| open.pages.len()).sum::<usize>()
    }

    fn cell(&self, row: usize, column: usize, out: &mut String) {
        match self.line(row) {
            Some(Line::File { number, .. }) => match column {
                0 => self.files.push_name(number, out),
                1 => push_size(out, self.files.snapshot.scan.files.get(number as usize).map_or(0, |f| f.total())),
                _ => {}
            },
            Some(Line::Page(index)) => {
                let snapshot = &self.files.snapshot;
                let Some(page) = snapshot.scan.pages.get(index as usize) else { return };
                match column {
                    1 => push_size(out, 1),
                    2 => push_hex(out, snapshot.ranges.address(index.into()).unwrap_or(0)),
                    3 => out.push_str(list_name(&page)),
                    4 => out.push_str(use_name(&page)),
                    5 => push_text(out, format_args!("{}", page.priority)),
                    6 if page.image => out.push_str("Yes"),
                    7 => push_hex(out, page.value.saturating_mul(OFFSET_STEP)),
                    _ => {}
                }
            }
            None => {}
        }
    }

    fn key(&self, row: usize) -> Option<Key> {
        match self.line(row)? {
            Line::File { number, .. } => self.files.key(number).map(Key::File),
            Line::Page(index) => Some(Key::Page(index as usize)),
        }
    }

    fn row_of(&self, key: Key) -> Option<usize> {
        match key {
            Key::File(key) => {
                let position = self.order.iter().position(|&file| self.files.key(file) == Some(key))?;
                let above = self.open.iter().take_while(|open| open.position < position);
                Some(position + above.map(|open| open.pages.len()).sum::<usize>())
            }
            Key::Page(index) => self.open.iter().find_map(|open| {
                let below = open.pages.binary_search(&u32::try_from(index).ok()?).ok()?;
                Some(open.row + 1 + below)
            }),
            _ => None,
        }
    }
}

/// The name of the list a page is on. Empty for a page Windows gave no answer about.
pub fn list_name(page: &Page) -> &'static str {
    list::NAMES.get(page.list as usize).copied().unwrap_or("")
}

/// The name of what a page is used for. Empty for a page Windows gave no answer about.
pub fn use_name(page: &Page) -> &'static str {
    if *page == Page::UNREAD { "" } else { row::NAMES[use_row(page.usage, page.list)] }
}

#[cfg(test)]
mod tests {
    use super::super::cell;
    use super::*;
    use crate::memory::pages::{Pages, Writer};
    use crate::memory::ranges::{Range, Ranges};
    use crate::memory::scan::FileUse;
    use crate::memory::usage;

    /// Ten pages from address 0x10000: files 0, 1 and 2 own pages 0-4, 5-6 and 7.
    fn files() -> Files {
        let mut records = vec![0; 10];
        let mut writer = Writer::new(0, &mut records);
        for (at, owner) in [0, 0, 0, 0, 0, 1, 1, 2].into_iter().enumerate() {
            let usage = if owner == 2 { usage::METAFILE } else { usage::MAPPED_FILE };
            let list = if at % 2 == 0 { list::STANDBY } else { list::ACTIVE };
            writer.set(at, &Page { usage, list, priority: 5, image: owner == 1, owner, value: at as u64 * 8 });
        }
        let file = |key, standby, active| {
            let mut lists = [0; list::COUNT];
            lists[list::STANDBY as usize] = standby;
            lists[list::ACTIVE as usize] = active;
            FileUse { key, lists, metafile: key == 300 }
        };
        let ranges = Arc::new(Ranges::new([Range { first: 0x10, pages: 10 }]));
        let mut snapshot = Snapshot { ranges, ..Snapshot::default() };
        snapshot.scan.pages = Pages::new(records, vec![]);
        snapshot.scan.files = vec![file(100, 3, 2), file(200, 1, 1), file(300, 0, 1)];
        let names = [r"C:\big", "", r"C:\$mft"].map(Into::into).to_vec();
        Files { snapshot: Arc::new(snapshot), names: Arc::new(names) }
    }

    fn column(table: &dyn Table, column: usize) -> Vec<String> {
        (0..table.rows()).map(|row| cell(table, row, column)).collect()
    }

    #[test]
    fn summary_sorts_by_size_and_name() {
        let by = |column, descending| FileSummary::new(files(), Sort { column, descending });
        let table = FileSummary::new(files(), FileSummary::FIRST_SORT);
        assert_eq!(column(&table, 0), [r"C:\big", "(no name)", r"C:\$mft"]);
        assert_eq!(column(&table, 1), ["20 K", "8 K", "4 K"]);
        assert_eq!(column(&table, 2), ["12 K", "4 K", ""]);
        assert_eq!(column(&table, 5), ["8 K", "4 K", "4 K"]);
        assert_eq!(column(&by(0, false), 0), ["(no name)", r"C:\$mft", r"C:\big"]);
        assert_eq!(column(&by(5, true), 0)[0], r"C:\big");
        assert_eq!(cell(&table, 3, 0), "");
        assert_eq!((table.key(2), table.key(3)), (Some(Key::File(300)), None));
        assert_eq!(by(0, false).row_of(Key::File(300)), Some(1));
        assert_eq!(table.row_of(Key::File(7)), None);
    }

    #[test]
    fn names_are_blank_until_they_arrive() {
        let table = FileSummary::new(Files { names: Arc::default(), ..files() }, FileSummary::FIRST_SORT);
        assert_eq!(column(&table, 0), ["", "", ""]);
        assert_eq!(column(&table, 1), ["20 K", "8 K", "4 K"]);
    }

    #[test]
    fn details_open_and_close() {
        let closed = FileDetails::new(files(), FileDetails::FIRST_SORT, &[]);
        assert_eq!((closed.rows(), closed.file_key(1), closed.file_key(3)), (3, Some(200), None));
        assert_eq!(closed.row_of(Key::Page(5)), None);

        let table = FileDetails::new(files(), FileDetails::FIRST_SORT, &[200, 100, 999]);
        assert_eq!(table.rows(), 3 + 5 + 2);
        let lines: Vec<Line> = (0..11).filter_map(|row| table.line(row)).collect();
        let file = |number, is_open| Line::File { number, is_open };
        assert_eq!(lines[0], file(0, true));
        assert_eq!(lines[1..6], [0, 1, 2, 3, 4].map(Line::Page));
        assert_eq!(lines[6], file(1, true));
        assert_eq!(lines[7..9], [5, 6].map(Line::Page));
        assert_eq!(lines[9..], [file(2, false)]);
        assert_eq!([0, 1, 5, 6, 8, 9].map(|row| table.file_row(row)), [0, 0, 0, 6, 6, 9]);
        assert_eq!((table.key(6), table.key(7), table.key(10)), (Some(Key::File(200)), Some(Key::Page(5)), None));
        for row in 0..10 {
            assert_eq!(table.key(row).and_then(|key| table.row_of(key)), Some(row));
        }

        let row = |row| (0..8).map(|column| cell(&table, row, column)).collect::<Vec<_>>().join("|");
        assert_eq!(row(6), "(no name)|8 K||||||");
        assert_eq!(row(7), "|4 K|0x15000|Active|Mapped File|5|Yes|0x5000");
        assert_eq!(row(2), "|4 K|0x11000|Active|Mapped File|5||0x1000");
    }

    #[test]
    fn only_the_last_file_open() {
        let table = FileDetails::new(files(), FileDetails::FIRST_SORT, &[300]);
        assert_eq!(table.rows(), 4);
        assert_eq!(table.line(3), Some(Line::Page(7)));
        assert_eq!(cell(&table, 3, 4), "Metafile");
        assert_eq!(table.line(4), None);
    }
}
