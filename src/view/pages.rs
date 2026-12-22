//! Physical Pages: every page of memory in address order, with a filter.

use super::files::{Files, list_name, use_name};
use super::{Column, Key, Table, number, push_hex, push_text, text};
use crate::memory::pages::{OFFSET_STEP, Page, has_owner, is_file};
use crate::memory::pool::{Tag, tag_text};
use crate::memory::{PAGE_SIZE, list, row, usage, use_row};
use crate::parallel;

pub const PHYSICAL_PAGES: [Column; 10] = [
    number("Physical Address", 130),
    text("List", 90),
    text("Use", 120),
    text("Priority", 60),
    text("Image", 60),
    number("Offset", 110),
    text("File Name", 360),
    text("Process", 200),
    text("Virtual Address", 160),
    text("Pool Tag", 70),
];

/// The columns that can be filtered on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    FileName,
    Image,
    List,
    Offset,
    PoolTag,
    Priority,
    Process,
    Use,
    VirtualAddress,
}

impl Field {
    /// In the order RAMMap lists them.
    pub const ALL: [(Self, &str); 9] = [
        (Self::FileName, "File Name"),
        (Self::Image, "Image"),
        (Self::List, "List"),
        (Self::Offset, "Offset"),
        (Self::PoolTag, "Pool Tag"),
        (Self::Priority, "Priority"),
        (Self::Process, "Process"),
        (Self::Use, "Use"),
        (Self::VirtualAddress, "Virtual Address"),
    ];

    /// Values to pick from. Offsets and addresses are typed in, as there can be millions.
    pub fn choices(self, files: &Files) -> Vec<String> {
        let snapshot = &files.snapshot;
        let mut choices: Vec<String> = match self {
            Self::FileName => (0..files.names.len() as u32).map(|file| files.name(file).to_owned()).collect(),
            Self::Image => ["Image", "Not Image"].map(String::from).to_vec(),
            Self::List => list::NAMES.map(String::from).to_vec(),
            Self::Offset | Self::VirtualAddress => Vec::new(),
            Self::PoolTag => snapshot.pool.tags().into_iter().map(tag_text).collect(),
            Self::Priority => (0..8).map(|priority| priority.to_string()).collect(),
            Self::Process => (1..snapshot.scan.owners.len() as u32).map(|owner| process(files, owner)).collect(),
            Self::Use => row::NAMES.map(String::from).to_vec(),
        };
        choices.retain(|choice| !choice.is_empty());
        choices.sort_unstable_by_key(|choice| choice.to_lowercase());
        choices.dedup();
        choices
    }
}

/// A process as the Process column shows it, such as `explorer.exe (4242)`.
fn process(files: &Files, owner: u32) -> String {
    match files.snapshot.processes.get(owner as usize) {
        Some(process) if process.name.is_empty() => format!("({})", process.pid),
        Some(process) => format!("{} ({})", process.name, process.pid),
        None => String::new(),
    }
}

pub struct PhysicalPages {
    files: Files,
    /// `None` while there is no filter and every page is shown.
    selection: Option<Selection>,
}

impl PhysicalPages {
    /// Shows all pages, or only those where `filter`'s column has that value.
    pub fn new(files: Files, filter: Option<(Field, &str)>) -> Self {
        let selection = filter.map(|(field, value)| {
            let test = Test::new(&files, field, value);
            let pages = &files.snapshot.scan.pages;
            Selection::new(pages.len(), |first, bits| {
                let run = pages.run(first, bits.len() * 64);
                for (at, page) in run.enumerate() {
                    bits[at / 64] |= u64::from(test.passes(&files, &page)) << (at % 64);
                }
            })
        });
        Self { files, selection }
    }

    fn page_index(&self, row: usize) -> Option<usize> {
        match &self.selection {
            Some(selection) => selection.nth(row),
            None => Some(row),
        }
    }
}

impl Table for PhysicalPages {
    fn rows(&self) -> usize {
        self.selection.as_ref().map_or(self.files.snapshot.scan.pages.len(), |selection| selection.count)
    }

