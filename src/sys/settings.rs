//! Where the window was when it was last closed. This is all the program remembers, and it is kept
//! in the registry under `HKEY_CURRENT_USER\Software\Fast RAMMap`.

use std::ptr::null_mut;

use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_BINARY, RRF_RT_REG_BINARY, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::core::{PCWSTR, w};

use super::draw::Area;

const KEY: PCWSTR = w!("Software\\Fast RAMMap");
const VALUE: PCWSTR = w!("Window");

/// The place of a window that is neither maximized nor minimized, in screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub area: Area,
    pub maximized: bool,
}

type Stored = [i32; 5];

impl Placement {
    pub fn load() -> Option<Self> {
        let mut stored = Stored::default();
        let mut size = size_of::<Stored>() as u32;
        // SAFETY: the names end in a NUL, and `size` states the room in `stored`, for which any
        // bytes are valid.
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                KEY,
                VALUE,
                RRF_RT_REG_BINARY,
                null_mut(),
                (&raw mut stored).cast(),
                &mut size,
            )
        };
        if result == 0 && size as usize == size_of::<Stored>() { Self::from_stored(stored) } else { None }
    }

    /// If this fails, the window opens in its usual place next time.
    pub fn save(self) {
        let stored = self.to_stored();
        let size = size_of::<Stored>() as u32;
        // SAFETY: the names end in a NUL, and `size` is that of `stored`.
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, KEY, VALUE, REG_BINARY, (&raw const stored).cast(), size) };
    }

    fn to_stored(self) -> Stored {
        let Area { x, y, width, height } = self.area;
        [x, y, width, height, self.maximized.into()]
    }

    /// `None` for numbers that no window has, because anyone can edit the registry.
    fn from_stored([x, y, width, height, maximized]: Stored) -> Option<Self> {
        const FAR: i32 = 100_000;
        let makes_sense = [x, y].iter().all(|at| (-FAR..FAR).contains(at))
            && [width, height].iter().all(|size| (1..FAR).contains(size));
        makes_sense.then_some(Self { area: Area { x, y, width, height }, maximized: maximized != 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_placement_survives_and_nonsense_does_not() {
        for maximized in [false, true] {
            let placement = Placement { area: Area { x: -1920, y: -40, width: 900, height: 600 }, maximized };
            assert_eq!(Placement::from_stored(placement.to_stored()), Some(placement));
        }
        for stored in [[0; 5], [0, 0, -5, 600, 0], [i32::MIN, 0, 900, 600, 0], [0, 0, 900, i32::MAX, 1]] {
            assert_eq!(Placement::from_stored(stored), None);
        }
    }
}
