//! Every call into Windows. This is the only module where `unsafe` is allowed, and everything it
//! exports is safe to call: no argument can make it read or write outside memory it owns.

pub mod controls;
pub mod dialogs;
pub mod draw;
pub mod list;
pub mod nt;
mod settings;
pub mod window;

use std::io;

/// What an error says, without the number that Rust adds to it, which would only confuse.
pub fn plain(error: &io::Error) -> String {
    let text = error.to_string();
    text.split(" (os error").next().unwrap_or_default().trim_end_matches('.').to_owned()
}

/// The bytes of a buffer of 64-bit words.
pub fn bytes_of(words: &[u64]) -> &[u8] {
    // SAFETY: a u64 is eight initialised bytes, and u8 has no alignment requirement.
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), size_of_val(words)) }
}

/// Text from a fixed-size, NUL-terminated buffer.
fn text(units: &[u16]) -> String {
    let end = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// Text that ends in a NUL, wherever Windows keeps it.
///
/// # Safety
///
/// `units` must point to such a text.
unsafe fn text_at(units: *const u16) -> String {
    let mut length = 0;
    // SAFETY: the caller vouches for everything up to the NUL, where this stops.
    unsafe {
        while *units.add(length) != 0 {
            length += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(units, length))
    }
}

/// Text for Windows: UTF-16 with a NUL at the end.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().filter(|&unit| unit != 0).chain([0]).collect()
}
