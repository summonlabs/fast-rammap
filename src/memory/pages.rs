//! One record per page of physical memory, packed into 8 bytes.
//!
//! ```text
//! bits  0-3   what the page is used for (15 = look in the side list)
//! bits  4-6   which list it is on
//! bits  7-9   priority
//! bit  10     part of an executable image
//! bits 11-63  file pages:          21-bit file number, 32-bit offset in 512-byte steps
//!             pages with an owner: 14-bit owner number, 39-bit virtual page number
//!             everything else:     virtual address without its last 3 bits
//! ```
//!
//! A page that does not survive the round trip through this format goes in a side list with
//! nothing dropped. On a 64 GB PC that is about 4 pages out of 16 million.

use super::{list, usage};
use crate::parallel;

/// What is known about one page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// One of the [`usage`] codes.
    pub usage: u8,
    /// One of the [`super::list`] codes.
    pub list: u8,
    pub priority: u8,
    /// The page belongs to an executable or DLL.
    pub image: bool,
    /// File number for file pages, owner number for process pages, 0 for none.
    pub owner: u32,
    /// Offset in 512-byte steps for file pages, virtual address for all others.
    pub value: u64,
}

impl Page {
    /// Stands for a page Windows gave no answer about. Its use and list have no name.
    pub const UNREAD: Self =
        Self { usage: ELSEWHERE as u8, list: list::COUNT as u8, priority: 0, image: false, owner: 0, value: 0 };
}

/// The use code that means the record is in the side list.
const ELSEWHERE: u64 = 15;

const FILE_BITS: u32 = 21;
const OWNER_BITS: u32 = 14;
const ADDRESS_BITS: u32 = 64 - 11 - OWNER_BITS;

/// Bytes in one step of a file offset.
pub const OFFSET_STEP: u64 = 512;

pub fn is_file(usage: u8) -> bool {
    matches!(usage, usage::MAPPED_FILE | usage::METAFILE)
}

pub fn has_owner(usage: u8) -> bool {
    matches!(usage, usage::PROCESS_PRIVATE | usage::PAGE_TABLE | usage::PROCESS_KERNEL)
}

/// Fills the bits above `bits` with copies of the top bit, as x64 does for kernel addresses.
fn sign_extend(value: u64, bits: u32) -> u64 {
    let shift = 64 - bits;
    (((value << shift) as i64) >> shift) as u64
}

fn pack(page: &Page) -> Option<u64> {
    let owner = u64::from(page.owner);
    let payload = if is_file(page.usage) {
        owner | (page.value << FILE_BITS)
    } else if has_owner(page.usage) {
        owner | ((page.value >> 12) << OWNER_BITS)
    } else {
        page.value >> 3
    };
    let packed = u64::from(page.usage)
        | u64::from(page.list) << 4
        | u64::from(page.priority) << 7
        | u64::from(page.image) << 10
        | payload << 11;
    // Whatever did not fit makes this comparison fail, so a wrong record can never be stored.
    (u64::from(page.usage) < ELSEWHERE && unpack(packed) == *page).then_some(packed)
}

fn unpack(packed: u64) -> Page {
    let usage = (packed & 15) as u8;
    let payload = packed >> 11;
    let (owner, value) = if is_file(usage) {
        (payload & ((1 << FILE_BITS) - 1), payload >> FILE_BITS)
    } else if has_owner(usage) {
        (payload & ((1 << OWNER_BITS) - 1), sign_extend(payload >> OWNER_BITS, ADDRESS_BITS) << 12)
    } else {
        (0, sign_extend(payload, 53) << 3)
    };
    Page {
        usage,
        list: (packed >> 4 & 7) as u8,
        priority: (packed >> 7 & 7) as u8,
        image: packed >> 10 & 1 != 0,
        owner: owner as u32,
        value,
    }
}

/// Records for a run of pages, written by one thread.
pub struct Writer<'a> {
    first: u32,
    records: &'a mut [u64],
    side: Vec<(u32, Page)>,
}

