//! Questions put to the Windows kernel. The answers come back as plain buffers, which `memory`
//! reads in safe code.

use std::ffi::c_void;
use std::fmt;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::NtOpenFile;
use windows_sys::Wdk::System::IO::NtDeviceIoControlFile;
use windows_sys::Wdk::System::SystemInformation::NtQuerySystemInformation;
use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, RtlNtStatusToDosError, UNICODE_STRING};
use windows_sys::Win32::Storage::FileSystem::{GetLogicalDrives, QueryDosDeviceW};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Memory::SetSystemFileCacheSize;

use super::{plain, text, wide};

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtSetSystemInformation(class: i32, data: *const c_void, length: u32) -> i32;
    fn RtlAdjustPrivilege(privilege: u32, enable: u8, this_thread_only: u8, was_enabled: *mut u8) -> i32;
}

/// A result code from the Windows kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status(i32);

impl Status {
    const BUFFER_OVERFLOW: Self = Self(0x8000_0005_u32 as i32);
    const LENGTH_MISMATCH: Self = Self(0xC000_0004_u32 as i32);
    const BUFFER_TOO_SMALL: Self = Self(0xC000_0023_u32 as i32);
    const ACCESS_DENIED: Self = Self(0xC000_0022_u32 as i32);
    const PRIVILEGE_NOT_HELD: Self = Self(0xC000_0061_u32 as i32);
    /// More pages than the 32-bit page index can count, which is 16 TB.
    pub const TOO_MUCH_MEMORY: Self = Self(0xC000_007B_u32 as i32);
    /// For an answer that arrived but makes no sense.
    pub const BAD_DATA: Self = Self(0xC000_003E_u32 as i32);

    fn check(self) -> Result<(), Self> {
        if self.0 < 0 { Err(self) } else { Ok(()) }
    }

    fn wants_a_larger_buffer(self) -> bool {
        [Self::BUFFER_OVERFLOW, Self::LENGTH_MISMATCH, Self::BUFFER_TOO_SMALL].contains(&self)
    }

    /// Windows refused because the program is not running as administrator.
    pub fn is_access_denied(self) -> bool {
        [Self::ACCESS_DENIED, Self::PRIVILEGE_NOT_HELD].contains(&self)
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // SAFETY: takes a number and returns a number.
        let code = unsafe { RtlNtStatusToDosError(self.0) };
        write!(f, "{} (0x{:08X}).", plain(&io::Error::from_raw_os_error(code as i32)), self.0)
    }
}

/// Windows gave no answer. `needed` is the buffer size it asked for, if it said.
pub struct Refusal {
    pub status: Status,
    pub needed: usize,
}

/// Turns on the privileges that the queries and the Empty commands need. Windows ignores this
/// without administrator rights, and the queries then report the error.
pub fn enable_privileges() {
    /// For emptying the system working set.
    const INCREASE_QUOTA: u32 = 5;
    /// For everything else about memory.
    const PROFILE_SINGLE_PROCESS: u32 = 13;
    /// Recent versions of Windows leave out kernel addresses without this one.
    const DEBUG: u32 = 20;
    for privilege in [INCREASE_QUOTA, PROFILE_SINGLE_PROCESS, DEBUG] {
        let mut was_enabled = 0;
        // SAFETY: `was_enabled` is a live byte for Windows to write to.
        unsafe { RtlAdjustPrivilege(privilege, 1, 0, &mut was_enabled) };
    }
}

#[derive(Clone, Copy)]
pub enum System {
    BigPool = 66,
    MemoryLists = 80,
}

/// Fills `answer` with one of the kernel's own tables.
pub fn system(class: System, answer: &mut [u64]) -> Result<(), Refusal> {
    // SAFETY: the pointer and length describe `answer`, and any bytes make valid u64s.
    unsafe { query(class as i32, answer.as_mut_ptr().cast(), size_of_val(answer)) }
}

/// The memory manager queries that take and return data with no pointers in it.
#[derive(Clone, Copy)]
pub enum Superfetch {
    Pages = 6,
    Processes = 8,
    PhysicalRanges = 17,
}

