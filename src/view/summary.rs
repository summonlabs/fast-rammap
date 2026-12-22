//! The four short tables: Use Counts, Processes, Priority Summary and Physical Ranges.

use std::sync::Arc;

use super::{Column, Key, Sort, Table, number, push_hex, push_size, push_size_or_blank, push_text, text};
use crate::memory::ranges::{Range, Ranges};
use crate::memory::snapshot::{PRIORITIES, Snapshot, Totals};
use crate::memory::{PAGE_SIZE, list, row};

pub const USE_COUNTS: [Column; 10] = [
    text("Usage", 114),
    number("Total", 96),
    number("Active", 96),
    number("Standby", 96),
    number("Modified", 96),
    number("Modified no-write", 144),
    number("Transition", 96),
    number("Zeroed", 96),
    number("Free", 96),
    number("Bad", 70),
];

/// The list shown in each column of Use Counts, after Usage and Total.
pub const LIST_ORDER: [u8; list::COUNT] = [
    list::ACTIVE,
    list::STANDBY,
    list::MODIFIED,
    list::MODIFIED_NO_WRITE,
    list::TRANSITION,
    list::ZEROED,
    list::FREE,
    list::BAD,
];

/// Pages by what they are used for and by list. Until the scan is done only the last row, the
/// totals Windows keeps itself, is filled in.
pub struct UseCounts {
    totals: Totals,
    snapshot: Option<Arc<Snapshot>>,
}

impl UseCounts {
    pub fn new(totals: Totals, snapshot: Option<Arc<Snapshot>>) -> Self {
        Self { totals, snapshot }
    }

    /// Pages on each list, for the bar along the top.
    pub fn by_list(&self) -> [u64; list::COUNT] {
        match &self.snapshot {
            Some(snapshot) => std::array::from_fn(|list| snapshot.scan.counts.iter().map(|lists| lists[list]).sum()),
            None => self.totals.lists,
        }
    }

    /// Pages in each row, for the bar down the side.
    pub fn by_use(&self) -> [u64; row::COUNT] {
        std::array::from_fn(|row| self.snapshot.as_ref().map_or(0, |snapshot| snapshot.scan.counts[row].iter().sum()))
    }
}

impl Table for UseCounts {
    fn rows(&self) -> usize {
        row::COUNT + 1
    }

    fn cell(&self, row: usize, column: usize, out: &mut String) {
        if column == 0 {
            out.push_str(row::NAMES.get(row).unwrap_or(&"Total"));
            return;
        }
        let lists = if row < row::COUNT {
            self.snapshot.as_ref().map_or([0; list::COUNT], |snapshot| snapshot.scan.counts[row])
        } else {
            self.by_list()
        };
        push_size_or_blank(
            out,
            match column {
                1 => lists.iter().sum(),
                _ => LIST_ORDER.get(column - 2).map_or(0, |&list| lists[list as usize]),
            },
        );
    }
}

pub const PROCESSES: [Column; 8] = [
    text("Process", 220),
    number("Session", 60),
    number("PID", 60),
    number("Private", 100),
    number("Standby", 100),
    number("Modified", 100),
    number("Page Table", 100),
    number("Total", 100),
];

/// The memory only one process uses. As in RAMMap, files and shared memory are left out.
pub struct Processes {
    snapshot: Arc<Snapshot>,
    order: Vec<usize>,
}

impl Processes {
    pub const FIRST_SORT: Sort = Sort { column: 2, descending: false };

    pub fn new(snapshot: Arc<Snapshot>, sort: Sort) -> Self {
        // Number 0 stands for the kernel, which is not a process.
        let mut order: Vec<usize> = (1..snapshot.processes.len()).collect();
        order.sort_by(|&a, &b| {
            let (left, right) = (&snapshot.processes[a], &snapshot.processes[b]);
            let ordering = match sort.column {
                0 => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
                1 => left.session.cmp(&right.session),
                2 => left.pid.cmp(&right.pid),
                column => pages(&snapshot, a, column).cmp(&pages(&snapshot, b, column)),
            };
            sort.apply(ordering).then(left.pid.cmp(&right.pid))
        });
        Self { snapshot, order }
    }
}

