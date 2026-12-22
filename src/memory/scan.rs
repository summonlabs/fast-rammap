//! Reads the state of every page of physical memory, in batches, from several threads.
//!
//! Each thread keeps its own counters and they are added up at the end, so the threads only meet
//! to pick up the next batch and to number a file or process none of them has seen before.

use std::sync::{Mutex, PoisonError};
use std::thread;

use super::pages::{self, Page, Pages, Writer};
use super::processes::KEY_MASK;
use super::ranges::Ranges;
use super::{KeyMap, list, row, usage, use_row};
use crate::sys::nt::Status;

/// Pages asked about in one call. Calls of 4K to 16K pages were the fastest when measured.
const BATCH: usize = 16 * 1024;

/// The request is 24 words of header, with a version and a count, and then 3 words a page:
/// identity, page number and address. Windows fills in the first and the last.
const HEADER: usize = 24;
const ENTRY: usize = 3;
const VERSION: u64 = 1;

/// Pages by row of the Use Counts tab and by list.
pub type Counts = [[u64; list::COUNT]; row::COUNT];

/// How many pages a file has in memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileUse {
    /// Windows' key for the file, which is what its name is looked up by.
    pub key: u64,
    pub lists: [u32; list::COUNT],
    /// One of the file system's own files, such as a directory or `$Mft`.
    pub metafile: bool,
}

impl FileUse {
    pub fn total(&self) -> u64 {
        self.lists.iter().map(|&pages| u64::from(pages)).sum()
    }
}

/// How many pages a process has in memory, not counting files and shared memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnerUse {
    pub key: u64,
    pub private: [u32; list::COUNT],
    pub page_table: u32,
}

#[derive(Default)]
pub struct Scan {
    pub pages: Pages,
    pub counts: Counts,
    /// By file number.
    pub files: Vec<FileUse>,
    /// By owner number. Number 0 stands for the kernel.
    pub owners: Vec<OwnerUse>,
    /// Pages Windows gave no answer for. They are in none of the counts.
    pub unread: u64,
}

/// Asks Windows to fill in a page request.
pub type Query<'a> = &'a (dyn Fn(&mut [u64]) -> Result<(), Status> + Sync);

