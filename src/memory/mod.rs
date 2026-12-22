//! What each page of physical memory is doing. No unsafe code below this point.

mod bytes;
pub mod names;
pub mod pages;
pub mod pool;
pub mod processes;
pub mod ranges;
pub mod saved;
pub mod scan;
pub mod snapshot;

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Bytes in a page on x64 Windows.
pub const PAGE_SIZE: u64 = 4096;

/// The list a page is on, numbered as Windows numbers them.
pub mod list {
    pub const ZEROED: u8 = 0;
    pub const FREE: u8 = 1;
    pub const STANDBY: u8 = 2;
    pub const MODIFIED: u8 = 3;
    pub const MODIFIED_NO_WRITE: u8 = 4;
    pub const BAD: u8 = 5;
    pub const ACTIVE: u8 = 6;
    pub const TRANSITION: u8 = 7;
    pub const COUNT: usize = 8;

    /// Names as RAMMap writes them on the Physical Pages tab.
    pub const NAMES: [&str; COUNT] =
        ["Zero", "Free", "Standby", "Modified", "Mod No-Write", "Bad", "Active", "Transition"];
}

/// What Windows says a page is used for.
pub mod usage {
    pub const PROCESS_PRIVATE: u8 = 0;
    pub const MAPPED_FILE: u8 = 1;
    pub const PAGE_TABLE: u8 = 3;
    pub const PAGED_POOL: u8 = 4;
    pub const NONPAGED_POOL: u8 = 5;
    pub const METAFILE: u8 = 8;
    /// Working-set bookkeeping that belongs to one process. RAMMap counts it as "Unused".
    pub const PROCESS_KERNEL: u8 = 12;
    pub const LARGE_PAGE: u8 = 13;
    pub const HUGE_PAGE: u8 = 14;
}

/// The rows of the Use Counts tab, in RAMMap's order.
pub mod row {
    pub const UNUSED: usize = 12;
    pub const LARGE_PAGE: usize = 13;
    pub const COUNT: usize = 14;

    pub const NAMES: [&str; COUNT] = [
        "Process Private",
        "Mapped File",
        "Shareable",
        "Page Table",
        "Paged Pool",
        "Nonpaged Pool",
        "System PTE",
        "Session Private",
        "Metafile",
        "AWE",
        "Driver Locked",
        "Kernel Stack",
        "Unused",
        "Large Page",
    ];
}

/// The Use Counts row for a page. Pages on the zeroed, free and bad lists have no owner, and
/// RAMMap shows usage codes it does not know as "Unused", so this does too.
pub fn use_row(usage: u8, list: u8) -> usize {
    match (usage, list) {
        (_, list::ZEROED | list::FREE | list::BAD) => row::UNUSED,
        (usage::LARGE_PAGE | usage::HUGE_PAGE, _) => row::LARGE_PAGE,
        (0..=11, _) => usage as usize,
        _ => row::UNUSED,
    }
}

/// A map keyed by kernel addresses or process IDs. The keys come from Windows, are already
/// unique, and are looked up millions of times, so one multiply is all the hashing they need.
pub type KeyMap<V> = HashMap<u64, V, BuildHasherDefault<KeyHasher>>;

#[derive(Default)]
pub struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn write_u64(&mut self, key: u64) {
        self.0 = hash(key);
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = hash(self.0 ^ u64::from(b));
        }
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

/// Spreads a key over all 64 bits. Kernel addresses differ only in their middle bits, so both
/// halves of a full-width product are combined to bring every bit into play.
pub fn hash(key: u64) -> u64 {
    let product = u128::from(key) * 0x9E37_79B9_7F4A_7C15_u128;
    (product as u64) ^ (product >> 64) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_match_rammap() {
        assert_eq!(use_row(usage::PROCESS_PRIVATE, list::ACTIVE), 0);
        assert_eq!(use_row(usage::PROCESS_PRIVATE, list::ZEROED), row::UNUSED);
        assert_eq!(use_row(usage::PROCESS_PRIVATE, list::FREE), row::UNUSED);
        assert_eq!(use_row(usage::PROCESS_PRIVATE, list::BAD), row::UNUSED);
        assert_eq!(use_row(usage::METAFILE, list::STANDBY), 8);
        assert_eq!(use_row(usage::PROCESS_KERNEL, list::ACTIVE), row::UNUSED);
        assert_eq!(use_row(usage::LARGE_PAGE, list::ACTIVE), row::LARGE_PAGE);
        assert_eq!(use_row(usage::HUGE_PAGE, list::ACTIVE), row::LARGE_PAGE);
        assert_eq!(use_row(15, list::ACTIVE), row::UNUSED);
        assert_eq!(row::NAMES[8], "Metafile");
    }

    #[test]
    fn aligned_keys_spread_over_the_low_bits() {
        for step in [16, 64, 0x150, 4096] {
            let keys = (0..1024u64).map(|i| 0xFFFF_C38A_9B00_0000 + i * step);
            let buckets: std::collections::HashSet<u64> = keys.map(|key| hash(key) & 1023).collect();
            assert!(buckets.len() > 600, "step {step}: only {} of 1024 buckets used", buckets.len());
        }
    }
}