/// Pages of a process for one of the size columns.
fn pages(snapshot: &Snapshot, process: usize, column: usize) -> u64 {
    let Some(owned) = snapshot.scan.owners.get(process) else { return 0 };
    let on = |list: u8| u64::from(owned.private[list as usize]);
    match column {
        3 => on(list::ACTIVE) + on(list::TRANSITION),
        4 => on(list::STANDBY),
        5 => on(list::MODIFIED) + on(list::MODIFIED_NO_WRITE),
        6 => owned.page_table.into(),
        7 => (3..7).map(|column| pages(snapshot, process, column)).sum(),
        _ => 0,
    }
}

impl Table for Processes {
    fn rows(&self) -> usize {
        self.order.len()
    }

    fn cell(&self, row: usize, column: usize, out: &mut String) {
        let Some(&at) = self.order.get(row) else { return };
        let process = &self.snapshot.processes[at];
        match column {
            0 if process.name.is_empty() => out.push_str("(ended)"),
            0 => out.push_str(&process.name),
            1 => push_text(out, format_args!("{}", process.session)),
            2 => push_text(out, format_args!("{}", process.pid)),
            3..8 => push_size(out, pages(&self.snapshot, at, column)),
            _ => {}
        }
    }

    fn key(&self, row: usize) -> Option<Key> {
        self.order.get(row).map(|&at| Key::Process(self.snapshot.processes[at].pid))
    }

    fn row_of(&self, key: Key) -> Option<usize> {
        self.order.iter().position(|&at| Key::Process(self.snapshot.processes[at].pid) == key)
    }
}

pub const PRIORITY_SUMMARY: [Column; 3] = [number("Priority", 100), number("Standby", 120), number("Repurposed", 130)];

/// Standby memory by priority, and how much of it has been given to other uses since startup.
pub struct PrioritySummary(pub Totals);

impl Table for PrioritySummary {
    fn rows(&self) -> usize {
        PRIORITIES + 1
    }

    fn cell(&self, row: usize, column: usize, out: &mut String) {
        let pages = match column {
            1 => &self.0.standby,
            2 => &self.0.repurposed,
            _ if row < PRIORITIES => return push_text(out, format_args!("{row}")),
            _ => return out.push_str("Total"),
        };
        push_size(out, pages.get(row).copied().unwrap_or_else(|| pages.iter().sum()));
    }
}

pub const PHYSICAL_RANGES: [Column; 3] = [number("Start", 130), number("End", 130), number("Size", 130)];

/// Where in the physical address space there is RAM.
pub struct PhysicalRanges(pub Arc<Ranges>);

impl Table for PhysicalRanges {
    fn rows(&self) -> usize {
        self.0.list().len() + 1
    }

