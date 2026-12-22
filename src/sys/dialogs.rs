//! Message boxes, the Find dialog, and the dialogs that ask for a file.

use std::cell::Cell;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::Controls::Dialogs::{
    FINDMSGSTRINGW, FINDREPLACEW, FR_DIALOGTERM, FR_DOWN, FR_FINDNEXT, FR_MATCHCASE, FR_WHOLEWORD, FindTextW,
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IsDialogMessageW, IsWindow, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MSG, MessageBoxW, RegisterWindowMessageW,
    SetForegroundWindow,
};
use windows_sys::core::w;

use super::window::Window;
use super::{text, wide};
use crate::view::find::Query;

pub fn show_information(owner: Window, title: &str, message: &str) {
    message_box(owner.handle(), title, message, MB_ICONINFORMATION);
}

pub fn show_error(owner: Window, title: &str, message: &str) {
    message_box(owner.handle(), title, message, MB_ICONERROR);
}

/// Tells the user that the Find dialog's text is not there.
pub fn show_not_found(owner: Window, title: &str, message: &str) {
    let dialog = FIND.get();
    // SAFETY: a pointer that is not null is never freed. Windows checks the window handle.
    let find = unsafe { if dialog.is_null() { null_mut() } else { (*dialog).window } };
    message_box(if find.is_null() { owner.handle() } else { find }, title, message, MB_ICONINFORMATION);
}

/// An error with no window to show it over.
pub fn show_error_alone(title: &str, message: &str) {
    message_box(null_mut(), title, message, MB_ICONERROR);
}

fn message_box(owner: HWND, title: &str, message: &str, icon: u32) {
    let (title, message) = (wide(title), wide(message));
    // SAFETY: both texts end in a NUL and live until the box is closed.
    unsafe { MessageBoxW(owner, message.as_ptr(), title.as_ptr(), MB_OK | icon) };
}

/// The Find dialog stays open next to the window, and reads and writes this all the while.
struct FindDialog {
    /// Null while the dialog is closed.
    window: HWND,
    /// The message the dialog sends to its owner.
    message: u32,
    request: FINDREPLACEW,
    text: [u16; 256],
}

thread_local! {
    /// Made the first time the dialog is opened and kept from then on, so that the pointers in it
    /// stay valid. It is only used through this pointer, because Windows writes to it too.
    static FIND: Cell<*mut FindDialog> = const { Cell::new(null_mut()) };
}

/// Opens the Find dialog, or brings it to the front.
pub fn open_find(owner: Window) {
    if FIND.get().is_null() {
        let dialog = FindDialog {
            window: null_mut(),
            // SAFETY: the name is a constant that ends in a NUL.
            message: unsafe { RegisterWindowMessageW(FINDMSGSTRINGW) },
            request: FINDREPLACEW { Flags: FR_DOWN, ..Default::default() },
            text: [0; 256],
        };
        FIND.set(Box::into_raw(Box::new(dialog)));
    }
    let dialog = FIND.get();
    // SAFETY: `dialog` was allocated above and is never freed. The request points to the text
    // beside it and states its size in bytes.
    unsafe {
        if IsWindow((*dialog).window) != 0 {
            SetForegroundWindow((*dialog).window);
            return;
        }
        let choices = (*dialog).request.Flags & (FR_DOWN | FR_MATCHCASE | FR_WHOLEWORD);
        (*dialog).request = FINDREPLACEW {
            lStructSize: size_of::<FINDREPLACEW>() as u32,
            hwndOwner: owner.handle(),
            Flags: choices,
            lpstrFindWhat: (&raw mut (*dialog).text).cast(),
            wFindWhatLen: size_of::<[u16; 256]>() as u16,
            ..Default::default()
        };
        (*dialog).window = FindTextW(&raw mut (*dialog).request);
    }
}

/// Gives a message to the Find dialog if it is meant for it.
pub(super) fn find_dialog_takes(message: &MSG) -> bool {
    let dialog = FIND.get();
    // SAFETY: a pointer that is not null is never freed. Windows checks the window handle.
    unsafe { !dialog.is_null() && !(*dialog).window.is_null() && IsDialogMessageW((*dialog).window, message) != 0 }
}

/// Reads a message from the Find dialog to its owner. Gives the search to make, if it asks for one.
pub(super) fn find_dialog_says(message: u32, lparam: LPARAM) -> Option<Query> {
    let dialog = FIND.get();
    // SAFETY: a pointer that is not null is never freed, and the dialog does not write to it while
    // its message is being handled. The message has to carry the pointer given to the dialog.
    unsafe {
        if dialog.is_null() || message != (*dialog).message || lparam != &raw const (*dialog).request as isize {
            return None;
        }
        let flags = (*dialog).request.Flags;
        if flags & FR_DIALOGTERM != 0 {
            (*dialog).window = null_mut();
        }
        let units = (&raw const (*dialog).text).read();
        (flags & FR_FINDNEXT != 0).then(|| Query {
            text: text(&units),
            match_case: flags & FR_MATCHCASE != 0,
            whole_word: flags & FR_WHOLEWORD != 0,
            backwards: flags & FR_DOWN == 0,
        })
    }
}

/// Asks which snapshot to open.
pub fn ask_open(owner: Window) -> Option<PathBuf> {
    ask_file(owner, "", OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST, false)
}

/// Asks where to save a snapshot.
pub fn ask_save(owner: Window, suggestion: &str) -> Option<PathBuf> {
    ask_file(owner, suggestion, OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST, true)
}

fn ask_file(owner: Window, suggestion: &str, flags: u32, save: bool) -> Option<PathBuf> {
    // The longest path Windows allows.
    let mut path = vec![0u16; 32 * 1024];
    let suggestion = wide(suggestion);
    path[..suggestion.len()].copy_from_slice(&suggestion);
    let mut request = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner.handle(),
        lpstrFilter: w!("Memory snapshots (*.frmap)\0*.frmap\0All files (*.*)\0*.*\0"),
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        lpstrDefExt: w!("frmap"),
        Flags: flags | OFN_HIDEREADONLY | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: `request` and `path` live until the dialog is closed, and the room for the path is
    // stated. The filter is a literal whose list of texts ends in an empty one.
    let picked = unsafe { if save { GetSaveFileNameW(&mut request) } else { GetOpenFileNameW(&mut request) } };
    let length = path.iter().position(|&unit| unit == 0)?;
    (picked != 0 && length > 0).then(|| OsString::from_wide(&path[..length]).into())
}