    fn cell(&self, row: usize, column: usize, out: &mut String) {
        let Some(index) = self.page_index(row) else { return };
        let Some(page) = self.files.snapshot.scan.pages.get(index) else { return };
        match column {
            0 => push_hex(out, self.files.snapshot.ranges.address(index as u64).unwrap_or(0)),
            1 => out.push_str(list_name(&page)),
            2 => out.push_str(use_name(&page)),
            3 if page != Page::UNREAD => push_text(out, format_args!("{}", page.priority)),
            4 if page.image => out.push_str("Yes"),
            5 if is_file(page.usage) => push_hex(out, page.value.saturating_mul(OFFSET_STEP)),
            6 if is_file(page.usage) => out.push_str(self.files.name(page.owner)),
            7 if has_owner(page.usage) && page.owner > 0 => out.push_str(&process(&self.files, page.owner)),
            8 if !is_file(page.usage) && page.value != 0 => push_hex(out, page.value),
            9 => {
                if let Some(tag) = pool_tag(&self.files, &page) {
                    out.push_str(&tag_text(tag));
                }
            }
            _ => {}
        }
    }

    fn key(&self, row: usize) -> Option<Key> {
        self.page_index(row).filter(|_| row < self.rows()).map(Key::Page)
    }

    fn row_of(&self, key: Key) -> Option<usize> {
        let Key::Page(index) = key else { return None };
        match &self.selection {
            Some(selection) => selection.position(index),
            None => Some(index).filter(|&index| index < self.rows()),
        }
    }
}

fn pool_tag(files: &Files, page: &Page) -> Option<Tag> {
    let in_pool = matches!(page.usage, usage::PAGED_POOL | usage::NONPAGED_POOL);
    in_pool.then(|| files.snapshot.pool.tag(page.value)).flatten()
}

/// A filter worked out for one snapshot, so that a page can be tested in a few instructions.
enum Test {
    /// By file number.
    Files(Vec<bool>),
    /// By owner number.
    Owners(Vec<bool>),
    Image(bool),
    List(u8),
    Offset(u64),
    PoolTag(String),
    Priority(u8),
    Use(usize),
    Address(u64),
    Nothing,
}

impl Test {
    fn new(files: &Files, field: Field, value: &str) -> Self {
        let value = value.trim();
        let same = |name: &str| name.eq_ignore_ascii_case(value) || name.to_lowercase() == value.to_lowercase();
        let hex = || {
            let digits = value.strip_prefix("0x").or(value.strip_prefix("0X")).unwrap_or(value);
            u64::from_str_radix(digits, 16).ok()
        };
        let scan = &files.snapshot.scan;
        let test = match field {
            _ if value.is_empty() => None,
            Field::FileName => {
                Some(Self::Files((0..scan.files.len() as u32).map(|file| same(files.name(file))).collect()))
            }
            Field::Process => Some(Self::Owners(
                (0..scan.owners.len() as u32).map(|owner| owner > 0 && same(&process(files, owner))).collect(),
            )),
            Field::Image => ["Image", "Not Image"].iter().position(|name| same(name)).map(|at| Self::Image(at == 0)),
            Field::List => list::NAMES.iter().position(|name| same(name)).map(|at| Self::List(at as u8)),
            Field::Use => row::NAMES.iter().position(|name| same(name)).map(Self::Use),
            Field::Priority => value.parse().ok().map(Self::Priority),
            Field::PoolTag => Some(Self::PoolTag(value.to_owned())),
            Field::Offset => hex().map(Self::Offset),
            Field::VirtualAddress => hex().map(Self::Address),
        };
        test.unwrap_or(Self::Nothing)
    }

    fn passes(&self, files: &Files, page: &Page) -> bool {
        let numbered = |set: &[bool]| set.get(page.owner as usize) == Some(&true);
        *page != Page::UNREAD
            && match self {
                Self::Files(set) => is_file(page.usage) && numbered(set),
                Self::Owners(set) => has_owner(page.usage) && numbered(set),
                Self::Image(image) => page.image == *image,
                Self::List(list) => page.list == *list,
                Self::Offset(offset) => is_file(page.usage) && page.value.checked_mul(OFFSET_STEP) == Some(*offset),
                Self::PoolTag(tag) => pool_tag(files, page).is_some_and(|found| tag_text(found).trim() == tag.trim()),
                Self::Priority(priority) => page.priority == *priority,
                Self::Use(row) => use_row(page.usage, page.list) == *row,
                // An address inside a page finds the page.
                Self::Address(address) => {
                    !is_file(page.usage)
                        && page.value != 0
                        && (page.value == *address || page.value == address & !(PAGE_SIZE - 1))
                }
                Self::Nothing => false,
            }
    }
}

