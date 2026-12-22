//! Tables: list view controls that ask for the text of a cell when they draw it.

use std::cell::RefCell;

use windows_sys::Win32::Foundation::{LPARAM, LRESULT};
use windows_sys::Win32::UI::Controls::{
    HDF_BITMAP_ON_RIGHT, HDF_IMAGE, HDF_SORTDOWN, HDF_SORTUP, HDI_FORMAT, HDI_IMAGE, HDITEMW, HDM_GETITEMW,
    HDM_SETIMAGELIST, HDM_SETITEMW, I_IMAGENONE, LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW,
    LVFI_PARTIAL, LVFI_STRING, LVHITTESTINFO, LVHT_ONITEMICON, LVIF_IMAGE, LVIF_INDENT, LVIF_TEXT, LVIS_FOCUSED,
    LVIS_SELECTED, LVITEMW, LVM_DELETECOLUMN, LVM_ENSUREVISIBLE, LVM_GETCOLUMNWIDTH, LVM_GETHEADER, LVM_GETNEXTITEM,
    LVM_INSERTCOLUMNW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETIMAGELIST, LVM_SETITEMCOUNT,
    LVM_SETITEMSTATE, LVM_SUBITEMHITTEST, LVN_COLUMNCLICK, LVN_GETDISPINFOW, LVN_KEYDOWN, LVN_ODFINDITEMW,
    LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_EX_LABELTIP, LVS_NOSORTHEADER, LVS_OWNERDATA,
    LVS_REPORT, LVS_SHAREIMAGELISTS, LVS_SHOWSELALWAYS, LVS_SINGLESEL, LVSICF_NOSCROLL, LVSIL_SMALL, NM_CLICK,
    NM_DBLCLK, NMITEMACTIVATE, NMLISTVIEW, NMLVDISPINFOW, NMLVFINDITEMW, NMLVKEYDOWN, SetWindowTheme,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_ADD, VK_LEFT, VK_RIGHT, VK_SUBTRACT};
use windows_sys::Win32::UI::WindowsAndMessaging::WS_TABSTOP;
use windows_sys::core::w;

use super::draw::Icons;
use super::window::{Handler, RowUse, Window, scale};
use super::{text_at, wide};
use crate::view::Column;

#[derive(Clone, Copy)]
pub struct List(Window);

impl List {
    /// The most rows a list view can hold. That is 381 GB of pages.
    const MOST_ROWS: usize = 100_000_000;

    pub fn create(parent: Window, id: u16, columns: &[Column], sortable: bool) -> Self {
        let style = LVS_REPORT
            | LVS_OWNERDATA
            | LVS_SINGLESEL
            | LVS_SHOWSELALWAYS
            | LVS_SHAREIMAGELISTS
            | if sortable { 0 } else { LVS_NOSORTHEADER };
        let extended = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP;
        // SAFETY: the class name is a literal that ends in a NUL, and the messages take numbers.
        let list = unsafe {
            let window = parent.child(w!("SysListView32"), "", WS_TABSTOP | style, true, id);
            window.send(LVM_SETEXTENDEDLISTVIEWSTYLE, extended as usize, extended as isize);
            SetWindowTheme(window.handle(), w!("Explorer"), std::ptr::null());
            Self(window)
        };
        // Windows always aligns the very first column left, so there is one more for a moment.
        list.insert_column(0, "", false, 0);
        let dpi = parent.dpi();
        for (at, column) in columns.iter().enumerate() {
            list.insert_column(at + 1, column.title, column.is_number, scale(column.width, dpi));
        }
        // SAFETY: the message takes the number of a column.
        unsafe { list.0.send(LVM_DELETECOLUMN, 0, 0) };
        list
    }

    fn insert_column(self, at: usize, title: &str, right: bool, width: i32) {
        let mut title = wide(title);
        let column = LVCOLUMNW {
            mask: LVCF_TEXT | LVCF_FMT | LVCF_WIDTH,
            fmt: if right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
            cx: width,
            pszText: title.as_mut_ptr(),
            ..Default::default()
        };
        // SAFETY: `column` is live for the call and its text ends in a NUL.
        unsafe { self.0.send(LVM_INSERTCOLUMNW, at, &raw const column as isize) };
    }

    pub fn window(self) -> Window {
        self.0
    }

    /// Sets the number of rows and draws them again, without scrolling.
    pub fn set_rows(self, rows: usize) {
        // SAFETY: the message takes a number and flags.
        unsafe { self.0.send(LVM_SETITEMCOUNT, rows.min(Self::MOST_ROWS), LVSICF_NOSCROLL as isize) };
        self.0.redraw();
    }