/// Sends the request at the start of `buffer` and writes the answer over it.
pub fn superfetch(class: Superfetch, buffer: &mut [u64]) -> Result<(), Refusal> {
    #[repr(C)]
    struct Envelope {
        version: u32,
        magic: u32,
        class: u32,
        data: *mut c_void,
        length: u32,
    }
    const SUPERFETCH_INFORMATION: i32 = 79;

    let bytes = u32::try_from(size_of_val(buffer)).unwrap_or(u32::MAX);
    let mut envelope = Envelope {
        version: 45,
        magic: u32::from_be_bytes(*b"kuhC"),
        class: class as u32,
        data: buffer.as_mut_ptr().cast(),
        length: bytes,
    };
    // SAFETY: the envelope is a live local of the stated size. It points Windows at `buffer` with
    // that buffer's own length, and any bytes make valid u64s.
    unsafe { query(SUPERFETCH_INFORMATION, (&raw mut envelope).cast(), size_of::<Envelope>()) }
}

/// # Safety
///
/// `data` must point to `length` writable bytes that may hold any bit pattern, and so must every
/// pointer stored in them.
unsafe fn query(class: i32, data: *mut c_void, length: usize) -> Result<(), Refusal> {
    let length = u32::try_from(length).unwrap_or(u32::MAX);
    let mut needed = 0;
    // SAFETY: the caller vouches for `data`, and `needed` is a live local.
    let status = Status(unsafe { NtQuerySystemInformation(class, data, length, &mut needed) });
    status.check().map_err(|status| Refusal { status, needed: needed as usize })
}

/// Repeats a query with larger buffers until the answer fits. The unused end stays zero.
pub fn grow(mut words: usize, mut ask: impl FnMut(&mut [u64]) -> Result<(), Refusal>) -> Result<Vec<u64>, Status> {
    const ATTEMPTS: usize = 8;
    const MOST_WORDS: usize = 1 << 28;
    let mut refused = Status::BUFFER_TOO_SMALL;
    for _ in 0..ATTEMPTS {
        let mut buffer = vec![0; words];
        match ask(&mut buffer) {
            Ok(()) => return Ok(buffer),
            Err(Refusal { status, needed }) if status.wants_a_larger_buffer() => {
                refused = status;
                // These tables grow between two calls, so leave some room over what was asked.
                words = (needed / 8 + needed / 64 + 1024).max(words * 2);
                if words > MOST_WORDS {
                    break;
                }
            }
            Err(Refusal { status, .. }) => return Err(status),
        }
    }
    Err(refused)
}

/// The FileInfo driver's list of the files it knows, which is where file names come from.
pub fn file_name_log() -> Result<Vec<u64>, Status> {
    let device = open_file_info()?;
    let mut refused = Status::BAD_DATA;
    // The version number changes between Windows releases, and wrong ones fail immediately.
    for version in (12..=20).rev() {
        match grow(1 << 21, |answer| enumerate_files(&device, version, answer)) {
            Ok(log) => return Ok(log),
            Err(status) => refused = status,
        }
    }
    Err(refused)
}

fn open_file_info() -> Result<OwnedHandle, Status> {
    const READ_AND_SYNCHRONIZE: u32 = 0x0012_0089;
    const SHARE_ALL: u32 = 7;
    const SYNCHRONOUS: u32 = 0x20;

    let mut path = wide(r"\Device\FileInfo");
    let bytes = ((path.len() - 1) * 2) as u16;
    let name = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: path.as_mut_ptr() };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: null_mut(),
        ObjectName: &name,
        Attributes: 0,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let mut handle = null_mut();
    let mut outcome = IO_STATUS_BLOCK::default();
    // SAFETY: every pointer is to a local that outlives the call, and `name` holds the length of
    // `path` in bytes.
    let status = Status(unsafe {
        NtOpenFile(&mut handle, READ_AND_SYNCHRONIZE, &attributes, &mut outcome, SHARE_ALL, SYNCHRONOUS)
    });
    status.check()?;
    // SAFETY: the call succeeded, so this is an open handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn enumerate_files(device: &OwnedHandle, version: u32, answer: &mut [u64]) -> Result<(), Refusal> {
    const ENUMERATE: u32 = 0x0022_000F;
    const LOG_FOR_TRACING_AND_SUPERFETCH: u32 = 3;

    let request = [version, LOG_FOR_TRACING_AND_SUPERFETCH, 1u32];
    let room = u32::try_from(size_of_val(answer)).unwrap_or(u32::MAX);
    let mut outcome = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is open for synchronous use, so Windows is done with both buffers and
    // `outcome` when the call returns. The lengths are those of the buffers.
    let status = Status(unsafe {
        NtDeviceIoControlFile(
            device.as_raw_handle(),
            null_mut(),
            None,
            null(),
            &mut outcome,
            ENUMERATE,
            request.as_ptr().cast(),
            size_of_val(&request) as u32,
            answer.as_mut_ptr().cast(),
            room,
        )
    });
    status.check().map_err(|status| Refusal { status, needed: outcome.Information })
}

