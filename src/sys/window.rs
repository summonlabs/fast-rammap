//! The main window, its events, and what every window and control can do.
//!
//! Windows checks window handles itself: a call on a window that is gone does nothing. That is
//! why the handle can be copied freely and why these functions are safe.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, COLOR_3DFACE, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromRect, MonitorFromWindow, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{NMHDR, TCN_SELCHANGE};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ACCEL, AppendMenuW, CBN_DROPDOWN, CBN_SELCHANGE, CW_USEDEFAULT, CreateAcceleratorTableW, CreateMenu,
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FCONTROL, FSHIFT, FVIRTKEY,
    GWLP_ID, GetClientRect, GetMessageW, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, IDC_ARROW, IsChild,
    IsDialogMessageW, IsWindowVisible, LoadCursorW, LoadIconW, MF_POPUP, MF_SEPARATOR, MF_STRING, MINMAXINFO, MSG,
    PostMessageW, PostQuitMessage, RegisterClassExW, SW_HIDE, SW_SHOWDEFAULT, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED,
    SW_SHOWNA, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW, ShowWindow,
    TranslateAcceleratorW, TranslateMessage, WA_INACTIVE, WINDOWPLACEMENT, WM_ACTIVATE, WM_APP, WM_COMMAND, WM_DESTROY,
    WM_DPICHANGED, WM_ENDSESSION, WM_GETMINMAXINFO, WM_NOTIFY, WM_PAINT, WM_PRINTCLIENT, WM_SETFOCUS, WM_SETFONT,
    WM_SIZE, WNDCLASSEXW, WPF_RESTORETOMAXIMIZED, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_CLIENTEDGE,
    WS_OVERLAPPEDWINDOW,
};
use windows_sys::core::{PCWSTR, w};

use super::draw::{Area, Canvas, Font};
use super::settings::Placement;
use super::{dialogs, list, wide};
use crate::view::find::Query;

/// What Windows tells the program. All calls come on the thread that made the window, and many
/// come from inside another call into Windows. So an implementation must be ready to be called
/// again at any point where it calls Windows, and must not hold a borrow there.
pub trait Handler {
    /// The window has a new size.
    fn resized(&self);
    /// The window has moved to a display with another scale.
    fn dpi_changed(&self);
    /// A menu entry or keyboard shortcut was used.
    fn command(&self, command: u16);
    /// The window was given the keyboard and has to pass it on to a control.
    fn focused(&self);
    /// Another thread called [`Waker::wake`].
    fn woken(&self);
    fn tab_changed(&self);
    /// A value was picked from the list of a combo box.
    fn picked(&self, combo_box: u16);
    /// The list of a combo box is about to be shown.
    fn dropping_down(&self, combo_box: u16);
    fn find(&self, query: &Query);
    fn paint(&self, panel: u16, canvas: &Canvas);
    /// Writes the text of a cell to `out`, which is empty.
    fn cell(&self, table: u16, row: usize, column: usize, out: &mut String);
    /// The first row from `from` on that starts with what the user typed, going round at the end.
    fn row_starting_with(&self, table: u16, text: &str, from: usize) -> Option<usize>;
    /// The picture in front of a row, and how far the row is indented.
    fn row_icon(&self, table: u16, row: usize) -> (Option<i32>, i32);
    fn heading_clicked(&self, table: u16, column: usize);
    fn row_used(&self, table: u16, row: usize, how: RowUse);
}

/// What was done to a row of a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowUse {
    IconClicked,
    DoubleClicked,
    /// The right arrow or plus key.
    Open,
    /// The left arrow or minus key.
    Close,
}

thread_local! {
    static HANDLER: RefCell<Option<Rc<dyn Handler>>> = const { RefCell::new(None) };
    /// The control to give the keyboard back to when the window becomes active again.
    static LAST_FOCUS: Cell<HWND> = const { Cell::new(null_mut()) };
    /// The window was maximized when it was last closed.
    static OPEN_MAXIMIZED: Cell<bool> = const { Cell::new(false) };
}

fn handler() -> Option<Rc<dyn Handler>> {
    HANDLER.try_with(|handler| handler.borrow().clone()).ok().flatten()
}

/// The handle of a window or control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window(HWND);

impl Window {
    pub(super) fn from_handle(handle: HWND) -> Self {
        Self(handle)
    }

    pub(super) fn handle(self) -> HWND {
        self.0
    }

    /// Creates a control inside this window.
    ///
    /// # Safety
    ///
    /// `class` must be text that ends in a NUL.
    pub(super) unsafe fn child(self, class: PCWSTR, text: &str, style: u32, edge: bool, id: u16) -> Self {
        let text = wide(text);
        let extended = if edge { WS_EX_CLIENTEDGE } else { 0 };
        let style = WS_CHILD | WS_CLIPSIBLINGS | style;
        // SAFETY: the caller vouches for `class`, `text` ends in a NUL, and a child window takes
        // its number in place of a menu.
        Self(unsafe {
            CreateWindowExW(
                extended,
                class,
                text.as_ptr(),
                style,
                0,
                0,
                0,
                0,
                self.0,
                id as usize as *mut c_void,
                GetModuleHandleW(null()),
                null(),
            )
        })
    }

