//! Saves a reading of memory to a file, and opens it again.
//!
//! A file is a signature and two blocks: everything but the pages, and then the page records. A
//! block is its length followed by parts of up to 1 MB. Each part is compressed on its own, so
//! that several threads can work on them. Opening a file checks every length and number in it,
//! because it may be damaged or come from someone else.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::pages::{Page, Pages};
use super::pool::BigPool;
use super::processes::Process;
use super::ranges::{Range, Ranges};
use super::scan::{FileUse, OwnerUse, Scan};
use super::snapshot::{Names, Snapshot, Totals};
use crate::parallel;
use crate::sys::bytes_of;

/// The last character is the version of the format.
const SIGNATURE: [u8; 8] = *b"FRAMMAP1";
const PART: usize = 1 << 20;

/// More pages than any PC has had repurposed. Sums of numbers up to this cannot overflow.
const MOST_PAGES: u64 = 1 << 48;

pub fn save(path: &Path, snapshot: &Snapshot, names: &Names) -> io::Result<()> {
    // It only gets its real name when it is complete. So if the disk is full, an older file with
    // that name is still there.
    let mut unfinished = path.as_os_str().to_owned();
    unfinished.push(".part");
    let unfinished = PathBuf::from(unfinished);
    let written = File::create(&unfinished)
        .and_then(|mut file| {
            write(&mut file, snapshot, names)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&unfinished, path));
    if written.is_err() {
        // Nothing more can be done if this fails as well.
        let _ = fs::remove_file(&unfinished);
    }
    written
}

pub fn open(path: &Path) -> io::Result<(Snapshot, Names)> {
    let file = fs::read(path)?;
    match file.strip_prefix(&SIGNATURE) {
        Some(blocks) => read(Reader(blocks)).ok_or_else(|| io::Error::other("The file is damaged.")),
        None if file.starts_with(&SIGNATURE[..7]) => {
            Err(io::Error::other("The file was saved by another version of Fast RAMMap."))
        }
        None => Err(io::Error::other("The file was not saved by Fast RAMMap.")),
    }
}

fn write(file: &mut impl Write, snapshot: &Snapshot, names: &Names) -> io::Result<()> {
    file.write_all(&SIGNATURE)?;
    write_block(file, &details(snapshot, names))?;
    write_block(file, bytes_of(snapshot.scan.pages.records()))
}

fn write_block(file: &mut impl Write, block: &[u8]) -> io::Result<()> {
    file.write_all(&(block.len() as u64).to_le_bytes())?;
    for part in parallel::map(block.len(), PART, |range| lz4_flex::block::compress(&block[range])) {
        file.write_all(&(part.len() as u32).to_le_bytes())?;
        file.write_all(&part)?;
    }
    Ok(())
}

fn details(snapshot: &Snapshot, names: &Names) -> Vec<u8> {
    let Snapshot { totals, ranges, scan, processes, pool } = snapshot;
    let mut out = Output::default();
    for pages in [&totals.lists, &totals.standby, &totals.repurposed].into_iter().chain(&scan.counts) {
        pages.iter().for_each(|&pages| out.u64(pages));
    }
    out.u64(scan.unread);
    out.list(ranges.list(), |out, range| {
        out.u64(range.first);
        out.u64(range.pages);
    });
    out.list(&scan.files, |out, file| {
        out.u64(file.key);
        file.lists.iter().for_each(|&pages| out.u32(pages));
        out.u32(file.metafile.into());
    });
    out.list(names, |out, name| out.text(name));
    out.list(&scan.owners, |out, owner| {
        out.u64(owner.key);
        owner.private.iter().for_each(|&pages| out.u32(pages));
        out.u32(owner.page_table);
    });
    out.list(processes, |out, process| {
        out.u32(process.pid);
        out.u32(process.session as u32);
        out.text(&process.name);
    });
    out.list(&pool.table(), |out, &word| out.u64(word));
    out.list(scan.pages.side(), |out, (index, page)| {
        out.u32(*index);
        out.u32(u32::from_le_bytes([page.usage, page.list, page.priority, page.image.into()]));
        out.u32(page.owner);
        out.u64(page.value);
    });
    out.0
}

#[derive(Default)]
struct Output(Vec<u8>);

