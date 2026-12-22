//! Names of the files that own pages, from the log kept by the Windows FileInfo driver.
//!
//! The log is a header and then one record per file or volume:
//!
//! ```text
//! header   +2 version (u16)   +8 bytes used (u32)   records start at 0x28
//! record   +0 type (3 bits) and size (28 bits)
//! file     +16 key   +24 volume key   +42 name length   +44 name without its volume
//! volume   +24 volume key   +56 device path
//! ```

use super::KeyMap;
use super::bytes::{u16_at, u32_at, u64_at, utf16_at};

const HEADER: usize = 0x28;
const TYPE_FILE: u32 = 0;
const TYPE_VOLUME: u32 = 2;

/// Finds the name of each file in `wanted`, in that order. A file the log does not mention gets
/// an empty name. `drives` pairs a drive letter with the kernel's path for it.
pub fn resolve(log: &[u8], wanted: &[u64], drives: &[(char, String)]) -> Vec<Box<str>> {
    let wide_volume_keys = u16_at(log, 2).unwrap_or(0) >= 13;
    let volume_key = |record: &[u8]| {
        if wide_volume_keys { u64_at(record, 24) } else { u32_at(record, 24).map(u64::from) }
    };

    let mut volumes: KeyMap<String> = KeyMap::default();
    for record in records(log).filter(|r| kind(r) == TYPE_VOLUME) {
        if let (Some(key), Some(path)) = (volume_key(record), utf16_at(record, 56, record.len())) {
            volumes.insert(key, drive_for(&path, drives));
        }
    }

    let index: KeyMap<usize> = wanted.iter().enumerate().map(|(i, &key)| (key, i)).collect();
    let mut names = vec![Box::<str>::default(); wanted.len()];
    for record in records(log).filter(|r| kind(r) == TYPE_FILE) {
        let Some(&at) = u64_at(record, 16).and_then(|key| index.get(&key)) else { continue };
        let length = u16_at(record, 42).unwrap_or(0) as usize;
        let Some(name) = utf16_at(record, 44, length) else { continue };
        let volume = volume_key(record).and_then(|key| volumes.get(&key)).map_or("", String::as_str);
        // The log holds names in capitals. Lower case is easier to read, and is what RAMMap shows.
        names[at] = format!("{volume}{}", name.to_lowercase()).into();
    }
    names
}

fn kind(record: &[u8]) -> u32 {
    u32_at(record, 0).unwrap_or(u32::MAX) & 7
}

/// The records of the log. Stops at the first one whose size cannot be right.
fn records(log: &[u8]) -> impl Iterator<Item = &[u8]> {
    let used = u32_at(log, 8).unwrap_or(0) as usize;
    let mut rest = log.get(HEADER..used.min(log.len())).unwrap_or_default();
    std::iter::from_fn(move || {
        let size = (u32_at(rest, 0)? >> 3 & 0x0FFF_FFFF) as usize;
        if size < 16 {
            return None;
        }
        let (record, after) = rest.split_at_checked(size)?;
        rest = after;
        Some(record)
    })
}

/// `C:` for a volume with a drive letter, and the kernel's path for one without.
fn drive_for(path: &str, drives: &[(char, String)]) -> String {
    match drives.iter().find(|(_, target)| target.eq_ignore_ascii_case(path)) {
        Some((letter, _)) => format!("{letter}:"),
        None => path.to_lowercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(record: &mut Vec<u8>, at: usize, bytes: &[u8]) {
        if record.len() < at + bytes.len() {
            record.resize(at + bytes.len(), 0);
        }
        record[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn finish(mut record: Vec<u8>, kind: u32) -> Vec<u8> {
        record.resize(record.len().next_multiple_of(8), 0);
        let head = kind | (record.len() as u32) << 3;
        record[..4].copy_from_slice(&head.to_le_bytes());
        record
    }

    fn units(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn file(key: u64, volume: u64, name: &str) -> Vec<u8> {
        let mut r = vec![0; 44];
        put(&mut r, 16, &key.to_le_bytes());
        put(&mut r, 24, &volume.to_le_bytes());
        put(&mut r, 42, &(name.encode_utf16().count() as u16).to_le_bytes());
        put(&mut r, 44, &units(name));
        finish(r, TYPE_FILE)
    }

    fn volume(key: &[u8], path: &str) -> Vec<u8> {
        let mut r = vec![0; 56];
        put(&mut r, 24, key);
        put(&mut r, 56, &units(path));
        finish(r, TYPE_VOLUME)
    }

    fn log(version: u16, records: &[Vec<u8>]) -> Vec<u8> {
        let mut l = vec![0; HEADER];
        l.extend(records.concat());
        put(&mut l, 2, &version.to_le_bytes());
        let used = l.len() as u32;
        put(&mut l, 8, &used.to_le_bytes());
        l
    }

    fn drives() -> Vec<(char, String)> {
        vec![('C', r"\Device\HarddiskVolume3".into())]
    }

    #[test]
    fn joins_files_to_their_drives() {
        let key = 0xFFFF_E58A_2144_D030_u64;
        let l = log(
            13,
            &[
                file(0x10, key, r"\WINDOWS\ÉTÉ.DLL"),
                file(0x99, key, r"\NOT\WANTED"),
                volume(&key.to_le_bytes(), r"\DEVICE\HARDDISKVOLUME3"),
                volume(&7u64.to_le_bytes(), r"\DEVICE\HARDDISKVOLUME9"),
                file(0x20, 7, r"\$MFT"),
                finish(vec![0; 24], 3),
                file(0x30, 12345, r"\LOST"),
            ],
        );
        let names = resolve(&l, &[0x20, 0x10, 0x30, 0x40], &drives());
        let names: Vec<&str> = names.iter().map(AsRef::as_ref).collect();
        assert_eq!(names, [r"\device\harddiskvolume9\$mft", r"C:\windows\été.dll", r"\lost", ""]);
    }

    #[test]
    fn older_windows_stores_shorter_volume_keys() {
        // The four bytes after the key hold the disk's serial number and must be left out.
        let v = volume(&[7, 0, 0, 0, 0xAA, 0xBB, 0xCC, 0xDD], r"\Device\HarddiskVolume3");
        let l = log(12, &[v, file(0x10, 7, r"\A")]);
        assert_eq!(&*resolve(&l, &[0x10], &drives())[0], r"C:\a");
    }

    #[test]
    fn damaged_logs_never_panic() {
        let whole = log(13, &[volume(&7u64.to_le_bytes(), r"\X"), file(0x10, 7, r"\NAME"), file(0x20, 7, r"\B")]);
        for end in 0..whole.len() {
            resolve(&whole[..end], &[0x10, 0x20], &drives());
        }
        for at in 0..whole.len() {
            for value in [0, 1, 0x7F, 0xFF] {
                let mut l = whole.clone();
                l[at] = value;
                assert_eq!(resolve(&l, &[0x10, 0x20], &drives()).len(), 2);
            }
        }
    }
}