    pub fn column_width(self, column: usize) -> i32 {
        // SAFETY: the message takes the number of a column.
        unsafe { self.0.send(LVM_GETCOLUMNWIDTH, column, 0) as i32 }
    }

    pub fn set_column_width(self, column: usize, width: i32) {
        // SAFETY: the message takes the number of a column and a width.
        unsafe { self.0.send(LVM_SETCOLUMNWIDTH, column, width as isize) };
    }

    pub fn selected(self) -> Option<usize> {
        // SAFETY: the message takes a row to start after, -1 for the top, and flags.
        usize::try_from(unsafe { self.0.send(LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize) }).ok()
    }

    /// Selects one row, or none, without scrolling.
    pub fn select(self, row: Option<usize>) {
        let state = |state| LVITEMW { stateMask: LVIS_SELECTED | LVIS_FOCUSED, state, ..Default::default() };
        let (off, on) = (state(0), state(LVIS_SELECTED | LVIS_FOCUSED));
        // SAFETY: both structures are live for the calls. -1 stands for all rows.
        unsafe {
            self.0.send(LVM_SETITEMSTATE, usize::MAX, &raw const off as isize);
            if let Some(row) = row {
                self.0.send(LVM_SETITEMSTATE, row, &raw const on as isize);
            }
        }
    }

    /// Selects a row and scrolls to it.
    pub fn go_to(self, row: usize) {
        self.select(Some(row));
        // SAFETY: the message takes the number of a row and a flag.
        unsafe { self.0.send(LVM_ENSUREVISIBLE, row, 0) };
    }

    fn header(self) -> Window {
        // SAFETY: the message takes nothing and returns a window handle.
        Window::from_handle(unsafe { self.0.send(LVM_GETHEADER, 0, 0) } as *mut _)
    }

    fn change_heading(self, column: usize, change: impl Fn(&mut HDITEMW)) {
        let header = self.header();
        let mut item = HDITEMW { mask: HDI_FORMAT, ..Default::default() };
        // SAFETY: `item` is live for both calls and asks for no text, so it holds no pointers.
        unsafe {
            header.send(HDM_GETITEMW, column, &raw mut item as isize);
            change(&mut item);
            header.send(HDM_SETITEMW, column, &raw const item as isize);
        }
    }

    /// Puts an arrow on the heading of the column the table is sorted by.
    pub fn show_sort(self, columns: usize, sorted: usize, descending: bool) {
        for column in 0..columns {
            self.change_heading(column, |item| {
                item.fmt &= !(HDF_SORTUP | HDF_SORTDOWN);
                if column == sorted {
                    item.fmt |= if descending { HDF_SORTDOWN } else { HDF_SORTUP };
                }
            });
        }
    }

    /// Sets the pictures for rows and headings. Keep them until others are set.
    pub fn set_icons(self, icons: &Icons) {
        // SAFETY: the messages take the handle of an image list.
        unsafe {
            self.0.send(LVM_SETIMAGELIST, LVSIL_SMALL as usize, icons.handle());
            self.header().send(HDM_SETIMAGELIST, 0, icons.handle());
        }
    }

    pub fn set_heading_icon(self, column: usize, icon: i32) {
        self.change_heading(column, |item| {
            item.mask |= HDI_IMAGE;
            item.fmt |= HDF_IMAGE | HDF_BITMAP_ON_RIGHT;
            item.iImage = icon;
        });
    }
}

