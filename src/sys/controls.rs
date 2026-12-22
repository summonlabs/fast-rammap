//! The smaller controls: tabs, combo boxes, labels and the status bar.

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::Controls::{
    CB_SETCUEBANNER, COMBOBOXINFO, GetComboBoxInfo, SB_SETPARTS, SB_SETTEXTW, SBARS_SIZEGRIP, TCIF_TEXT, TCITEMW,
    TCM_GETCURSEL, TCM_GETITEMRECT, TCM_INSERTITEMW, TCM_SETCURSEL, TCS_HOTTRACK,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_GETCURSEL, CB_GETLBTEXT, CB_GETLBTEXTLEN, CB_INITSTORAGE, CB_RESETCONTENT, CB_SETCURSEL,
    CBS_AUTOHSCROLL, CBS_DROPDOWN, CBS_DROPDOWNLIST, GetWindowTextLengthW, GetWindowTextW, WM_SETREDRAW, WM_SIZE,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows_sys::core::w;

use super::window::Window;
use super::{text, wide};

/// The strip of tabs along the top.
#[derive(Clone, Copy)]
pub struct Tabs(Window);

impl Tabs {
    pub fn create<'a>(parent: Window, titles: impl Iterator<Item = &'a str>) -> Self {
        // SAFETY: the class name is a literal that ends in a NUL.
        let window =
            unsafe { parent.child(w!("SysTabControl32"), "", WS_VISIBLE | WS_TABSTOP | TCS_HOTTRACK, false, 0) };
        for (at, title) in titles.enumerate() {
            let mut title = wide(title);
            let item = TCITEMW { mask: TCIF_TEXT, pszText: title.as_mut_ptr(), ..Default::default() };
            // SAFETY: `item` is live for the call and its text ends in a NUL.
            unsafe { window.send(TCM_INSERTITEMW, at, &raw const item as isize) };
        }
        Self(window)
    }

    pub fn window(self) -> Window {
        self.0
    }

    pub fn selected(self) -> usize {
        // SAFETY: the message takes nothing.
        usize::try_from(unsafe { self.0.send(TCM_GETCURSEL, 0, 0) }).unwrap_or(0)
    }

    pub fn select(self, tab: usize) {
        // SAFETY: the message takes the number of a tab.
        unsafe { self.0.send(TCM_SETCURSEL, tab, 0) };
    }

    /// The height of the strip with its current font.
    pub fn strip_height(self) -> i32 {
        let mut rect = RECT::default();
        // SAFETY: `rect` is live for the call.
        unsafe { self.0.send(TCM_GETITEMRECT, 0, &raw mut rect as isize) };
        rect.bottom + 2
    }
}

/// A box with a list of values that drops down.
#[derive(Clone, Copy)]
pub struct ComboBox(Window);

impl ComboBox {
    /// `can_type` allows values that are not in the list.
    pub fn create(parent: Window, id: u16, can_type: bool) -> Self {
        let kind = if can_type { CBS_DROPDOWN | CBS_AUTOHSCROLL } else { CBS_DROPDOWNLIST } as u32;
        // SAFETY: the class name is a literal that ends in a NUL.
        Self(unsafe { parent.child(w!("COMBOBOX"), "", WS_TABSTOP | WS_VSCROLL | kind, false, id) })
    }

    pub fn window(self) -> Window {
        self.0
    }

    /// Replaces the list and clears the box. This is quick for tens of thousands of values.
    pub fn set_values<T: AsRef<str>>(self, values: &[T]) {
        let bytes: usize = values.iter().map(|value| value.as_ref().len() * 2 + 2).sum();
        let mut parts = COMBOBOXINFO { cbSize: size_of::<COMBOBOXINFO>() as u32, ..Default::default() };
        // SAFETY: `parts` is live and states its size. The messages take numbers, or a text that
        // ends in a NUL and is copied.
        unsafe {
            GetComboBoxInfo(self.0.handle(), &mut parts);
            let list = Window::from_handle(parts.hwndList);
            self.0.send(CB_RESETCONTENT, 0, 0);
            self.0.send(CB_INITSTORAGE, values.len(), bytes as isize);
            // Otherwise the list adjusts its scroll bar after every single value.
            list.send(WM_SETREDRAW, 0, 0);
            for value in values {
                self.0.send(CB_ADDSTRING, 0, wide(value.as_ref()).as_ptr() as isize);
            }
            list.send(WM_SETREDRAW, 1, 0);
        }
    }