/// Reads all pages in `ranges`. Fails only if Windows answers none of the requests.
///
/// `bad_pages` is Windows' own count of faulty pages. About 14,000 healthy pages are marked bad
/// at any moment as well: they are free, but set aside from the free list. Those count as Free.
pub fn scan(ranges: &Ranges, bad_pages: u64, threads: usize, query: Query) -> Result<Scan, Status> {
    let mut records = vec![0u64; ranges.total() as usize];
    let files = Numbers::default();
    let owners = Numbers::default();
    owners.number(0);

    let workers = {
        let batches = Mutex::new(records.chunks_mut(BATCH).enumerate());
        let work = || {
            let next = || batches.lock().unwrap_or_else(PoisonError::into_inner).next();
            let mut worker = Worker::new(&files, &owners, bad_pages > 0);
            while let Some((batch, records)) = next() {
                worker.read(batch * BATCH, records, ranges, query);
            }
            worker
        };
        thread::scope(|scope| {
            // This thread works too, so the scan still finishes if no other one can be started.
            let helpers: Vec<_> =
                (1..threads).map_while(|_| thread::Builder::new().spawn_scoped(scope, work).ok()).collect();
            let mut workers = vec![work()];
            for helper in helpers {
                workers.push(helper.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
            }
            workers
        })
    };

    let mut out = Scan::default();
    let (mut file_pages, mut owner_pages, mut side) = (Vec::new(), Vec::new(), Vec::new());
    let mut refused = None;
    for worker in workers {
        for (total, row) in out.counts.iter_mut().zip(worker.counts) {
            total.iter_mut().zip(row).for_each(|(total, pages)| *total += pages);
        }
        add(&mut file_pages, worker.files.pages);
        add(&mut owner_pages, worker.owners.pages);
        side.extend(worker.side);
        out.unread += worker.unread;
        refused = refused.or(worker.refused);
    }
    if let Some(status) = refused.filter(|_| out.unread == ranges.total()) {
        return Err(status);
    }

    let unused = &mut out.counts[row::UNUSED];
    let set_aside = unused[list::BAD as usize].saturating_sub(bad_pages);
    unused[list::BAD as usize] -= set_aside;
    unused[list::FREE as usize] += set_aside;

    let split = |pages: PagesByList| {
        let [lists @ .., other] = pages;
        (lists, other)
    };
    let numbered = |keys: Numbers, mut pages: Vec<PagesByList>| {
        let keys = keys.into_keys();
        pages.resize(keys.len(), PagesByList::default());
        keys.into_iter().zip(pages)
    };
    out.files = numbered(files, file_pages)
        .map(|(key, pages)| {
            let (lists, metafile) = split(pages);
            FileUse { key, lists, metafile: metafile > 0 }
        })
        .collect();
    out.owners = numbered(owners, owner_pages)
        .map(|(key, pages)| {
            let (private, page_table) = split(pages);
            OwnerUse { key, private, page_table }
        })
        .collect();
    out.pages = Pages::new(records, side);
    Ok(out)
}

/// Pages by list, then one more count: pages of file system data for a file, page tables for a
/// process.
type PagesByList = [u32; list::COUNT + 1];
const EXTRA: usize = list::COUNT;

fn add(totals: &mut Vec<PagesByList>, more: Vec<PagesByList>) {
    if totals.len() < more.len() {
        totals.resize(more.len(), PagesByList::default());
    }
    for (total, more) in totals.iter_mut().zip(more) {
        total.iter_mut().zip(more).for_each(|(total, pages)| *total += pages);
    }
}

struct Worker<'a> {
    files: Tracker<'a>,
    owners: Tracker<'a>,
    counts: Counts,
    side: Vec<(u32, Page)>,
    unread: u64,
    refused: Option<Status>,
    request: Vec<u64>,
    /// Windows knows of faulty pages, so one marked bad may really be.
    has_bad_pages: bool,
}

impl<'a> Worker<'a> {
    fn new(files: &'a Numbers, owners: &'a Numbers, has_bad_pages: bool) -> Self {
        Self {
            has_bad_pages,
            files: Tracker::new(files),
            owners: Tracker::new(owners),
            counts: Counts::default(),
            side: Vec::new(),
            unread: 0,
            refused: None,
            request: vec![0; HEADER + BATCH * ENTRY],
        }
    }

    /// Reads the pages from index `first` on, one for each of `records`.
    fn read(&mut self, first: usize, records: &mut [u64], ranges: &Ranges, query: Query) {
        let mut request = std::mem::take(&mut self.request);
        let used = &mut request[..HEADER + records.len() * ENTRY];
        used[..HEADER].fill(0);
        used[0] = VERSION;
        used[1] = records.len() as u64;
        let (entries, _) = used[HEADER..].as_chunks_mut::<ENTRY>();
        for (entry, number) in entries.iter_mut().zip(ranges.page_numbers(first as u64)) {
            *entry = [0, number, 0];
        }

        let mut writer = Writer::new(first as u32, records);
        match query(used) {
            Ok(()) => {
                let (entries, _) = used[HEADER..].as_chunks::<ENTRY>();
                for (at, &[identity, _, address]) in entries.iter().enumerate() {
                    writer.set(at, &self.page(identity, address));
                }
            }
            Err(status) => {
                self.unread += writer.len() as u64;
                self.refused = Some(status);
                writer.set_all_unread();
            }
        }
        self.side.extend(writer.into_side_list());
        self.request = request;
    }