impl<'a> Writer<'a> {
    pub fn new(first: u32, records: &'a mut [u64]) -> Self {
        Self { first, records, side: Vec::new() }
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Stores page number `at` of this run.
    pub fn set(&mut self, at: usize, page: &Page) {
        self.records[at] = pack(page).unwrap_or_else(|| {
            self.side.push((self.first + at as u32, *page));
            ELSEWHERE
        });
    }

    /// Marks the whole run as pages Windows gave no answer about.
    pub fn set_all_unread(&mut self) {
        self.records.fill(ELSEWHERE);
    }

    pub fn into_side_list(self) -> Vec<(u32, Page)> {
        self.side
    }
}

/// Every page of physical memory, by page index.
#[derive(Default)]
pub struct Pages {
    records: Vec<u64>,
    /// The few pages that do not fit in 8 bytes, sorted by index.
    side: Vec<(u32, Page)>,
}

impl Pages {
    pub fn new(records: Vec<u64>, mut side: Vec<(u32, Page)>) -> Self {
        side.sort_unstable_by_key(|&(index, _)| index);
        Self { records, side }
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Pages kept in the side list.
    pub fn side(&self) -> &[(u32, Page)] {
        &self.side
    }

    pub fn records(&self) -> &[u64] {
        &self.records
    }

    pub fn get(&self, index: usize) -> Option<Page> {
        self.records.get(index).map(|&record| self.resolve(index, record))
    }

    /// The pages from `first` on, up to `count` of them.
    pub fn run(&self, first: usize, count: usize) -> impl Iterator<Item = Page> + '_ {
        let end = first.saturating_add(count).min(self.records.len());
        let first = first.min(end);
        self.records[first..end].iter().enumerate().map(move |(i, &record)| self.resolve(first + i, record))
    }

    /// The pages of each of these files, by index.
    pub fn of_files(&self, files: &[u32]) -> Vec<Vec<u32>> {
        const PART: usize = 1 << 18;
        let mut out = vec![Vec::new(); files.len()];
        if files.is_empty() {
            return out;
        }
        let parts = parallel::map(self.records.len(), PART, |range| {
            let mut found = vec![Vec::new(); files.len()];
            for index in range {
                let record = self.records[index];
                // Most pages belong to no file, and this rejects them without unpacking them.
                let usage = (record & 15) as u8;
                if !is_file(usage) && record & 15 != ELSEWHERE {
                    continue;
                }
                let page = self.resolve(index, record);
                if let Some(at) = files.iter().position(|&file| is_file(page.usage) && file == page.owner) {
                    found[at].push(index as u32);
                }
            }
            found
        });
        for part in parts {
            out.iter_mut().zip(part).for_each(|(all, part)| all.extend(part));
        }
        out
    }