    /// Gray text shown while the box is empty.
    pub fn set_hint(self, hint: &str) {
        // SAFETY: the text ends in a NUL and is copied.
        unsafe { self.0.send(CB_SETCUEBANNER, 0, wide(hint).as_ptr() as isize) };
    }

    pub fn select(self, at: usize) {
        // SAFETY: the message takes the number of a value.
        unsafe { self.0.send(CB_SETCURSEL, at, 0) };
    }

    /// The number of the value picked from the list.
    pub fn selected(self) -> Option<usize> {
        // SAFETY: the message takes nothing.
        usize::try_from(unsafe { self.0.send(CB_GETCURSEL, 0, 0) }).ok()
    }

    /// The text of the value picked from the list. The box itself still shows the previous one
    /// while Windows reports the pick.
    pub fn selected_text(self) -> Option<String> {
        let at = self.selected()?;
        // SAFETY: the message takes the number of a value.
        let length = usize::try_from(unsafe { self.0.send(CB_GETLBTEXTLEN, at, 0) }).ok()?;
        let mut room = vec![0; length + 1];
        // SAFETY: there is room for the length just given, plus the NUL. Only this thread can
        // change the list, so the length still holds.
        unsafe { self.0.send(CB_GETLBTEXT, at, room.as_mut_ptr() as isize) };
        Some(text(&room))
    }

    /// The text in the box, typed or picked.
    pub fn text(self) -> String {
        // SAFETY: the buffer is live and its length is stated.
        unsafe {
            let length = GetWindowTextLengthW(self.0.handle());
            let mut room = vec![0; usize::try_from(length).unwrap_or(0) + 1];
            GetWindowTextW(self.0.handle(), room.as_mut_ptr(), room.len() as i32);
            text(&room)
        }
    }
}

pub fn create_label(parent: Window, text: &str) -> Window {
    /// Centers the text from top to bottom.
    const SS_CENTERIMAGE: u32 = 0x200;
    // SAFETY: the class name is a literal that ends in a NUL.
    unsafe { parent.child(w!("STATIC"), text, SS_CENTERIMAGE, false, 0) }
}

/// The bar along the bottom, with a text on the left and one on the right.
#[derive(Clone, Copy)]
pub struct StatusBar(Window);

impl StatusBar {
    pub fn create(parent: Window) -> Self {
        // SAFETY: the class name is a literal that ends in a NUL.
        Self(unsafe { parent.child(w!("msctls_statusbar32"), "", WS_VISIBLE | SBARS_SIZEGRIP, false, 0) })
    }

    pub fn window(self) -> Window {
        self.0
    }

    /// Moves the bar to the bottom of its window. The right text gets `right` pixels.
    pub fn arrange(self, right: i32) {
        // SAFETY: the bar ignores the parameters of the size message, and the other one takes a
        // count and that many numbers, which are live for the call.
        unsafe {
            self.0.send(WM_SIZE, 0, 0);
            let edges = [(self.0.client().width - right).max(0), -1];
            self.0.send(SB_SETPARTS, edges.len(), edges.as_ptr() as isize);
        }
    }

    pub fn set_left(self, text: &str) {
        self.set(0, text);
    }

    pub fn set_right(self, text: &str) {
        self.set(1, text);
    }

    fn set(self, part: usize, text: &str) {
        // SAFETY: the text ends in a NUL and is copied.
        unsafe { self.0.send(SB_SETTEXTW, part, wide(text).as_ptr() as isize) };
    }
}