    /// Counts one page and turns what Windows says about it into a record.
    ///
    /// ```text
    /// identity: bits 0-3 use, 4-6 list, 9-56 owner key or file offset, 57-59 priority
    /// address:  virtual address, or for file pages the file's key with flags in the last 3 bits
    /// ```
    fn page(&mut self, identity: u64, address: u64) -> Page {
        const IMAGE_FLAG: u64 = 1;
        const FLAGS: u64 = 7;

        let usage = (identity & 15) as u8;
        let list = match (identity >> 4 & 7) as u8 {
            list::BAD if !self.has_bad_pages => list::FREE,
            list => list,
        };
        let detail = identity >> 9 & KEY_MASK;
        let row = use_row(usage, list);
        self.counts[row][list as usize] += 1;
        if row == row::UNUSED && matches!(list, list::ZEROED | list::FREE | list::BAD) {
            return Page { list, ..Page::default() };
        }

        let mut page =
            Page { usage, list, priority: (identity >> 57 & 7) as u8, image: false, owner: 0, value: address };
        if pages::is_file(usage) {
            let (number, pages) = self.files.track(address & !FLAGS);
            pages[list as usize] += 1;
            pages[EXTRA] += u32::from(usage == usage::METAFILE);
            page.image = address & IMAGE_FLAG != 0;
            page.owner = number;
            page.value = detail;
        } else if pages::has_owner(usage) {
            let (number, pages) = self.owners.track(detail);
            match usage {
                usage::PROCESS_PRIVATE => pages[list as usize] += 1,
                usage::PAGE_TABLE => pages[EXTRA] += 1,
                _ => {}
            }
            page.owner = number;
        }
        page
    }
}

/// Numbers keys 0, 1, 2… in the order they are first seen by any thread.
#[derive(Default)]
struct Numbers(Mutex<(KeyMap<u32>, Vec<u64>)>);

impl Numbers {
    fn number(&self, key: u64) -> u32 {
        let mut guard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (numbers, keys) = &mut *guard;
        *numbers.entry(key).or_insert_with(|| {
            keys.push(key);
            keys.len() as u32 - 1
        })
    }

    fn into_keys(self) -> Vec<u64> {
        self.0.into_inner().unwrap_or_else(PoisonError::into_inner).1
    }
}

/// One thread's copy of the numbers it has met, and its page counts by number.
struct Tracker<'a> {
    shared: &'a Numbers,
    known: KeyMap<u32>,
    latest: Option<(u64, u32)>,
    pages: Vec<PagesByList>,
}

impl<'a> Tracker<'a> {
    fn new(shared: &'a Numbers) -> Self {
        Self { shared, known: KeyMap::default(), latest: None, pages: Vec::new() }
    }