/// The ID and program name of every process.
pub fn process_names() -> Vec<(u32, String)> {
    // SAFETY: takes numbers and returns a handle.
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    // SAFETY: the handle is open and nothing else owns it.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut names = Vec::new();
    // SAFETY: the handle is open, and `entry` is a live structure that states its own size.
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    while more != 0 {
        names.push((entry.th32ProcessID, text(&entry.szExeFile)));
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    names
}

/// Each drive letter with the kernel's name for it, such as `C` and `\Device\HarddiskVolume3`.
pub fn drive_letters() -> Vec<(char, String)> {
    // SAFETY: takes nothing and returns a bit per letter.
    let present = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(bit, _)| present >> bit & 1 != 0)
        .filter_map(|(_, letter)| {
            let drive = wide(&format!("{letter}:"));
            let mut target = [0; 1024];
            // SAFETY: `drive` ends in a NUL and the length is that of `target`.
            let length = unsafe { QueryDosDeviceW(drive.as_ptr(), target.as_mut_ptr(), target.len() as u32) };
            (length != 0).then(|| (letter, text(&target)))
        })
        .collect()
}

/// The commands on the Empty menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Empty {
    WorkingSets,
    SystemWorkingSet,
    ModifiedPageList,
    StandbyList,
    Priority0StandbyList,
}

/// Runs one command from the Empty menu.
pub fn empty(what: Empty) -> Result<(), Status> {
    let command: u32 = match what {
        Empty::SystemWorkingSet => return empty_system_working_set(),
        Empty::WorkingSets => 2,
        Empty::ModifiedPageList => 3,
        Empty::StandbyList => 4,
        Empty::Priority0StandbyList => 5,
    };
    // SAFETY: Windows reads the four bytes of `command`.
    Status(unsafe {
        NtSetSystemInformation(System::MemoryLists as i32, (&raw const command).cast(), size_of_val(&command) as u32)
    })
    .check()
}

fn empty_system_working_set() -> Result<(), Status> {
    // SAFETY: takes numbers only. Both limits at their maximum is the documented way to flush.
    if unsafe { SetSystemFileCacheSize(usize::MAX, usize::MAX, 0) } != 0 {
        return Ok(());
    }
    let code = io::Error::last_os_error().raw_os_error().unwrap_or(0);
    // The kernel's form for an ordinary Windows error code, so both kinds print the same way.
    Err(Status(0xC007_0000_u32 as i32 | (code & 0xFFFF)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grow_stops_and_reports() {
        let mut sizes = Vec::new();
        let result = grow(4, |buffer| {
            sizes.push(buffer.len());
            Err(Refusal { status: Status::BUFFER_TOO_SMALL, needed: 0 })
        });
        assert_eq!(result, Err(Status::BUFFER_TOO_SMALL));
        assert_eq!(sizes.len(), 8);
        assert!(sizes.is_sorted());

        assert_eq!(grow(4, |_| Err(Refusal { status: Status::ACCESS_DENIED, needed: 0 })), Err(Status::ACCESS_DENIED));

        let mut calls = 0;
        let answer = grow(1, |buffer| {
            calls += 1;
            if buffer.len() * 8 < 80_000 {
                return Err(Refusal { status: Status::BUFFER_OVERFLOW, needed: 80_000 });
            }
            buffer[0] = 7;
            Ok(())
        });
        assert_eq!((calls, answer.map(|a| a[0])), (2, Ok(7)));
    }

    #[test]
    fn grow_refuses_absurd_sizes() {
        let mut calls = 0;
        let result = grow(1, |_| {
            calls += 1;
            Err(Refusal { status: Status::BUFFER_TOO_SMALL, needed: usize::MAX })
        });
        assert_eq!((calls, result), (1, Err(Status::BUFFER_TOO_SMALL)));
    }

    #[test]
    fn drives_and_processes_are_found() {
        assert!(drive_letters().iter().any(|(_, target)| target.starts_with(r"\Device\")));
        assert!(process_names().iter().any(|&(pid, _)| pid == std::process::id()));
    }

    #[test]
    fn errors_are_readable() {
        assert!(Status::PRIVILEGE_NOT_HELD.is_access_denied());
        let text = Status::PRIVILEGE_NOT_HELD.to_string();
        assert!(text.ends_with(" (0xC0000061).") && !text.contains("os error"), "{text}");
    }
}