    /// # Safety
    ///
    /// The parameters must be what the message calls for. Pointers must stay valid for the call.
    pub(super) unsafe fn send(self, message: u32, wparam: usize, lparam: isize) -> isize {
        // SAFETY: the caller vouches for the parameters.
        unsafe { SendMessageW(self.0, message, wparam, lparam) }
    }

    pub fn show(self, visible: bool) {
        // SAFETY: Windows checks the handle.
        unsafe { ShowWindow(self.0, if visible { SW_SHOWNA } else { SW_HIDE }) };
    }

    pub fn place(self, area: Area) {
        let (width, height) = (area.width.max(0), area.height.max(0));
        // SAFETY: Windows checks the handle.
        unsafe { SetWindowPos(self.0, null_mut(), area.x, area.y, width, height, SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    /// The inside of the window.
    pub fn client(self) -> Area {
        let mut rect = RECT::default();
        // SAFETY: `rect` is a live local.
        unsafe { GetClientRect(self.0, &mut rect) };
        Area { x: 0, y: 0, width: rect.right, height: rect.bottom }
    }

    /// The outer height of the window or control.
    pub fn height(self) -> i32 {
        let mut rect = RECT::default();
        // SAFETY: `rect` is a live local.
        unsafe { GetWindowRect(self.0, &mut rect) };
        rect.bottom - rect.top
    }

    /// Pixels per inch of the display the window is on. 96 is 100%.
    pub fn dpi(self) -> u32 {
        // SAFETY: Windows checks the handle.
        match unsafe { GetDpiForWindow(self.0) } {
            0 => 96,
            dpi => dpi,
        }
    }

    pub fn redraw(self) {
        // SAFETY: Windows checks the handle, and no rectangle means the whole window.
        unsafe { InvalidateRect(self.0, null(), 1) };
    }

    pub fn set_text(self, text: &str) {
        let text = wide(text);
        // SAFETY: `text` ends in a NUL and is copied.
        unsafe { SetWindowTextW(self.0, text.as_ptr()) };
    }

    /// The control keeps using the font, so keep it until another one is set.
    pub fn set_font(self, font: &Font) {
        // SAFETY: the message takes a font handle, which Windows checks when it is used.
        unsafe { self.send(WM_SETFONT, font.handle() as usize, 1) };
    }

    pub fn focus(self) {
        // SAFETY: Windows checks the handle.
        unsafe { SetFocus(self.0) };
    }

    /// The window or one of its controls has the keyboard.
    pub fn has_focus(self) -> bool {
        // SAFETY: takes handles only.
        unsafe {
            let focus = GetFocus();
            focus == self.0 || IsChild(self.0, focus) != 0
        }
    }

    pub fn close(self) {
        // SAFETY: Windows checks the handle, and refuses windows of another thread.
        unsafe { DestroyWindow(self.0) };
    }
}

/// Lets another thread tell the window that there is news.
#[derive(Clone, Default)]
pub struct Waker(Arc<AtomicPtr<c_void>>);

impl Waker {
    /// Sets which window to wake, and wakes it for news that came before.
    pub fn attach(&self, window: Window) {
        self.0.store(window.0, Ordering::Release);
        self.wake();
    }

    pub fn wake(&self) {
        let window = self.0.load(Ordering::Acquire);
        if !window.is_null() {
            // SAFETY: Windows checks the handle, and the message carries no pointers.
            unsafe { PostMessageW(window, WM_APP, 0, 0) };
        }
    }
}

pub enum MenuItem {
    /// A command and its text. `&` marks the letter that picks it.
    Command(u16, &'static str),
    Line,
}

pub struct Shortcut {
    /// A virtual key code, which for letters is the capital letter.
    pub key: u16,
    pub control: bool,
    pub shift: bool,
    pub command: u16,
}

const MAIN_CLASS: PCWSTR = w!("FastRammap");
const PANEL_CLASS: PCWSTR = w!("FastRammapPanel");

/// Creates the main window, hidden, where it was last time. `size` is for the first time, on a
/// display at 100%.
pub fn create_main(title: &str, size: (i32, i32), menus: &[(&str, &[MenuItem])]) -> Option<Window> {
    // The first icon in the program's resources.
    const ICON: PCWSTR = 1 as PCWSTR;

    let title = wide(title);
    // SAFETY: the class structures and texts are live for the calls, both window procedures have
    // the right signature, and numbers stand in for names where Windows allows it.
    let window = unsafe {
        let module = GetModuleHandleW(null());
        let class = |name, procedure| WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: module,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: name,
            ..Default::default()
        };
        RegisterClassExW(&WNDCLASSEXW {
            hIcon: LoadIconW(module, ICON),
            hbrBackground: (COLOR_3DFACE + 1) as usize as *mut c_void,
            ..class(MAIN_CLASS, main_procedure as unsafe extern "system" fn(_, _, _, _) -> _)
        });
        RegisterClassExW(&class(PANEL_CLASS, panel_procedure));
        CreateWindowExW(
            0,
            MAIN_CLASS,
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            null_mut(),
            create_menu(menus),
            module,
            null(),
        )
    };
    if window.is_null() {
        return None;
    }
    match Placement::load().filter(|placement| can_be_reached(placement.area)) {
        Some(Placement { area, maximized }) => {
            // Going to a display with another scale can change the size, so set it again there.
            Window(window).place(area);
            Window(window).place(area);
            OPEN_MAXIMIZED.set(maximized);
        }
        None => set_first_size(window, size),
    }
    Some(Window(window))
}

/// Whether part of the title bar would be on a display. The one it was on may be gone.
fn can_be_reached(Area { x, y, width, height }: Area) -> bool {
    const TITLE_BAR: i32 = 24;
    let title = RECT { left: x, top: y, right: x + width, bottom: y + height.min(TITLE_BAR) };
    // SAFETY: `title` is a live local.
    !unsafe { MonitorFromRect(&title, MONITOR_DEFAULTTONULL) }.is_null()
}

/// Where the window is, for the next time it is opened.
fn placement(window: HWND) -> Option<Placement> {
    let mut state = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    let mut rect = RECT::default();
    let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: the structures are live locals, and those that must state their size do.
    unsafe {
        if GetWindowPlacement(window, &mut state) == 0 || GetWindowRect(window, &mut rect) == 0 {
            return None;
        }
        GetMonitorInfoW(MonitorFromRect(&state.rcNormalPosition, MONITOR_DEFAULTTONEAREST), &mut monitor);
    }
    let minimized = state.showCmd == SW_SHOWMINIMIZED as u32;
    let maximized = state.showCmd == SW_SHOWMAXIMIZED as u32 || minimized && state.flags & WPF_RESTORETOMAXIMIZED != 0;
    if minimized || maximized {
        // This one is measured from the corner of the display that the taskbar leaves free.
        let (right, down) = (monitor.rcWork.left - monitor.rcMonitor.left, monitor.rcWork.top - monitor.rcMonitor.top);
        let RECT { left, top, right: end, bottom } = state.rcNormalPosition;
        rect = RECT { left: left + right, top: top + down, right: end + right, bottom: bottom + down };
    }
    let area = Area { x: rect.left, y: rect.top, width: rect.right - rect.left, height: rect.bottom - rect.top };
    Some(Placement { area, maximized })
}

fn remember_placement(window: HWND) {
    if let Some(placement) = placement(window) {
        placement.save();
    }
}

fn create_menu(menus: &[(&str, &[MenuItem])]) -> *mut c_void {
    // SAFETY: the menus are created here and passed on to the bar, which goes to the window that
    // deletes it. Each text ends in a NUL and is copied.
    unsafe {
        let bar = CreateMenu();
        for (title, items) in menus {
            let menu = CreatePopupMenu();
            for item in *items {
                match item {
                    MenuItem::Command(id, text) => {
                        AppendMenuW(menu, MF_STRING, usize::from(*id), wide(text).as_ptr());
                    }
                    MenuItem::Line => {
                        AppendMenuW(menu, MF_SEPARATOR, 0, null());
                    }
                }
            }
            AppendMenuW(bar, MF_POPUP, menu as usize, wide(title).as_ptr());
        }
        bar
    }
}

/// Makes the window this size at the scale of its display, but no larger than the display.
fn set_first_size(window: HWND, (width, height): (i32, i32)) {
    let mut rect = RECT::default();
    let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: both structures are live locals, and `monitor` states its own size.
    unsafe {
        GetWindowRect(window, &mut rect);
        GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut monitor);
    }
    let work = monitor.rcWork;
    let dpi = Window(window).dpi();
    let width = scale(width, dpi).min(work.right - work.left);
    let height = scale(height, dpi).min(work.bottom - work.top);
    let x = rect.left.min(work.right - width).max(work.left);
    let y = rect.top.min(work.bottom - height).max(work.top);
    Window(window).place(Area { x, y, width, height });
}

/// A length for a display at 100%, in pixels at this scale.
pub fn scale(length: i32, dpi: u32) -> i32 {
    (length * dpi as i32 + 48) / 96
}

/// An empty control that the handler draws.
pub fn create_panel(parent: Window, id: u16) -> Window {
    // SAFETY: the class name is a literal that ends in a NUL.
    unsafe { parent.child(PANEL_CLASS, "", 0, false, id) }
}

/// Shows the window and passes events to `handler` until the window is closed.
pub fn run(window: Window, handler: Rc<dyn Handler>, shortcuts: &[Shortcut]) {
    HANDLER.set(Some(Rc::clone(&handler)));
    handler.resized();
    let keys: Vec<ACCEL> = shortcuts
        .iter()
        .map(|shortcut| ACCEL {
            fVirt: FVIRTKEY | if shortcut.control { FCONTROL } else { 0 } | if shortcut.shift { FSHIFT } else { 0 },
            key: shortcut.key,
            cmd: shortcut.command,
        })
        .collect();
    let mut message = MSG::default();
    // SAFETY: `keys` and `message` are live and of the size stated. Windows checks the handles.
    // Every message is passed on as it was received.
    unsafe {
        let keys = CreateAcceleratorTableW(keys.as_ptr(), keys.len() as i32);
        ShowWindow(window.0, if OPEN_MAXIMIZED.get() { SW_SHOWMAXIMIZED } else { SW_SHOWDEFAULT });
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            let handled = dialogs::find_dialog_takes(&message)
                || TranslateAcceleratorW(window.0, keys, &message) != 0
                || IsDialogMessageW(window.0, &message) != 0;
            if !handled {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    HANDLER.set(None);
}

fn low(value: usize) -> u16 {
    value as u16
}

fn high(value: usize) -> u16 {
    (value >> 16) as u16
}

unsafe extern "system" fn main_procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: Windows calls this with a message and its parameters. Those that are pointers are
    // valid until it returns, and are used only for the message they belong to.
    unsafe {
        let Some(handler) = handler() else {
            return DefWindowProcW(window, message, wparam, lparam);
        };
        match message {
            WM_SIZE => handler.resized(),
            WM_DPICHANGED => {
                let to = *(lparam as *const RECT);
                Window(window).place(Area {
                    x: to.left,
                    y: to.top,
                    width: to.right - to.left,
                    height: to.bottom - to.top,
                });
                handler.dpi_changed();
            }
            WM_GETMINMAXINFO => {
                let dpi = Window(window).dpi();
                let limits = &mut *(lparam as *mut MINMAXINFO);
                limits.ptMinTrackSize.x = scale(620, dpi);
                limits.ptMinTrackSize.y = scale(320, dpi);
            }
            WM_COMMAND if lparam == 0 => handler.command(low(wparam)),
            WM_COMMAND if u32::from(high(wparam)) == CBN_SELCHANGE => handler.picked(low(wparam)),
            WM_COMMAND if u32::from(high(wparam)) == CBN_DROPDOWN => handler.dropping_down(low(wparam)),
            WM_NOTIFY => {
                let header = &*(lparam as *const NMHDR);
                if header.code == TCN_SELCHANGE {
                    handler.tab_changed();
                } else {
                    return list::notify(&*handler, header.idFrom as u16, header.code, lparam);
                }
            }
            WM_ACTIVATE if u32::from(low(wparam)) == WA_INACTIVE => {
                LAST_FOCUS.set(GetFocus());
                return DefWindowProcW(window, message, wparam, lparam);
            }
            WM_SETFOCUS => {
                let last = LAST_FOCUS.get();
                if IsChild(window, last) != 0 && IsWindowVisible(last) != 0 {
                    SetFocus(last);
                } else {
                    handler.focused();
                }
            }
            WM_APP => handler.woken(),
            // Windows is shutting down and ends the program without closing the window.
            WM_ENDSESSION if wparam != 0 => remember_placement(window),
            WM_DESTROY => {
                remember_placement(window);
                PostQuitMessage(0);
            }
            _ => {
                if let Some(query) = dialogs::find_dialog_says(message, lparam) {
                    handler.find(&query);
                    return 0;
                }
                return DefWindowProcW(window, message, wparam, lparam);
            }
        }
        0
    }
}

unsafe extern "system" fn panel_procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let paint = |dc| {
        if let Some(handler) = handler() {
            let Area { width, height, .. } = Window(window).client();
            // SAFETY: Windows checks the handle.
            let id = unsafe { GetWindowLongPtrW(window, GWLP_ID) } as u16;
            handler.paint(id, &Canvas::new(dc, width, height));
        }
    };
    // SAFETY: painting is begun and ended here, and the device context is used only in between.
    unsafe {
        match message {
            WM_PAINT => {
                let mut painting = PAINTSTRUCT::default();
                paint(BeginPaint(window, &mut painting));
                EndPaint(window, &painting);
                0
            }
            // Someone wants a picture of the panel, such as a screenshot program.
            WM_PRINTCLIENT => {
                paint(wparam as *mut c_void);
                0
            }
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}
