//! The stretches of physical address space that are backed by RAM.

use super::bytes::{u32_at, u64_at};

/// One past the highest page number that makes sense: 4 PB of address space.
const PAGE_NUMBER_LIMIT: u64 = 1 << 40;

/// A run of consecutive physical pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    /// Page number of the first page (its physical address divided by 4096).
    pub first: u64,
    pub pages: u64,
}

/// All ranges in address order. Pages are also numbered 0, 1, 2… across the ranges, which skips
/// the gaps between them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ranges {
    list: Vec<Range>,
    /// For each range, the index of its first page.
    starts: Vec<u64>,
    total: u64,
}

impl Ranges {
    /// Leaves out ranges that are empty or lie beyond any possible address.
    pub fn new(ranges: impl IntoIterator<Item = Range>) -> Self {
        let mut out = Self::default();
        for range in ranges {
            let end = range.first.saturating_add(range.pages);
            if range.pages > 0 && end <= PAGE_NUMBER_LIMIT {
                out.starts.push(out.total);
                out.total += range.pages;
                out.list.push(range);
            }
        }
        out
    }

    /// Reads the answer to the memory range query. Version 2 has a longer header than version 1.
    pub fn parse(answer: &[u8]) -> Self {
        let (count_at, header) = if u32_at(answer, 0) == Some(1) { (4, 8) } else { (8, 16) };
        let count = u32_at(answer, count_at).unwrap_or(0) as usize;
        let records = answer.get(header..).unwrap_or_default().chunks_exact(16);
        Self::new(records.take(count).filter_map(|r| Some(Range { first: u64_at(r, 0)?, pages: u64_at(r, 8)? })))
    }

    pub fn list(&self) -> &[Range] {
        &self.list
    }

    /// How many pages of RAM there are.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Physical address of the page with this index.
    pub fn address(&self, index: u64) -> Option<u64> {
        let range = self.starts.partition_point(|&start| start <= index).checked_sub(1)?;
        let offset = index - self.starts[range];
        let Range { first, pages } = self.list[range];
        (offset < pages).then(|| (first + offset) * super::PAGE_SIZE)
    }

    /// Page numbers in order, starting with the page that has this index.
    pub fn page_numbers(&self, index: u64) -> impl Iterator<Item = u64> + '_ {
        let range = self.starts.partition_point(|&start| start <= index).saturating_sub(1);
        let mut skip = index - self.starts.get(range).copied().unwrap_or(0);
        self.list[range..].iter().flat_map(move |range| {
            let end = range.first + range.pages;
            let first = (range.first + std::mem::take(&mut skip)).min(end);
            first..end
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_skips_gaps() {
        let r = Ranges::new([
            Range { first: 1, pages: 159 },
            Range { first: 0x500, pages: 0 },
            Range { first: 0x100, pages: 2 },
            Range { first: 0x100000, pages: 10 },
        ]);
        assert_eq!(r.total(), 171);
        assert_eq!(r.list().len(), 3);
        assert_eq!(r.address(0), Some(0x1000));
        assert_eq!(r.address(158), Some(0x9F000));
        assert_eq!(r.address(159), Some(0x100000));
        assert_eq!(r.address(160), Some(0x101000));
        assert_eq!(r.address(161), Some(0x1_0000_0000));
        assert_eq!(r.address(170), Some(0x1_0000_9000));
        assert_eq!(r.address(171), None);
        assert_eq!(Ranges::default().address(0), None);

        for index in 0..=172 {
            let expected: Vec<_> = (index..171).map(|i| r.address(i).unwrap() / 4096).collect();
            assert_eq!(r.page_numbers(index).collect::<Vec<_>>(), expected, "from {index}");
        }
        assert_eq!(Ranges::default().page_numbers(0).count(), 0);
    }

    #[test]
    fn both_layouts_are_read() {
        let bytes = |words: &[u64]| words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
        let expected = Ranges::new([Range { first: 1, pages: 159 }, Range { first: 0x100, pages: 9 }]);
        let version_2 = bytes(&[2, 2, 1, 159, 0x100, 9, 0xBAD, 1]);
        let version_1 = bytes(&[1 | 2 << 32, 1, 159, 0x100, 9, 0xBAD, 1]);
        assert_eq!(Ranges::parse(&version_2), expected);
        assert_eq!(Ranges::parse(&version_1), expected);

        // A count larger than the answer, an impossible range, and an answer cut short.
        assert_eq!(Ranges::parse(&bytes(&[2, u64::MAX, 1, 159, u64::MAX, 5, 0, u64::MAX])).total(), 159);
        for end in 0..version_2.len() {
            assert!(Ranges::parse(&version_2[..end]).total() <= expected.total());
        }
    }
}
