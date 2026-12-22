//! Which process each page's owner key stands for.

use super::KeyMap;
use super::bytes::{u32_at, u64_at};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    /// -1 for system processes that belong to no session.
    pub session: i32,
    /// Empty when Windows no longer lists the process.
    pub name: String,
}

/// Bits of a process key that are stored with each page.
pub const KEY_MASK: u64 = (1 << 48) - 1;

const HEADER: usize = 16;
const RECORD: usize = 96;
const TYPE_PROCESS: u32 = 2;

/// Reads the answer to the process query as pairs of owner key and process.
///
/// Recent Windows uses the process ID as the key and older versions the address of a kernel
/// object. Either way the key is in the record, so this does not need to know which.
pub fn parse(answer: &[u8]) -> Vec<(u64, Process)> {
    let count = u32_at(answer, 8).unwrap_or(0) as usize;
    let records = answer.get(HEADER..).unwrap_or_default().chunks_exact(RECORD);
    records
        .take(count)
        .filter(|record| u32_at(record, 0) == Some(TYPE_PROCESS))
        .filter_map(|record| {
            let name: Vec<u8> = record[52..68].iter().copied().take_while(|&b| b != 0).collect();
            let process = Process {
                pid: u32_at(record, 4)?,
                session: u32_at(record, 48)? as i32,
                name: String::from_utf8_lossy(&name).into_owned(),
            };
            Some((u64_at(record, 24)? & KEY_MASK, process))
        })
        .collect()
}

/// Replaces the 15-character names from the process query with full ones.
pub fn use_full_names(processes: &mut [(u64, Process)], full: Vec<(u32, String)>) {
    let mut full: KeyMap<String> = full.into_iter().map(|(pid, name)| (u64::from(pid), name)).collect();
    for (_, process) in processes {
        if let Some(name) = full.remove(&u64::from(process.pid)).filter(|name| !name.is_empty()) {
            process.name = name;
        }
    }
}

/// The processes in the order of `keys`, then those that own no page. A key that Windows does not
/// list belongs to a process that has just started or ended, so only its number is known.
pub fn in_key_order(keys: impl Iterator<Item = u64>, processes: Vec<(u64, Process)>) -> Vec<Process> {
    let mut by_key: KeyMap<Process> = KeyMap::default();
    let mut order = Vec::with_capacity(processes.len());
    for (key, process) in processes {
        order.push(key);
        by_key.insert(key, process);
    }
    let mut out: Vec<Process> = keys
        .map(|key| {
            let unlisted = || Process { pid: u32::try_from(key).unwrap_or(0), session: -1, name: String::new() };
            by_key.remove(&key).unwrap_or_else(unlisted)
        })
        .collect();
    out.extend(order.iter().filter_map(|key| by_key.remove(key)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(kind: u32, pid: u32, key: u64, session: u32, name: &str) -> Vec<u8> {
        let mut r = vec![0; RECORD];
        r[0..4].copy_from_slice(&kind.to_le_bytes());
        r[4..8].copy_from_slice(&pid.to_le_bytes());
        r[24..32].copy_from_slice(&key.to_le_bytes());
        r[48..52].copy_from_slice(&session.to_le_bytes());
        r[52..52 + name.len()].copy_from_slice(name.as_bytes());
        r
    }

    fn answer(count: u32, records: &[Vec<u8>]) -> Vec<u8> {
        let mut a = vec![0; HEADER];
        a[8..12].copy_from_slice(&count.to_le_bytes());
        a.extend(records.concat());
        a
    }

    fn process(pid: u32, session: i32, name: &str) -> Process {
        Process { pid, session, name: name.into() }
    }

    #[test]
    fn keeps_processes_only() {
        let a = answer(
            3,
            &[
                record(0, u32::MAX, 0xFFFF_FFFF, 0, "KernelSpace"),
                record(2, 4, 4, u32::MAX, "System"),
                record(2, 900, 0xFFFF_C38A_1234_5080, 1, "sixteen-letters!"),
            ],
        );
        let mut list = parse(&a);
        assert_eq!(list[0], (4, process(4, -1, "System")));
        assert_eq!(list[1], (0xC38A_1234_5080, process(900, 1, "sixteen-letters!")));
        assert_eq!(list.len(), 2);

        use_full_names(&mut list, vec![(900, "sixteen-letters!and-more.exe".into()), (4, String::new())]);
        assert_eq!(list[1].1.name, "sixteen-letters!and-more.exe");
        assert_eq!(list[0].1.name, "System");
    }

    #[test]
    fn a_wrong_count_or_a_cut_off_answer_is_harmless() {
        let whole = answer(u32::MAX, &[record(2, 4, 4, 0, "System")]);
        assert_eq!(parse(&whole).len(), 1);
        for end in 0..whole.len() {
            assert_eq!(parse(&whole[..end]).len(), 0);
        }
    }

    #[test]
    fn every_key_gets_a_process_and_none_are_lost() {
        let known = vec![(7, process(7, 0, "seven")), (9, process(9, 0, "nine")), (5, process(5, 0, "five"))];
        let out = in_key_order([0, 9, 1234, 0xC38A_1234_5080].into_iter(), known);
        let names: Vec<_> = out.iter().map(|p| (p.pid, p.name.as_str())).collect();
        assert_eq!(names, [(0, ""), (9, "nine"), (1234, ""), (0, ""), (7, "seven"), (5, "five")]);
    }
}