/// The pages a filter lets through: one bit a page, and a running count to find the nth quickly.
/// That is 2 MB for 16 million pages, however many of them match.
struct Selection {
    bits: Vec<u64>,
    /// How many bits are set before each block.
    before: Vec<u32>,
    count: usize,
}

/// Words in a block, which is one cache line.
const BLOCK: usize = 8;

impl Selection {
    /// `fill` is given the index of the first page of a stretch, and the bits to set for it.
    fn new(len: usize, fill: impl Fn(usize, &mut [u64]) + Sync) -> Self {
        const PART: usize = 1 << 17;
        let bits = parallel::map(len, PART, |range| {
            let mut bits = vec![0u64; range.len().div_ceil(64)];
            fill(range.start, &mut bits);
            bits
        })
        .concat();
        let mut count = 0;
        let before = bits
            .chunks(BLOCK)
            .map(|block| {
                let before = count;
                count += block.iter().map(|word| word.count_ones()).sum::<u32>();
                before
            })
            .collect();
        Self { bits, before, count: count as usize }
    }

    /// The index of the nth page that passed, counting from 0.
    fn nth(&self, n: usize) -> Option<usize> {
        if n >= self.count {
            return None;
        }
        let block = self.before.partition_point(|&before| before as usize <= n) - 1;
        let mut left = n as u32 - self.before[block];
        for (at, &word) in self.bits.iter().enumerate().skip(block * BLOCK) {
            if left < word.count_ones() {
                let rest = (0..left).fold(word, |word, _| word & (word - 1));
                return Some(at * 64 + rest.trailing_zeros() as usize);
            }
            left -= word.count_ones();
        }
        None
    }