    fn cell(&self, row: usize, column: usize, out: &mut String) {
        match (self.0.list().get(row), column) {
            (Some(range), 0) => push_hex(out, range.first * PAGE_SIZE),
            (Some(range), 1) => push_hex(out, (range.first + range.pages) * PAGE_SIZE),
            (Some(&Range { pages, .. }), _) => push_size(out, pages),
            (None, 0) => out.push_str("Total"),
            (None, 1) => {}
            (None, _) => push_size(out, self.0.total()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::cell;
    use super::*;
    use crate::memory::processes::Process;
    use crate::memory::scan::OwnerUse;

    fn lines(table: &dyn Table, columns: usize) -> Vec<String> {
        (0..table.rows())
            .map(|row| (0..columns).map(|column| cell(table, row, column)).collect::<Vec<_>>().join("|"))
            .collect()
    }

    fn snapshot() -> Arc<Snapshot> {
        let mut snapshot = Snapshot::default();
        snapshot.scan.counts[0][list::ACTIVE as usize] = 1000;
        snapshot.scan.counts[0][list::STANDBY as usize] = 10;
        snapshot.scan.counts[row::UNUSED][list::FREE as usize] = 5;
        let process = |pid, session, name: &str| Process { pid, session, name: name.into() };
        snapshot.processes =
            vec![process(0, 0, ""), process(900, 1, "b.exe"), process(4, -1, "System"), process(77, 0, "")];
        snapshot.scan.owners = vec![
            OwnerUse { key: 0, private: [9; 8], page_table: 9 },
            OwnerUse { key: 900, private: [0, 0, 20, 30, 4, 0, 1000, 1], page_table: 5 },
            OwnerUse { key: 4, private: [0; 8], page_table: 16 },
        ];
        Arc::new(snapshot)
    }

    #[test]
    fn use_counts_before_and_after_the_scan() {
        let mut totals = Totals::default();
        totals.lists[list::ZEROED as usize] = 2;
        let before = lines(&UseCounts::new(totals, None), 10);
        assert_eq!(before.len(), 15);
        assert_eq!(before[0], "Process Private|||||||||");
        assert_eq!(before[14], "Total|8 K||||||8 K||");

        let table = UseCounts::new(totals, Some(snapshot()));
        let after = lines(&table, 10);
        assert_eq!(after[0], "Process Private|4,040 K|4,000 K|40 K||||||");
        assert_eq!(after[row::UNUSED], "Unused|20 K|||||||20 K|");
        assert_eq!(after[14], "Total|4,060 K|4,000 K|40 K|||||20 K|");
        assert_eq!(table.by_use()[0], 1010);
        assert_eq!(cell(&table, 0, 99), "");
    }

    #[test]
    fn processes_sort_by_any_column() {
        let by = |column, descending| lines(&Processes::new(snapshot(), Sort { column, descending }), 8);
        assert_eq!(
            lines(&Processes::new(snapshot(), Processes::FIRST_SORT), 8),
            [
                "System|-1|4|0 K|0 K|0 K|64 K|64 K",
                "(ended)|0|77|0 K|0 K|0 K|0 K|0 K",
                "b.exe|1|900|4,004 K|80 K|136 K|20 K|4,240 K",
            ]
        );
        assert!(by(7, true)[0].starts_with("b.exe"));
        assert!(by(7, false)[0].starts_with("(ended)"));
        assert!(by(0, true)[0].starts_with("System"));
        assert_eq!(by(99, false).len(), 3);

        let (up, down) = (Sort { column: 2, descending: false }, Sort { column: 2, descending: true });
        let key = Processes::new(snapshot(), up).key(0);
        assert_eq!(key, Some(Key::Process(4)));
        assert_eq!(key.and_then(|key| Processes::new(snapshot(), down).row_of(key)), Some(2));
        assert_eq!(Processes::new(snapshot(), up).row_of(Key::Process(5)), None);
        assert_eq!(cell(&Processes::new(snapshot(), Processes::FIRST_SORT), 3, 0), "");
    }

    #[test]
    fn priorities_and_ranges_end_in_a_total() {
        let mut totals = Totals { standby: [1, 0, 0, 0, 0, 0, 0, 2], ..Totals::default() };
        totals.repurposed[7] = 250;
        let priorities = lines(&PrioritySummary(totals), 3);
        assert_eq!((priorities.len(), priorities[1].as_str()), (9, "1|0 K|0 K"));
        assert_eq!(priorities[8], "Total|12 K|1,000 K");
        assert_eq!(PrioritySummary(totals).key(8), Some(Key::Row(8)));
        assert_eq!(PrioritySummary(totals).row_of(Key::Row(8)), Some(8));
        assert_eq!(PrioritySummary(totals).row_of(Key::Row(9)), None);

        let ranges = Ranges::new([Range { first: 1, pages: 159 }, Range { first: 0x100, pages: 1 }]);
        assert_eq!(
            lines(&PhysicalRanges(Arc::new(ranges)), 3),
            ["0x1000|0xA0000|636 K", "0x100000|0x101000|4 K", "Total||640 K"]
        );
    }
}