    fn resolve(&self, index: usize, record: u64) -> Page {
        if record & 15 != ELSEWHERE {
            return unpack(record);
        }
        match self.side.binary_search_by_key(&(index as u32), |&(i, _)| i) {
            Ok(at) => self.side[at].1,
            Err(_) => Page::UNREAD,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(usage: u8, owner: u32, value: u64) -> Page {
        Page { usage, list: list::ACTIVE, priority: 5, image: false, owner, value }
    }

    fn round_trip(p: Page) -> bool {
        let mut records = [0u64; 3];
        let mut w = Writer::new(7, &mut records);
        w.set(1, &p);
        let side = w.into_side_list();
        let fits = side.is_empty();
        let pages = Pages::new([vec![0; 7], records.to_vec()].concat(), side);
        assert_eq!(pages.get(8), Some(p), "{p:x?}");
        assert_eq!(pages.get(7), Some(Page::default()));
        assert_eq!(pages.run(8, 100).next(), Some(p));
        fits
    }

    #[test]
    fn everything_seen_on_a_real_pc_fits_in_8_bytes() {
        assert!(round_trip(Page::default()));
        assert!(round_trip(page(usage::PROCESS_PRIVATE, 5, 0x7FFF_FF99_A000)));
        assert!(round_trip(page(usage::PAGE_TABLE, 0, 0xFFFF_F97C_BDEF_6000)));
        assert!(round_trip(page(usage::PROCESS_KERNEL, 285, 0xFFFF_FF36_4000_0000)));
        assert!(round_trip(page(usage::NONPAGED_POOL, 0, 0xFFFF_F7BD_4000_F000)));
        assert!(round_trip(page(2, 0, 0xFFFF_C38B_AD3A_1820)));
        assert!(round_trip(page(10, 0, 0)));
        assert!(round_trip(Page { image: true, list: 2, priority: 7, ..page(usage::MAPPED_FILE, 12_000, 0xF4E3) }));
        assert!(round_trip(page(usage::METAFILE, (1 << 21) - 1, u64::from(u32::MAX))));
    }

    #[test]
    fn whatever_does_not_fit_is_kept_whole() {
        assert!(!round_trip(page(usage::MAPPED_FILE, 1 << 21, 0)));
        assert!(!round_trip(page(usage::METAFILE, 3, 1 << 32)));
        assert!(!round_trip(page(usage::PROCESS_PRIVATE, 1 << 14, 0x1000)));
        assert!(!round_trip(page(usage::PROCESS_PRIVATE, 1, 0x1001)));
        assert!(!round_trip(page(usage::PROCESS_PRIVATE, 1, 0x00FF_0000_0000_0000)));
        assert!(!round_trip(page(2, 0, 0xFFFF_C38A_9C25_1F99)));
        assert!(!round_trip(page(5, 0, 0xFF00_0000_0000_0000)));
        assert!(!round_trip(page(15, 9, 0x1234)));
        assert!(!round_trip(page(6, 9, 0x1000)));
        assert!(!round_trip(Page {
            usage: 200,
            list: 99,
            priority: 77,
            image: true,
            owner: u32::MAX,
            value: u64::MAX
        }));
    }

    #[test]
    fn pages_are_found_by_file() {
        let mut records = vec![0; 100];
        let mut writer = Writer::new(0, &mut records);
        writer.set(3, &page(usage::MAPPED_FILE, 7, 8));
        writer.set(4, &page(usage::PROCESS_PRIVATE, 7, 0x1000));
        writer.set(50, &page(usage::METAFILE, 9, 8));
        writer.set(98, &page(usage::MAPPED_FILE, 7, 1 << 40));
        let side = writer.into_side_list();
        assert_eq!(side.len(), 1);
        let pages = Pages::new(records, side);
        assert_eq!(pages.of_files(&[9, 1, 7]), [vec![50], vec![], vec![3, 98]]);
        assert!(pages.of_files(&[]).is_empty());
    }

    #[test]
    fn random_pages_survive() {
        let mut seed = 0x0123_4567_89AB_CDEF_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..200_000 {
            let (a, b, c) = (next(), next(), next());
            round_trip(Page {
                usage: (a & 15) as u8,
                list: (a >> 4 & 7) as u8,
                priority: (a >> 7 & 7) as u8,
                image: a >> 10 & 1 != 0,
                owner: (b >> (a >> 11 & 63)) as u32,
                value: c >> (a >> 17 & 63),
            });
        }
    }

    #[test]
    fn out_of_range_is_none() {
        let pages = Pages::new(vec![0; 4], vec![]);
        assert_eq!(pages.get(4), None);
        assert_eq!(pages.run(4, 1).count(), 0);
        assert_eq!(pages.run(9, 5).count(), 0);
        assert_eq!(pages.run(2, usize::MAX).count(), 2);
        // A record that points to the side list when there is nothing there.
        assert_eq!(Pages::new(vec![ELSEWHERE], vec![]).get(0), Some(Page::UNREAD));
    }
}