/// Passes on a notification from a table, and gives the answer for it.
///
/// # Safety
///
/// `code` and `lparam` must come from the same notification message.
pub(super) unsafe fn notify(handler: &dyn Handler, table: u16, code: u32, lparam: LPARAM) -> LRESULT {
    let row = |row: i32| usize::try_from(row).ok();
    match code {
        LVN_GETDISPINFOW => {
            // SAFETY: this notification points to such a structure, which is Windows' own for the
            // length of the call.
            let item = unsafe { &mut (*(lparam as *mut NMLVDISPINFOW)).item };
            if let (Some(row), Some(column)) = (row(item.iItem), row(item.iSubItem)) {
                // SAFETY: Windows filled the structure in.
                unsafe { describe(handler, table, row, column, item) };
            }
        }
        LVN_COLUMNCLICK => {
            // SAFETY: this notification points to such a structure.
            let click = unsafe { &*(lparam as *const NMLISTVIEW) };
            if let Some(column) = row(click.iSubItem) {
                handler.heading_clicked(table, column);
            }
        }
        NM_CLICK | NM_DBLCLK => {
            // SAFETY: this notification points to such a structure.
            let click = unsafe { &*(lparam as *const NMITEMACTIVATE) };
            let mut hit = LVHITTESTINFO { pt: click.ptAction, ..Default::default() };
            // SAFETY: the message takes this structure, which is live for the call.
            unsafe {
                Window::from_handle(click.hdr.hwndFrom).send(LVM_SUBITEMHITTEST, 0, &raw mut hit as isize);
            }
            let on_icon = hit.flags & LVHT_ONITEMICON == LVHT_ONITEMICON && hit.iSubItem == 0;
            if let Some(row) = row(hit.iItem) {
                match (code, on_icon) {
                    // The second click of a fast pair on the icon counts as one more click on it.
                    (_, true) => handler.row_used(table, row, RowUse::IconClicked),
                    (NM_DBLCLK, false) => handler.row_used(table, row, RowUse::DoubleClicked),
                    _ => {}
                }
            }
        }
        LVN_KEYDOWN => {
            // SAFETY: this notification points to such a structure, which Windows packs tightly.
            let (from, key) = unsafe {
                let press = lparam as *const NMLVKEYDOWN;
                ((&raw const (*press).hdr.hwndFrom).read_unaligned(), (&raw const (*press).wVKey).read_unaligned())
            };
            let how = match key {
                VK_RIGHT | VK_ADD => RowUse::Open,
                VK_LEFT | VK_SUBTRACT => RowUse::Close,
                _ => return 0,
            };
            if let Some(row) = List(Window::from_handle(from)).selected() {
                handler.row_used(table, row, how);
            }
        }
        LVN_ODFINDITEMW => {
            const NOT_FOUND: LRESULT = -1;
            // SAFETY: this notification points to such a structure, and with either of these flags
            // that points to a text that ends in a NUL.
            let (typed, from) = unsafe {
                let find = &*(lparam as *const NMLVFINDITEMW);
                if find.lvfi.flags & (LVFI_STRING | LVFI_PARTIAL) == 0 {
                    return NOT_FOUND;
                }
                (text_at(find.lvfi.psz), row(find.iStart).unwrap_or(0))
            };
            return handler.row_starting_with(table, &typed, from).map_or(NOT_FOUND, |row| row as LRESULT);
        }
        _ => {}
    }
    0
}

/// Fills in what a table wants to know about a cell.
///
/// # Safety
///
/// If `item` asks for text, it must point to room for `cchTextMax` characters.
unsafe fn describe(handler: &dyn Handler, table: u16, row: usize, column: usize, item: &mut LVITEMW) {
    thread_local!(static TEXT: RefCell<String> = const { RefCell::new(String::new()) });

    if item.mask & LVIF_TEXT != 0 && !item.pszText.is_null() && item.cchTextMax > 0 {
        // Taken out while in use, so that a call from inside this one finds an empty string.
        let mut text = TEXT.take();
        text.clear();
        handler.cell(table, row, column, &mut text);
        // SAFETY: the caller vouches for the room. Windows owns it, so nothing else refers to it.
        let room = unsafe { std::slice::from_raw_parts_mut(item.pszText, item.cchTextMax as usize) };
        copy_text(&text, room);
        TEXT.set(text);
    }
    if item.mask & (LVIF_IMAGE | LVIF_INDENT) != 0 {
        let (icon, indent) = handler.row_icon(table, row);
        if item.mask & LVIF_IMAGE != 0 {
            item.iImage = icon.unwrap_or(I_IMAGENONE);
        }
        if item.mask & LVIF_INDENT != 0 {
            item.iIndent = indent;
        }
    }
}

/// Copies as much of `text` as fits, with a NUL at the end.
fn copy_text(text: &str, room: &mut [u16]) {
    let Some(last) = room.len().checked_sub(1) else { return };
    let mut length = 0;
    for (to, unit) in room[..last].iter_mut().zip(text.encode_utf16()) {
        *to = unit;
        length += 1;
    }
    room[length] = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cut_to_fit() {
        let copy = |text, room: usize| {
            let mut to = vec![0xFFFF; room];
            copy_text(text, &mut to);
            to
        };
        assert_eq!(copy("ab", 4), [97, 98, 0, 0xFFFF]);
        assert_eq!(copy("abc", 3), [97, 98, 0]);
        assert_eq!(copy("abc", 1), [0]);
        assert_eq!(copy("", 2), [0, 0xFFFF]);
        assert_eq!(copy("abc", 0), []);
    }
}
