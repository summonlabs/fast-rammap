//! One reading of the whole of memory, and the order in which its parts are read.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use super::list;
use super::names;
use super::pool::BigPool;
use super::processes::{self, Process};
use super::ranges::Ranges;
use super::scan::{self, Scan};
use crate::sys::bytes_of;
use crate::sys::nt::{self, Status, Superfetch, System};

/// Priorities a page can have, 0 to 7.
pub const PRIORITIES: usize = 8;

/// The totals Windows keeps itself. Reading them is one call that takes microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    /// Pages by list code. Active also holds pages in transition here.
    pub lists: [u64; list::COUNT],
    /// Standby pages by priority.
    pub standby: [u64; PRIORITIES],
    /// Standby pages taken for another use since Windows started, by priority.
    pub repurposed: [u64; PRIORITIES],
}

/// Words in the kernel's answer: five lists, standby and repurposed by priority, and one more.
const LIST_WORDS: usize = 22;

impl Totals {
    fn new(answer: &[u64; LIST_WORDS], ranges: &Ranges) -> Self {
        let &[zeroed, free, modified, modified_no_write, bad, ref rest @ ..] = answer;
        let mut out = Self::default();
        out.standby.copy_from_slice(&rest[..PRIORITIES]);
        out.repurposed.copy_from_slice(&rest[PRIORITIES..2 * PRIORITIES]);
        for (list, pages) in [
            (list::ZEROED, zeroed),
            (list::FREE, free),
            (list::STANDBY, out.standby.iter().sum()),
            (list::MODIFIED, modified),
            (list::MODIFIED_NO_WRITE, modified_no_write),
            (list::BAD, bad),
        ] {
            out.lists[list as usize] = pages;
        }
        // Windows does not count active pages; they are whatever is on no other list.
        out.lists[list::ACTIVE as usize] = ranges.total().saturating_sub(out.lists.iter().sum());
        out
    }
}

/// Everything the window shows, apart from file names.
#[derive(Default)]
pub struct Snapshot {
    pub totals: Totals,
    pub ranges: Arc<Ranges>,
    pub scan: Scan,
    /// By owner number, then the processes that own no pages.
    pub processes: Vec<Process>,
    pub pool: BigPool,
}

/// File names by file number. A name is empty if Windows does not know the file.
pub type Names = Vec<Box<str>>;

/// What [`read`] hands over as soon as it is known.
pub enum Stage {
    Totals(Totals, Arc<Ranges>),
    Counted(Arc<Snapshot>),
    /// With the time the whole reading took.
    Named(Arc<Names>, Duration),
}

/// Reads this PC's memory and passes each stage to `deliver` when it is ready.
pub fn read(mut deliver: impl FnMut(Stage)) -> Result<(), Status> {
    let start = Instant::now();
    let ranges = Arc::new(read_ranges()?);
    if ranges.total() > u64::from(u32::MAX) {
        return Err(Status::TOO_MUCH_MEMORY);
    }
    let totals = read_totals(&ranges)?;
    deliver(Stage::Totals(totals, Arc::clone(&ranges)));

    let threads = thread::available_parallelism().map_or(4, usize::from);
    thread::scope(|scope| {
        // The three tables below are independent of the pages, so they are read meanwhile.
        let log = scope.spawn(nt::file_name_log);
        let others = scope.spawn(|| (read_processes(), read_pool()));

        let bad_pages = totals.lists[list::BAD as usize];
        let scan = scan::scan(&ranges, bad_pages, threads, &|request| {
            nt::superfetch(Superfetch::Pages, request).map_err(|refusal| refusal.status)
        })?;
        let (processes, pool) = others.join().unwrap_or_default();
        let processes = processes::in_key_order(scan.owners.iter().map(|owner| owner.key), processes);
        let snapshot = Arc::new(Snapshot { totals, ranges: Arc::clone(&ranges), scan, processes, pool });
        deliver(Stage::Counted(Arc::clone(&snapshot)));

        let log = log.join().unwrap_or(Err(Status::BAD_DATA)).unwrap_or_default();
        let keys: Vec<u64> = snapshot.scan.files.iter().map(|file| file.key).collect();
        let names = names::resolve(bytes_of(&log), &keys, &nt::drive_letters());
        deliver(Stage::Named(Arc::new(names), start.elapsed()));
        Ok(())
    })
}

fn read_ranges() -> Result<Ranges, Status> {
    let ask = |version: u64| {
        nt::grow(64, |buffer| {
            buffer[0] = version;
            nt::superfetch(Superfetch::PhysicalRanges, buffer)
        })
    };
    // Older versions of Windows 10 only know version 1.
    let ranges = Ranges::parse(bytes_of(&ask(2).or_else(|_| ask(1))?));
    if ranges.total() == 0 { Err(Status::BAD_DATA) } else { Ok(ranges) }
}

fn read_totals(ranges: &Ranges) -> Result<Totals, Status> {
    let mut answer = [0; LIST_WORDS];
    nt::system(System::MemoryLists, &mut answer).map_err(|refusal| refusal.status)?;
    Ok(Totals::new(&answer, ranges))
}

/// Without this table the pages can still be counted, so a refusal just leaves names out.
fn read_processes() -> Vec<(u64, Process)> {
    const VERSION: u64 = 8;
    let answer = nt::grow(8192, |buffer| {
        buffer[0] = VERSION;
        nt::superfetch(Superfetch::Processes, buffer)
    });
    let mut processes = processes::parse(bytes_of(&answer.unwrap_or_default()));
    processes::use_full_names(&mut processes, nt::process_names());
    processes
}

fn read_pool() -> BigPool {
    BigPool::parse(&nt::grow(1 << 18, |buffer| nt::system(System::BigPool, buffer)).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::ranges::Range;

    #[test]
    fn active_is_what_is_left() {
        let mut answer = [0; LIST_WORDS];
        answer[..5].copy_from_slice(&[100, 20, 30, 4, 1]);
        answer[5..13].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        answer[13..21].copy_from_slice(&[10, 20, 30, 40, 50, 60, 70, 80]);
        let ranges = Ranges::new([Range { first: 1, pages: 1000 }]);
        let totals = Totals::new(&answer, &ranges);
        assert_eq!(totals.lists, [100, 20, 36, 30, 4, 1, 1000 - 191, 0]);
        assert_eq!(totals.standby[7], 8);
        assert_eq!(totals.repurposed[7], 80);
        assert_eq!(Totals::new(&answer, &Ranges::default()).lists[list::ACTIVE as usize], 0);
    }
}
