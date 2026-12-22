//! Reads values out of the buffers Windows fills in. A read past the end gives `None`, so a
//! damaged record is skipped and never followed.

pub fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    bytes.get(at..)?.first_chunk().map(|b| u16::from_le_bytes(*b))
}

pub fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..)?.first_chunk().map(|b| u32::from_le_bytes(*b))
}

pub fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    bytes.get(at..)?.first_chunk().map(|b| u64::from_le_bytes(*b))
}

/// UTF-16 text of up to `units` code units, ending early at a NUL or at the end of `bytes`.
pub fn utf16_at(bytes: &[u8], at: usize, units: usize) -> Option<String> {
    let (pairs, _) = bytes.get(at..)?.as_chunks::<2>();
    let units = pairs.iter().take(units).map(|b| u16::from_le_bytes(*b)).take_while(|&unit| unit != 0);
    Some(char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_reads_past_the_end() {
        let bytes = [1, 0, 0, 0, 0, 0, 0, 0, 0x41, 0, 0x42, 0, 0, 0, 0x43];
        assert_eq!((u16_at(&bytes, 0), u32_at(&bytes, 0), u64_at(&bytes, 0)), (Some(1), Some(1), Some(1)));
        assert_eq!((u16_at(&bytes, 14), u32_at(&bytes, 12), u64_at(&bytes, 8)), (None, None, None));
        assert_eq!((u16_at(&bytes, usize::MAX), u64_at(&bytes, 999)), (None, None));
        assert_eq!(utf16_at(&bytes, 8, 99).as_deref(), Some("AB"));
        assert_eq!(utf16_at(&bytes, 8, 1).as_deref(), Some("A"));
        assert_eq!(utf16_at(&bytes, 14, 9).as_deref(), Some(""));
        assert_eq!(utf16_at(&bytes, 99, 9), None);
        assert_eq!(utf16_at(&[0, 0xD8], 0, 1).as_deref(), Some("\u{FFFD}"));
    }
}