    fn track(&mut self, key: u64) -> (u32, &mut PagesByList) {
        let number = match self.latest {
            Some((latest, number)) if latest == key => number,
            _ => *self.known.entry(key).or_insert_with(|| self.shared.number(key)),
        };
        self.latest = Some((key, number));
        let at = number as usize;
        if self.pages.len() <= at {
            self.pages.resize(at + 1, PagesByList::default());
        }
        (number, &mut self.pages[at])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::ranges::Range;

    const PAGES: u64 = 3 * BATCH as u64 + 777;

    fn ranges() -> Ranges {
        Ranges::new([
            Range { first: 1, pages: 159 },
            Range { first: 0x100, pages: BATCH as u64 + 5 },
            Range { first: 0x10_0000, pages: PAGES - 159 - BATCH as u64 - 5 },
        ])
    }

    /// A made-up PC: what Windows would say about the page with this number.
    fn answer(number: u64) -> (u64, u64) {
        let list = |list: u8| u64::from(list) << 4;
        let detail = |detail: u64| detail << 9;
        match number % 8 {
            0 | 1 => (0, 0),
            2 => (list(list::ACTIVE) | detail(4 * (number % 50)) | 5 << 57, 0x7FFF_0000_0000 + number * 4096),
            3 => (1 | list(list::STANDBY) | detail(number), (0xFFFF_C000_0000_0000 + number % 300 * 64) | 1),
            4 => (8 | list(list::MODIFIED) | detail(number), 0xFFFF_C100_0000_0000 + number % 20 * 64),
            5 => (3 | list(list::ACTIVE) | detail(4 * (number % 50)), 0xFFFF_F900_0000_0000 + number * 4096),
            6 => (list(list::BAD), 0),
            _ => (2 | list(list::ACTIVE), 0xFFFF_C38A_9C25_1F99 + number * 8),
        }
    }

    fn fill(request: &mut [u64]) -> Result<(), Status> {
        assert_eq!((request[0], request[1] as usize), (VERSION, (request.len() - HEADER) / ENTRY));
        for entry in request[HEADER..].chunks_exact_mut(ENTRY) {
            (entry[0], entry[2]) = answer(entry[1]);
        }
        Ok(())
    }

    #[test]
    fn counts_and_records_match_a_simple_loop() {
        for threads in [1, 2, 7] {
            let ranges = ranges();
            let scan = scan(&ranges, 0, threads, &fill).ok().unwrap();
            assert_eq!((scan.pages.len() as u64, scan.unread), (PAGES, 0));

            let mut counts = Counts::default();
            let mut files: KeyMap<[u32; 8]> = KeyMap::default();
            let mut owners: KeyMap<(u32, u32)> = KeyMap::default();
            for (index, number) in ranges.page_numbers(0).enumerate() {
                let (identity, address) = answer(number);
                let (usage, list) = ((identity & 15) as u8, (identity >> 4 & 7) as u8);
                let list = if list == list::BAD { list::FREE } else { list };
                counts[use_row(usage, list)][list as usize] += 1;
                let page = scan.pages.get(index).unwrap();
                assert_eq!((page.usage, page.list), (usage, list));
                match usage {
                    1 | 8 => {
                        assert_eq!(scan.files[page.owner as usize].key, address & !7);
                        assert_eq!((page.value, page.image), (number, address & 1 != 0));
                        files.entry(address & !7).or_default()[list as usize] += 1;
                    }
                    0 | 3 if list == list::ACTIVE => {
                        let key = 4 * (number % 50);
                        assert_eq!((scan.owners[page.owner as usize].key, page.value), (key, address));
                        assert_eq!(u64::from(page.priority), identity >> 57 & 7);
                        let owner = owners.entry(key).or_default();
                        if usage == 0 { owner.0 += 1 } else { owner.1 += 1 }
                    }
                    _ => assert_eq!((page.owner, page.value), (0, address)),
                }
            }
            assert_eq!(scan.counts, counts);
            assert_eq!(scan.files.len(), files.len());
            for file in &scan.files {
                assert_eq!(file.lists, files[&file.key]);
                assert_eq!(file.metafile, file.key >= 0xFFFF_C100_0000_0000);
            }
            assert_eq!(scan.owners[0].key, 0);
            assert_eq!(scan.owners.len(), owners.len());
            for owner in &scan.owners {
                assert_eq!((owner.private[list::ACTIVE as usize], owner.page_table), owners[&owner.key]);
            }
        }
    }

    #[test]
    fn a_refused_batch_is_reported_and_left_out() {
        let refuse_low = |request: &mut [u64]| {
            if request[HEADER + 1] == 1 { Err(Status::BAD_DATA) } else { fill(request) }
        };
        let scan = scan(&ranges(), 0, 3, &refuse_low).ok().unwrap();
        assert_eq!(scan.unread, BATCH as u64);
        assert_eq!(scan.counts.iter().flatten().sum::<u64>(), PAGES - BATCH as u64);
        assert_eq!(scan.pages.get(5), Some(Page::UNREAD));
        assert_ne!(scan.pages.get(BATCH), Some(Page::UNREAD));
    }

    #[test]
    fn nothing_readable_is_an_error() {
        let result = scan(&ranges(), 0, 4, &|_: &mut [u64]| Err(Status::BAD_DATA));
        assert_eq!(result.err(), Some(Status::BAD_DATA));
        assert!(scan(&Ranges::default(), 0, 4, &fill).is_ok());
    }

    #[test]
    fn only_pages_windows_counts_as_bad_are_shown_as_bad() {
        let marked = ranges().page_numbers(0).filter(|number| number % 8 == 6).count() as u64;
        let unused = |bad_pages| scan(&ranges(), bad_pages, 2, &fill).ok().unwrap().counts[row::UNUSED];
        let (bad, free) = (list::BAD as usize, list::FREE as usize);
        assert_eq!((unused(0)[bad], unused(0)[free]), (0, marked));
        assert_eq!((unused(3)[bad], unused(3)[free]), (3, marked - 3));
        assert_eq!((unused(u64::MAX)[bad], unused(u64::MAX)[free]), (marked, 0));
    }
}