    /// How many pages before this one passed, if this one did.
    fn position(&self, index: usize) -> Option<usize> {
        let (at, bit) = (index / 64, 1u64 << (index % 64));
        let word = self.bits.get(at).filter(|&word| word & bit != 0)?;
        let block = at / BLOCK;
        let earlier = &self.bits[block * BLOCK..at];
        let set = earlier.iter().map(|word| word.count_ones()).sum::<u32>() + (word & (bit - 1)).count_ones();
        Some((self.before[block] + set) as usize)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::cell;
    use super::*;
    use crate::memory::pages::{Pages, Writer};
    use crate::memory::pool::BigPool;
    use crate::memory::processes::Process;
    use crate::memory::ranges::{Range, Ranges};
    use crate::memory::scan::{FileUse, OwnerUse};
    use crate::memory::snapshot::Snapshot;

    #[test]
    fn the_nth_selected_page() {
        for (len, step) in [(1usize, 1usize), (64, 1), (1000, 7), (300_000, 3), (300_000, 4099), (500, 501)] {
            let wanted: Vec<usize> = (0..len).filter(|at| at % step == step - 1).collect();
            let selection = Selection::new(len, |first, bits| {
                for at in 0..bits.len() * 64 {
                    let index = first + at;
                    bits[at / 64] |= u64::from(index < len && index % step == step - 1) << (at % 64);
                }
            });
            assert_eq!(selection.count, wanted.len());
            for (n, &index) in wanted.iter().enumerate() {
                assert_eq!(selection.nth(n), Some(index));
                assert_eq!(selection.position(index), Some(n));
            }
            assert_eq!(selection.nth(wanted.len()), None);
        }
        assert_eq!(Selection::new(0, |_, _| {}).nth(0), None);
    }

    fn files() -> Files {
        let page = |usage, list, owner, value| Page { usage, list, priority: 5, image: false, owner, value };
        let pages = [
            Page::default(),
            Page { image: true, ..page(usage::MAPPED_FILE, list::STANDBY, 0, 0x99B3) },
            page(usage::METAFILE, list::ACTIVE, 1, 8),
            page(usage::PROCESS_PRIVATE, list::ACTIVE, 1, 0x101C_0202_F000),
            page(usage::PAGE_TABLE, list::ACTIVE, 0, 0xFFFF_F97C_BDEF_5000),
            page(usage::PAGED_POOL, list::ACTIVE, 0, 0xFFFF_C38A_ADC0_6000),
            page(10, list::ACTIVE, 0, 0),
        ];
        let mut records = vec![0; pages.len() + 1];
        let mut writer = Writer::new(0, &mut records[..pages.len()]);
        pages.iter().enumerate().for_each(|(at, page)| writer.set(at, page));
        assert!(writer.into_side_list().is_empty());
        records[pages.len()] = 15;

        let ranges = Arc::new(Ranges::new([Range { first: 1, pages: 8 }]));
        let mut snapshot = Snapshot { ranges, ..Snapshot::default() };
        snapshot.scan.pages = Pages::new(records, vec![]);
        snapshot.scan.files = vec![FileUse::default(); 2];
        snapshot.scan.owners = vec![OwnerUse::default(); 2];
        snapshot.processes = vec![Process::default(), Process { pid: 32532, session: 1, name: "notepad.exe".into() }];
        let tag = u32::from_le_bytes(*b"Ntff").into();
        snapshot.pool = BigPool::parse(&[1, 0xFFFF_C38A_ADC0_6000, 0x1000, tag]);
        let names = [r"C:\program.exe", r"C:\$mft"].map(Into::into).to_vec();
        Files { snapshot: Arc::new(snapshot), names: Arc::new(names) }
    }

    fn lines(filter: Option<(Field, &str)>) -> Vec<String> {
        let table = PhysicalPages::new(files(), filter);
        (0..table.rows())
            .map(|row| (0..10).map(|column| cell(&table, row, column)).collect::<Vec<_>>().join("|"))
            .collect()
    }

    #[test]
    fn rows_read_like_rammaps() {
        assert_eq!(
            lines(None),
            [
                "0x1000|Zero|Unused|0||||||",
                r"0x2000|Standby|Mapped File|5|Yes|0x1336600|C:\program.exe|||",
                r"0x3000|Active|Metafile|5||0x1000|C:\$mft|||",
                "0x4000|Active|Process Private|5||||notepad.exe (32532)|0x101C0202F000|",
                "0x5000|Active|Page Table|5|||||0xFFFFF97CBDEF5000|",
                "0x6000|Active|Paged Pool|5|||||0xFFFFC38AADC06000|Ntff",
                "0x7000|Active|Driver Locked|5||||||",
                "0x8000|||||||||",
            ]
        );
    }

    #[test]
    fn each_field_filters() {
        let first = |field, value: &str| -> Vec<String> {
            lines(Some((field, value))).iter().map(|line| line.split('|').next().unwrap().to_owned()).collect()
        };
        assert_eq!(first(Field::FileName, r"c:\PROGRAM.exe"), ["0x2000"]);
        assert_eq!(first(Field::Image, "Image"), ["0x2000"]);
        assert_eq!(first(Field::Image, "Not Image").len(), 6);
        assert_eq!(first(Field::List, "Standby"), ["0x2000"]);
        assert_eq!(first(Field::Offset, "0x1336600"), ["0x2000"]);
        assert_eq!(first(Field::PoolTag, "Ntff"), ["0x6000"]);
        assert_eq!(first(Field::Priority, "0"), ["0x1000"]);
        assert_eq!(first(Field::Process, "notepad.exe (32532)"), ["0x4000"]);
        assert_eq!(first(Field::Use, "Page Table"), ["0x5000"]);
        assert_eq!(first(Field::VirtualAddress, "0x101C0202F000"), ["0x4000"]);
        assert_eq!(first(Field::VirtualAddress, " 101c0202fabc "), ["0x4000"]);
        for (field, _) in Field::ALL {
            assert!(first(field, "").is_empty());
            assert!(first(field, "no such value").is_empty());
        }
    }

    #[test]
    fn every_choice_finds_what_it_names() {
        let files = files();
        assert_eq!(Field::FileName.choices(&files), [r"C:\$mft", r"C:\program.exe"]);
        assert_eq!(Field::Process.choices(&files), ["notepad.exe (32532)"]);
        assert_eq!(Field::List.choices(&files)[..3], ["Active", "Bad", "Free"]);
        assert!(Field::Offset.choices(&files).is_empty());
        for field in [Field::FileName, Field::Image, Field::PoolTag, Field::Process] {
            for choice in field.choices(&files) {
                assert!(!lines(Some((field, &choice))).is_empty(), "{choice}");
            }
        }
    }
}
