//! Tags of large kernel pool allocations, for the Pool Tag column. Windows only keeps a list of
//! allocations of a page or more, so pages shared by small ones have no single tag.

/// Four characters naming the driver or subsystem that made an allocation.
pub type Tag = [u8; 4];

/// Large pool allocations in address order.
#[derive(Default)]
pub struct BigPool {
    allocations: Vec<Allocation>,
}

struct Allocation {
    start: u64,
    end: u64,
    tag: Tag,
}

impl BigPool {
    /// Reads the kernel's table: a count, then an address, a size and a tag for each allocation.
    pub fn parse(table: &[u64]) -> Self {
        let Some((&count, entries)) = table.split_first() else { return Self::default() };
        let mut allocations: Vec<_> = entries
            .as_chunks::<3>()
            .0
            .iter()
            .take(count as usize)
            .filter_map(|&[address, size, tag]| {
                // Bit 0 of the address says which kind of pool it is.
                let start = address & !1;
                let end = start.checked_add(size)?;
                (start != 0).then_some(Allocation { start, end, tag: (tag as u32).to_le_bytes() })
            })
            .collect();
        allocations.sort_unstable_by_key(|a| a.start);
        Self { allocations }
    }

    pub fn tag(&self, address: u64) -> Option<Tag> {
        let after = self.allocations.partition_point(|a| a.start <= address);
        let found = &self.allocations[after.checked_sub(1)?];
        (address < found.end).then_some(found.tag)
    }

    /// Every tag in use, each once, in alphabetical order.
    pub fn tags(&self) -> Vec<Tag> {
        let mut tags: Vec<_> = self.allocations.iter().map(|a| a.tag).collect();
        tags.sort_unstable();
        tags.dedup();
        tags
    }

    /// The table in the form that [`parse`](Self::parse) reads.
    pub fn table(&self) -> Vec<u64> {
        let entry = |a: &Allocation| [a.start, a.end - a.start, u32::from_le_bytes(a.tag).into()];
        std::iter::once(self.allocations.len() as u64).chain(self.allocations.iter().flat_map(entry)).collect()
    }
}

/// A tag as text, with a dot for anything that cannot be printed.
pub fn tag_text(tag: Tag) -> String {
    tag.iter().map(|&b| if b == b' ' || b.is_ascii_graphic() { b as char } else { '.' }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(text: &[u8; 4]) -> u64 {
        u64::from(u32::from_le_bytes(*text))
    }

    #[test]
    fn finds_the_allocation_around_an_address() {
        let table = [
            &[4][..],
            &[0xFFFF_A000_0000_3001, 0x2000, tag(b"Ntfs")],
            &[0xFFFF_A000_0000_1000, 0x1000, tag(b"File")],
            &[0, 0x1000, tag(b"Zero")],
            &[u64::MAX, 0x1000, tag(b"Wrap")],
        ]
        .concat();
        let pool = BigPool::parse(&table);
        assert_eq!(pool.tag(0xFFFF_A000_0000_1000), Some(*b"File"));
        assert_eq!(pool.tag(0xFFFF_A000_0000_1FFF), Some(*b"File"));
        assert_eq!(pool.tag(0xFFFF_A000_0000_2000), None);
        assert_eq!(pool.tag(0xFFFF_A000_0000_4000), Some(*b"Ntfs"));
        assert_eq!(pool.tag(0xFFFF_A000_0000_5000), None);
        assert_eq!(pool.tag(0), None);
        assert_eq!(pool.tag(u64::MAX), None);
        assert_eq!(pool.tags(), [*b"File", *b"Ntfs"]);
    }

    #[test]
    fn a_wrong_count_reads_only_what_is_there() {
        assert_eq!(BigPool::parse(&[]).tags().len(), 0);
        assert_eq!(BigPool::parse(&[u64::MAX, 0x1000, 0x1000, tag(b"Good"), 0x9000]).tags(), [*b"Good"]);
        assert_eq!(tag_text([b'A', 0, 0xFF, b' ']), "A.. ");
    }
}