impl Output {
    fn u32(&mut self, value: u32) {
        self.0.extend(value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.0.extend(value.to_le_bytes());
    }

    fn text(&mut self, text: &str) {
        self.u32(text.len() as u32);
        self.0.extend(text.as_bytes());
    }

    fn list<T>(&mut self, items: &[T], item: impl Fn(&mut Self, &T)) {
        self.u32(items.len() as u32);
        items.iter().for_each(|it| item(self, it));
    }
}

/// `None` if anything in the file does not make sense.
fn read(mut blocks: Reader) -> Option<(Snapshot, Names)> {
    let details = read_block(&mut blocks, |part| part)?;
    let records =
        read_block(&mut blocks, |part| part.as_chunks().0.iter().map(|record| u64::from_le_bytes(*record)).collect())?;

    let from = &mut Reader(&details);
    let totals = Totals { lists: from.pages()?, standby: from.pages()?, repurposed: from.pages()? };
    let mut scan = Scan::default();
    for lists in &mut scan.counts {
        *lists = from.pages()?;
    }
    scan.unread = from.u64()?;
    let ranges = Ranges::new(from.list(|from| Some(Range { first: from.u64()?, pages: from.u64()? }))?);
    scan.files =
        from.list(|from| Some(FileUse { key: from.u64()?, lists: from.array()?, metafile: from.u32()? != 0 }))?;
    let names: Names = from.list(|from| from.text().map(Into::into))?;
    scan.owners =
        from.list(|from| Some(OwnerUse { key: from.u64()?, private: from.array()?, page_table: from.u32()? }))?;
    let processes =
        from.list(|from| Some(Process { pid: from.u32()?, session: from.u32()? as i32, name: from.text()? }))?;
    let pool = BigPool::parse(&from.list(Reader::u64)?);
    let side = from.list(|from| {
        let index = from.u32()?;
        let [usage, list, priority, image] = from.u32()?.to_le_bytes();
        let page = Page { usage, list, priority, image: image != 0, owner: from.u32()?, value: from.u64()? };
        Some((index, page))
    })?;

    let is_whole = records.len() as u64 == ranges.total() && names.len() == scan.files.len();
    // Pages are numbered with 32 bits.
    if !is_whole || u32::try_from(records.len()).is_err() {
        return None;
    }
    scan.pages = Pages::new(records, side);
    Some((Snapshot { totals, ranges: Arc::new(ranges), scan, processes, pool }, names))
}

fn read_block<T: Send>(from: &mut Reader, convert: impl Fn(Vec<u8>) -> Vec<T> + Sync) -> Option<Vec<T>> {
    let length = usize::try_from(from.u64()?).ok()?;
    let parts = (0..length.div_ceil(PART))
        .map(|_| {
            let size = from.u32()?;
            from.bytes(size as usize)
        })
        .collect::<Option<Vec<_>>>()?;
    let parts = parallel::map(parts.len(), 1, |at| {
        let size = PART.min(length - at.start * PART);
        let part = lz4_flex::block::decompress(parts[at.start], size).ok()?;
        (part.len() == size).then(|| convert(part))
    });
    let mut block = Vec::with_capacity(parts.iter().flatten().map(Vec::len).sum());
    for part in parts {
        // Each part is freed as soon as it is copied.
        block.extend(part?);
    }
    Some(block)
}

/// Takes values off the front of a buffer. Every read past the end gives `None`.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let (bytes, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.bytes(4)?.first_chunk().map(|bytes| u32::from_le_bytes(*bytes))
    }

    fn u64(&mut self) -> Option<u64> {
        self.bytes(8)?.first_chunk().map(|bytes| u64::from_le_bytes(*bytes))
    }

    fn array<const N: usize>(&mut self) -> Option<[u32; N]> {
        let mut out = [0; N];
        for value in &mut out {
            *value = self.u32()?;
        }
        Some(out)
    }

    /// Numbers of pages. One that cannot be real means that the file is damaged.
    fn pages<const N: usize>(&mut self) -> Option<[u64; N]> {
        let mut out = [0; N];
        for pages in &mut out {
            *pages = self.u64().filter(|&pages| pages <= MOST_PAGES)?;
        }
        Some(out)
    }

    fn text(&mut self) -> Option<String> {
        let length = self.u32()?;
        self.bytes(length as usize).map(|text| String::from_utf8_lossy(text).into_owned())
    }

    /// No memory is set aside for the items before they are read, as their number may be wrong.
    fn list<T>(&mut self, item: impl Fn(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let count = self.u32()?;
        (0..count).map(|_| item(self)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{list, usage};

    fn example(pages: u64) -> (Snapshot, Names) {
        let page = Page { usage: usage::MAPPED_FILE, list: list::ACTIVE, priority: 5, image: true, owner: 1, value: 3 };
        let mut scan = Scan { unread: 2, ..Scan::default() };
        scan.pages = Pages::new((0..pages).map(|at| at << 11 | 0x61).collect(), vec![(7, page), (9, Page::UNREAD)]);
        scan.counts[1] = [1, 2, 3, 4, 5, 6, 7, 299_000];
        scan.files = vec![FileUse { key: 100, lists: [8; 8], metafile: true }, FileUse::default()];
        scan.owners = vec![OwnerUse::default(), OwnerUse { key: 4, private: [1; 8], page_table: 16 }];
        let snapshot = Snapshot {
            totals: Totals { lists: [9; 8], standby: [1; 8], repurposed: [1 << 40; 8] },
            ranges: Arc::new(Ranges::new([
                Range { first: 1, pages: 100 },
                Range { first: 1 << 20, pages: pages - 100 },
            ])),
            scan,
            processes: vec![Process::default(), Process { pid: 4, session: -1, name: "Système".into() }],
            pool: BigPool::parse(&[1, 0xFFFF_A000_0000_3000, 0x2000, 0x7366_744E]),
        };
        (snapshot, vec![r"C:\$Mft".into(), "".into()])
    }

    fn written((snapshot, names): &(Snapshot, Names)) -> Vec<u8> {
        let mut file = Vec::new();
        write(&mut file, snapshot, names).unwrap();
        file
    }

    #[test]
    fn comes_back_the_same() {
        let path = std::env::temp_dir().join(format!("fast-rammap test {}.frmap", std::process::id()));
        // Enough records for three parts.
        let (snapshot, names) = example(300_000);
        fs::write(&path, "an older file").unwrap();
        save(&path, &snapshot, &names).unwrap();
        let opened = open(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(!path.with_extension("frmap.part").exists());

        assert_eq!(details(&opened.0, &opened.1), details(&snapshot, &names));
        assert_eq!(opened.0.scan.pages.records(), snapshot.scan.pages.records());
        assert_eq!(opened.0.ranges, snapshot.ranges);
        assert_eq!(opened.0.scan.pages.get(7), snapshot.scan.pages.get(7));
        assert_eq!(opened.0.pool.tag(0xFFFF_A000_0000_4FFF), Some(*b"Ntfs"));
        assert_eq!((&*opened.1[0], &*opened.0.processes[1].name), (r"C:\$Mft", "Système"));
    }

    #[test]
    fn says_what_is_wrong_with_a_file() {
        let path = std::env::temp_dir().join(format!("fast-rammap other {}.frmap", std::process::id()));
        let error = |content: &[u8]| {
            fs::write(&path, content).unwrap();
            open(&path).err().unwrap().to_string()
        };
        assert!(error(b"").contains("not saved by"));
        assert!(error(b"PK\x03\x04 a zip file").contains("not saved by"));
        assert!(error(b"FRAMMAP2").contains("another version"));
        assert!(error(b"FRAMMAP1").contains("damaged"));
        fs::remove_file(&path).unwrap();
        assert_eq!(open(&path).err().unwrap().kind(), io::ErrorKind::NotFound);
        assert!(save(Path::new(r"Z:\no\such folder\x"), &example(200).0, &example(200).1).is_err());
    }

    #[test]
    fn damaged_files_are_refused_or_harmless() {
        let file = written(&example(3000));
        let blocks = &file[SIGNATURE.len()..];
        assert!(read(Reader(blocks)).is_some());
        // Cut off anywhere, there is always something missing.
        for length in 0..blocks.len() {
            assert!(read(Reader(&blocks[..length])).is_none(), "cut off at {length}");
        }
        // A changed byte can go unnoticed, but it must not do more than change what is shown.
        let mut seed = 1u64;
        for _ in 0..2000 {
            let mut damaged = blocks.to_vec();
            seed = crate::memory::hash(seed + 1);
            damaged[seed as usize % blocks.len()] = (seed >> 40) as u8;
            if let Some((snapshot, names)) = read(Reader(&damaged)) {
                assert_eq!(snapshot.scan.pages.len() as u64, snapshot.ranges.total());
                assert_eq!(names.len(), snapshot.scan.files.len());
            }
        }
    }

    #[test]
    fn numbers_that_cannot_be_real_are_refused() {
        let refused = |change: &dyn Fn(&mut (Snapshot, Names))| {
            let mut example = example(200);
            change(&mut example);
            read(Reader(&written(&example)[SIGNATURE.len()..])).is_none()
        };
        assert!(!refused(&|_| {}));
        assert!(refused(&|(snapshot, _)| snapshot.totals.standby[0] = u64::MAX));
        assert!(refused(&|(snapshot, _)| snapshot.scan.counts[3][3] = MOST_PAGES + 1));
        assert!(refused(&|(snapshot, _)| snapshot.ranges = Arc::default()));
        assert!(refused(&|(_, names)| names.truncate(1)));
    }
}
