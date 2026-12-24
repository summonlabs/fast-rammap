//! The window: what is shown where, and what each command does.
//!
//! Windows calls the program back while the program calls Windows. So nothing here keeps a borrow
//! while calling a control: data is taken out of its cell first, which only copies a pointer.

mod look;
mod worker;

use std::cell::{Cell, RefCell};
use std::io;
use std::panic;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::memory::ranges::Ranges;
use crate::memory::snapshot::{Snapshot, Totals};
use crate::sys::controls::{ComboBox, StatusBar, Tabs, create_label};
use crate::sys::dialogs;
use crate::sys::draw::{Area, Canvas, Font, Icons};
use crate::sys::list::List;
use crate::sys::nt::{Empty, Status};
use crate::sys::plain;
use crate::sys::window::{self, Handler, MenuItem, RowUse, Shortcut, Window, scale};
use crate::view::files::{FILE_DETAILS, FILE_SUMMARY, FileDetails, FileSummary, Files, Line};
use crate::view::find::{Query, starting_with};
use crate::view::pages::{Field, PHYSICAL_PAGES, PhysicalPages};
use crate::view::summary::{
    LIST_ORDER, PHYSICAL_RANGES, PRIORITY_SUMMARY, PROCESSES, PhysicalRanges, PrioritySummary, Processes, USE_COUNTS,
    UseCounts,
};
use crate::view::{Column, Key, Sort, Table, grouped};
use worker::{Job, News, Worker};

const TITLE: &str = "Fast RAMMap";
/// The title bar of the window.
const WINDOW_TITLE: &str = concat!("Fast RAMMap ", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    UseCounts,
    Processes,
    PrioritySummary,
    PhysicalPages,
    PhysicalRanges,
    FileSummary,
    FileDetails,
}

const TABS: usize = 7;

impl Tab {
    /// In RAMMap's order.
    const ALL: [Self; TABS] = [
        Self::UseCounts,
        Self::Processes,
        Self::PrioritySummary,
        Self::PhysicalPages,
        Self::PhysicalRanges,
        Self::FileSummary,
        Self::FileDetails,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::UseCounts => "Use Counts",
            Self::Processes => "Processes",
            Self::PrioritySummary => "Priority Summary",
            Self::PhysicalPages => "Physical Pages",
            Self::PhysicalRanges => "Physical Ranges",
            Self::FileSummary => "File Summary",
            Self::FileDetails => "File Details",
        }
    }

    fn columns(self) -> &'static [Column] {
        match self {
            Self::UseCounts => &USE_COUNTS,
            Self::Processes => &PROCESSES,
            Self::PrioritySummary => &PRIORITY_SUMMARY,
            Self::PhysicalPages => &PHYSICAL_PAGES,
            Self::PhysicalRanges => &PHYSICAL_RANGES,
            Self::FileSummary => &FILE_SUMMARY,
            Self::FileDetails => &FILE_DETAILS,
        }
    }

    /// How the table is sorted at first, if it can be sorted.
    fn first_sort(self) -> Option<Sort> {
        match self {
            Self::Processes => Some(Processes::FIRST_SORT),
            Self::FileSummary => Some(FileSummary::FIRST_SORT),
            Self::FileDetails => Some(FileDetails::FIRST_SORT),
            _ => None,
        }
    }

    /// The number of the table's control.
    fn id(self) -> u16 {
        control::FIRST_TABLE + self as u16
    }

    fn from_id(id: u16) -> Option<Self> {
        Self::ALL.get(usize::from(id.checked_sub(control::FIRST_TABLE)?)).copied()
    }
}

/// Numbers of the controls. Zero is for those that need none, and 1 and 2 stand for the Enter and
/// Esc keys.
mod control {
    pub const FIRST_TABLE: u16 = 10;
    pub const LIST_BAR: u16 = 50;
    pub const USE_BAR: u16 = 51;
    pub const FILTER_FIELD: u16 = 52;
    pub const FILTER_VALUE: u16 = 53;
}

mod command {
    /// Windows sends these two for the Enter and Esc keys.
    pub const ENTER: u16 = 1;
    pub const ESCAPE: u16 = 2;
    pub const OPEN: u16 = 100;
    pub const SAVE: u16 = 101;
    pub const FIND: u16 = 102;
    pub const REFRESH: u16 = 103;
    pub const EXIT: u16 = 104;
    pub const ABOUT: u16 = 105;
    pub const NEXT_TAB: u16 = 106;
    pub const PREVIOUS_TAB: u16 = 107;
    pub const EMPTY_ALL: u16 = 109;
    pub const EMPTY: u16 = 110;
}

/// The commands on the Empty menu in RAMMap's order, each with what the status bar calls it. Empty All
/// runs them in this order too: the first three move pages to the standby list, which comes after.
const EMPTY: [(Empty, &str, &str); 5] = [
    (Empty::WorkingSets, "Empty &Working Sets", "working sets"),
    (Empty::SystemWorkingSet, "Empty &System Working Set", "system working set"),
    (Empty::ModifiedPageList, "Empty &Modified Page List", "modified page list"),
    (Empty::StandbyList, "Empty Standby &List", "standby list"),
    (Empty::Priority0StandbyList, "Empty Priority &0 Standby List", "priority 0 standby list"),
];

const MENUS: [(&str, &[MenuItem]); 3] = [
    (
        "&File",
        &[
            MenuItem::Command(command::OPEN, "&Open...\tCtrl+O"),
            MenuItem::Command(command::SAVE, "&Save...\tCtrl+S"),
            MenuItem::Line,
            MenuItem::Command(command::FIND, "&Find...\tCtrl+F"),
            MenuItem::Line,
            MenuItem::Command(command::REFRESH, "&Refresh\tF5"),
            MenuItem::Line,
            MenuItem::Command(command::EXIT, "E&xit"),
        ],
    ),
    (
        "&Empty",
        &[
            MenuItem::Command(command::EMPTY_ALL, "Empty &All"),
            MenuItem::Line,
            MenuItem::Command(command::EMPTY, EMPTY[0].1),
            MenuItem::Command(command::EMPTY + 1, EMPTY[1].1),
            MenuItem::Command(command::EMPTY + 2, EMPTY[2].1),
            MenuItem::Command(command::EMPTY + 3, EMPTY[3].1),
            MenuItem::Command(command::EMPTY + 4, EMPTY[4].1),
        ],
    ),
    ("&Help", &[MenuItem::Command(command::ABOUT, "&About Fast RAMMap")]),
];

const fn shortcut(key: u16, control: bool, shift: bool, command: u16) -> Shortcut {
    Shortcut { key, control, shift, command }
}

const F5: u16 = 0x74;
const TAB_KEY: u16 = 0x09;

const SHORTCUTS: [Shortcut; 6] = [
    shortcut(F5, false, false, command::REFRESH),
    shortcut(b'O' as u16, true, false, command::OPEN),
    shortcut(b'S' as u16, true, false, command::SAVE),
    shortcut(b'F' as u16, true, false, command::FIND),
    shortcut(TAB_KEY, true, false, command::NEXT_TAB),
    shortcut(TAB_KEY, true, true, command::PREVIOUS_TAB),
];

/// What is known about memory at the moment.
#[derive(Clone, Default)]
struct Data {
    totals: Option<Totals>,
    ranges: Arc<Ranges>,
    /// Empty until the first scan is done.
    files: Files,
    is_counted: bool,
}

struct App {
    window: Window,
    tabs: Tabs,
    lists: [List; TABS],
    list_bar: Window,
    use_bar: Window,
    filter_label: Window,
    filter_field: ComboBox,
    filter_is: Window,
    filter_value: ComboBox,
    status: StatusBar,

    dpi: Cell<u32>,
    font: RefCell<Font>,
    /// Pictures for Use Counts and for File Details.
    icons: RefCell<(Icons, Icons)>,

    worker: Worker,
    /// How many readings the worker has been asked for that are not done.
    readings: Cell<u32>,
    data: RefCell<Data>,
    /// Made when a tab is first shown, and dropped when there is new data.
    tables: RefCell<[Option<Arc<dyn Table>>; TABS]>,
    use_counts: RefCell<Option<Arc<UseCounts>>>,
    file_details: RefCell<Arc<FileDetails>>,
    /// What to select in a table when it is next shown.
    selections: Cell<[Option<Key>; TABS]>,

    sorts: Cell<[Sort; TABS]>,
    /// Keys of the files that are open in File Details.
    open_files: RefCell<Vec<u64>>,
    filter: RefCell<Option<(Field, String)>>,
    /// The values to pick from belong to older data.
    values_are_old: Cell<bool>,
    /// Goes in front of the next report in the status bar.
    note: RefCell<String>,
}

/// Opens the window and returns when it is closed. Shows this PC's memory, or a saved file.
pub fn run(file: Option<PathBuf>) {
    // The program ends after this, so a mistake in it is seen and never turns into wrong numbers.
    panic::set_hook(Box::new(|details| {
        let message = format!("Fast RAMMap has a bug and must close. This is where:\n\n{details}");
        dialogs::show_error_alone(TITLE, &message);
    }));
    // The worker starts before the window is made, so that the two overlap.
    let readings = u32::from(file.is_none());
    let first = file.map_or(Job::Read { in_stages: true }, Job::Open);
    let worker = Worker::start().inspect(|worker| worker.send(first));
    let Some(app) = worker.ok().and_then(|worker| App::create(worker, readings)) else {
        dialogs::show_error_alone(TITLE, "Windows could not create the window. It may be out of memory.");
        return;
    };
    let window = app.window;
    window::run(window, Rc::new(app), &SHORTCUTS);
}

/// Explains the command line.
pub fn show_usage() {
    let message = "Usage: fast-rammap [-o <file>]\n\nWithout a file it shows this PC's memory. \
                   With -o it opens a saved file.";
    dialogs::show_error_alone(TITLE, message);
}

impl App {
    fn create(worker: Worker, readings: u32) -> Option<Self> {
        let window = window::create_main(WINDOW_TITLE, (1080, 720), &MENUS)?;
        let dpi = window.dpi();
        let tabs = Tabs::create(window, Tab::ALL.iter().map(|tab| tab.title()));
        let lists = Tab::ALL.map(|tab| List::create(window, tab.id(), tab.columns(), tab.first_sort().is_some()));
        let unsorted = Sort { column: usize::MAX, descending: false };
        let app = Self {
            window,
            tabs,
            lists,
            list_bar: window::create_panel(window, control::LIST_BAR),
            use_bar: window::create_panel(window, control::USE_BAR),
            filter_label: create_label(window, "Filter:"),
            filter_field: ComboBox::create(window, control::FILTER_FIELD, false),
            filter_is: create_label(window, "is"),
            filter_value: ComboBox::create(window, control::FILTER_VALUE, true),
            status: StatusBar::create(window),
            dpi: Cell::new(dpi),
            font: RefCell::new(Font::for_dpi(dpi)),
            icons: RefCell::new((look::swatches(dpi), look::expanders(dpi))),
            worker,
            readings: Cell::new(readings),
            data: RefCell::default(),
            tables: RefCell::default(),
            use_counts: RefCell::default(),
            file_details: RefCell::default(),
            selections: Cell::default(),
            sorts: Cell::new(Tab::ALL.map(|tab| tab.first_sort().unwrap_or(unsorted))),
            open_files: RefCell::default(),
            filter: RefCell::default(),
            values_are_old: Cell::new(true),
            note: RefCell::default(),
        };
        for tab in Tab::ALL {
            app.show_sort(tab);
        }
        for column in 0..LIST_ORDER.len() {
            // Usage and Total come before the lists.
            app.list(Tab::UseCounts).set_heading_icon(column + 2, look::list_icon(column));
        }
        let fields: Vec<&str> = std::iter::once("<Column>").chain(Field::ALL.map(|(_, name)| name)).collect();
        app.filter_field.set_values(&fields);
        app.filter_field.select(0);
        app.use_font_and_icons();
        app.status.set_left("Reading memory...");
        app.show_tab();
        app.worker.wake(window);
        Some(app)
    }

    fn tab(&self) -> Tab {
        Tab::ALL[self.tabs.selected().min(TABS - 1)]
    }

    fn list(&self, tab: Tab) -> List {
        self.lists[tab as usize]
    }

    // Data and tables.

    fn table(&self, tab: Tab) -> Arc<dyn Table> {
        if let Some(table) = &self.tables.borrow()[tab as usize] {
            return Arc::clone(table);
        }
        let table = self.make_table(tab);
        self.tables.borrow_mut()[tab as usize] = Some(Arc::clone(&table));
        table
    }

    fn make_table(&self, tab: Tab) -> Arc<dyn Table> {
        let data = self.data.borrow().clone();
        let sort = self.sorts.get()[tab as usize];
        let snapshot = &data.files.snapshot;
        match tab {
            Tab::UseCounts => {
                let counted = data.is_counted.then(|| Arc::clone(snapshot));
                let table = Arc::new(UseCounts::new(data.totals.unwrap_or_default(), counted));
                self.use_counts.replace(Some(Arc::clone(&table)));
                table
            }
            Tab::Processes => Arc::new(Processes::new(Arc::clone(snapshot), sort)),
            Tab::PrioritySummary => Arc::new(PrioritySummary(data.totals.unwrap_or_default())),
            Tab::PhysicalPages => {
                let filter = self.filter.borrow().clone();
                let filter = filter.as_ref().map(|(field, value)| (*field, value.as_str()));
                Arc::new(PhysicalPages::new(data.files, filter))
            }
            Tab::PhysicalRanges => Arc::new(PhysicalRanges(data.ranges)),
            Tab::FileSummary => Arc::new(FileSummary::new(data.files, sort)),
            Tab::FileDetails => {
                let table = Arc::new(FileDetails::new(data.files, sort, &self.open_files.borrow()));
                self.file_details.replace(Arc::clone(&table));
                table
            }
        }
    }

    /// Takes away a table that is out of date. What is selected in it stays selected in the next.
    fn retire_table(&self, tab: Tab) -> Option<Arc<dyn Table>> {
        let old = self.tables.borrow_mut()[tab as usize].take()?;
        let mut selections = self.selections.get();
        selections[tab as usize] = self.list(tab).selected().and_then(|row| old.key(row));
        self.selections.set(selections);
        Some(old)
    }

    /// Draws the table of the open tab.
    fn show_table(&self) {
        let tab = self.tab();
        let list = self.list(tab);
        let table = self.table(tab);
        list.set_rows(table.rows());
        let mut selections = self.selections.get();
        if let Some(key) = selections[tab as usize].take() {
            self.selections.set(selections);
            list.select(table.row_of(key));
        }
        self.show_count(tab, table.rows());
        if tab == Tab::UseCounts {
            self.list_bar.redraw();
            self.use_bar.redraw();
        }
    }

    /// Makes the table of the open tab again, after a change in how it is sorted or filtered.
    fn update_table(&self) {
        let old = self.retire_table(self.tab());
        self.show_table();
        self.worker.send(Job::Discard(Box::new(old)));
    }

    fn use_data(&self, data: Data) {
        let old = self.data.replace(data);
        self.values_are_old.set(true);
        let tables = Tab::ALL.map(|tab| self.retire_table(tab));
        let (counts, details) = (self.use_counts.take(), self.file_details.take());
        self.show_table();
        self.worker.send(Job::Discard(Box::new((old, tables, counts, details))));
    }

    fn read_news(&self) {
        while let Some(news) = self.worker.next_news() {
            match news {
                News::Totals(totals, ranges) => {
                    self.use_data(Data { totals: Some(totals), ranges, ..Data::default() });
                }
                News::Counted(files) => self.use_files(files),
                News::Complete(files, time) => {
                    self.readings.set(self.readings.get() - 1);
                    let report = report(&files, time);
                    self.window.set_text(WINDOW_TITLE);
                    self.use_files(files);
                    if self.readings.get() == 0 {
                        self.status.set_left(&format!("{}{report}", self.note.take()));
                    }
                }
                News::ReadFailed(status) => {
                    self.readings.set(self.readings.get() - 1);
                    self.show_read_error(status);
                }
                News::Emptied(what, refused) => self.show_emptied(&what, &refused),
                News::Found(table, query, row) => self.show_found(&table, &query, row),
                News::Saved(path, result) => match result {
                    Ok(()) => self.status.set_left(&format!("Saved as {}", path.display())),
                    Err(error) => self.show_file_error("save", &path, &error),
                },
                News::Opened(path, result) => match result {
                    Ok(files) => {
                        let name = path.file_name().unwrap_or_default().display();
                        self.window.set_text(&format!("{name} - {WINDOW_TITLE}"));
                        self.use_files(files);
                        self.status.set_left("Showing a saved file. Press F5 to read this PC's memory.");
                    }
                    Err(error) => self.show_file_error("open", &path, &error),
                },
            }
        }
    }

    fn use_files(&self, files: Files) {
        let snapshot = &files.snapshot;
        let (totals, ranges) = (Some(snapshot.totals), Arc::clone(&snapshot.ranges));
        self.use_data(Data { totals, ranges, files, is_counted: true });
    }

    fn show_read_error(&self, status: Status) {
        self.note.take();
        self.status.set_left(&format!("Could not read memory. {status}"));
        if status.is_access_denied() {
            dialogs::show_error(
                self.window,
                TITLE,
                "Windows only lets administrators see how memory is used.\n\n\
                 Close Fast RAMMap, right-click it and choose Run as administrator.",
            );
        }
    }

    fn read_memory(&self) {
        if self.readings.get() == 0 {
            self.readings.set(1);
            self.status.set_left("Reading memory...");
            let in_stages = !self.data.borrow().is_counted;
            self.worker.send(Job::Read { in_stages });
        }
    }

    fn empty(&self, what: Vec<Empty>) {
        self.readings.set(self.readings.get() + 1);
        self.status.set_left(&format!("Emptying {}...", empty_name(&what)));
        self.worker.send(Job::Empty(what));
    }

    fn show_emptied(&self, what: &[Empty], refused: &[(Empty, Status)]) {
        if refused.is_empty() {
            self.note.replace(format!("Emptied {}. ", empty_name(what)));
            return;
        }
        let messages: Vec<String> = refused
            .iter()
            .map(|&(what, status)| format!("Windows did not empty {}.\n\n{status}", empty_name(&[what])))
            .collect();
        dialogs::show_error(self.window, TITLE, &messages.join("\n\n"));
    }

    // Files.

    fn save(&self) {
        let files = self.data.borrow().files.clone();
        // There is nothing to save until the first reading is done.
        if files.names.is_empty() {
            return;
        }
        if let Some(path) = dialogs::ask_save(self.window, "memory.frmap") {
            self.status.set_left("Saving...");
            self.worker.send(Job::Save(path, files));
        }
    }

    fn open(&self) {
        if let Some(path) = dialogs::ask_open(self.window) {
            self.status.set_left("Opening...");
            self.worker.send(Job::Open(path));
        }
    }

    fn show_file_error(&self, what: &str, path: &Path, error: &io::Error) {
        let message = format!("Could not {what} {}", path.display());
        self.status.set_left(&message);
        dialogs::show_error(self.window, TITLE, &format!("{message}\n\n{}.", plain(error)));
    }

    // Finding.

    fn start_find(&self, query: &Query) {
        let tab = self.tab();
        self.worker.send(Job::Find {
            table: self.table(tab),
            columns: tab.columns().len(),
            query: query.clone(),
            from: self.list(tab).selected(),
        });
    }

    fn show_found(&self, table: &Arc<dyn Table>, query: &Query, row: Option<usize>) {
        let tab = self.tab();
        let is_shown = self.tables.borrow()[tab as usize].as_ref().is_some_and(|shown| Arc::ptr_eq(shown, table));
        match row {
            Some(row) if is_shown => self.list(tab).go_to(row),
            Some(_) => {}
            None => dialogs::show_not_found(self.window, TITLE, &format!("Cannot find \"{}\"", query.text)),
        }
    }

    // The filter on Physical Pages.

    fn field(&self) -> Option<Field> {
        // The first entry stands for no filter.
        let at = self.filter_field.selected()?.checked_sub(1)?;
        Field::ALL.get(at).map(|&(field, _)| field)
    }

    fn change_field(&self) {
        let field = self.field();
        self.values_are_old.set(true);
        self.filter_value.set_values::<&str>(&[]);
        self.filter_value.window().set_text("");
        self.filter_value.set_hint(match field {
            None => "",
            Some(Field::Offset | Field::VirtualAddress) => "Type a value such as 0x1000 and press Enter",
            Some(_) => "Pick a value, or type one and press Enter",
        });
        self.use_filter(None);
    }

    /// Fills the list of values just before it drops down.
    fn fill_values(&self) {
        if self.values_are_old.replace(false) {
            let files = self.data.borrow().files.clone();
            let values = self.field().map(|field| field.choices(&files)).unwrap_or_default();
            let text = self.filter_value.text();
            self.filter_value.set_values(&values);
            self.filter_value.window().set_text(&text);
        }
    }

    fn filter_by(&self, value: String) {
        let is_set = !value.trim().is_empty();
        self.use_filter(self.field().filter(|_| is_set).map(|field| (field, value)));
    }

    fn use_filter(&self, filter: Option<(Field, String)>) {
        if self.filter.replace(filter.clone()) != filter {
            self.update_table();
        }
    }

    // File Details.

    fn use_file_row(&self, row: usize, how: Option<RowUse>) {
        let details = Arc::clone(&self.file_details.borrow());
        let is_open = match details.line(row) {
            Some(Line::File { is_open, .. }) => is_open,
            Some(Line::Page(_)) => {
                if how == Some(RowUse::Close) {
                    self.list(Tab::FileDetails).go_to(details.file_row(row));
                }
                return;
            }
            None => return,
        };
        let open = match how {
            Some(RowUse::Open) => true,
            Some(RowUse::Close) => false,
            _ => !is_open,
        };
        let Some(key) = details.file_key(row).filter(|_| open != is_open) else { return };
        {
            let mut files = self.open_files.borrow_mut();
            files.retain(|&file| file != key);
            if open {
                files.push(key);
            }
        }
        self.update_table();
    }

    // How it looks.

    fn use_font_and_icons(&self) {
        let font = self.font.borrow();
        let controls = [
            self.tabs.window(),
            self.filter_label,
            self.filter_field.window(),
            self.filter_is,
            self.filter_value.window(),
            self.status.window(),
        ];
        for control in controls.into_iter().chain(self.lists.map(List::window)) {
            control.set_font(&font);
        }
        let icons = self.icons.borrow();
        self.list(Tab::UseCounts).set_icons(&icons.0);
        self.list(Tab::FileDetails).set_icons(&icons.1);
    }

    fn show_sort(&self, tab: Tab) {
        let Sort { column, descending } = self.sorts.get()[tab as usize];
        self.list(tab).show_sort(tab.columns().len(), column, descending);
    }

    fn show_count(&self, tab: Tab, rows: usize) {
        let data = self.data.borrow().clone();
        let count = |number: usize, one: &str, more: &str| match number {
            1 => format!("1 {one}"),
            _ => format!("{} {more}", grouped(number as u64)),
        };
        let text = match tab {
            Tab::Processes => count(rows, "process", "processes"),
            Tab::FileSummary => count(rows, "file", "files"),
            Tab::FileDetails => count(data.files.snapshot.scan.files.len(), "file", "files"),
            Tab::PhysicalPages => count(rows, "page", "pages"),
            Tab::UseCounts | Tab::PrioritySummary | Tab::PhysicalRanges => String::new(),
        };
        self.status.set_right(if data.is_counted { &text } else { "" });
    }

    /// Shows the controls of the open tab and hides those of the others.
    fn show_tab(&self) {
        let open = self.tab();
        self.arrange();
        for tab in Tab::ALL {
            let visible = tab == open;
            self.list(tab).window().show(visible);
            match tab {
                Tab::UseCounts => [self.list_bar, self.use_bar].iter().for_each(|bar| bar.show(visible)),
                Tab::PhysicalPages => self.filter_row().iter().for_each(|control| control.show(visible)),
                _ => {}
            }
        }
        self.show_table();
    }

    fn filter_row(&self) -> [Window; 4] {
        [self.filter_label, self.filter_field.window(), self.filter_is, self.filter_value.window()]
    }

    fn move_tab(&self, by: usize) {
        self.tabs.select((self.tabs.selected() + by) % TABS);
        self.show_tab();
        self.focused();
    }

    /// Puts the controls of the open tab in their places.
    fn arrange(&self) {
        let pixels = |length| scale(length, self.dpi.get());
        self.status.arrange(pixels(180));
        let client = self.window.client();
        let gap = pixels(8);
        let width = client.width - 2 * gap;
        let strip = self.tabs.strip_height();
        self.tabs.window().place(Area { x: gap, y: gap, width, height: strip });

        let top = gap + strip + pixels(4);
        let bottom = client.height - self.status.window().height() - gap;
        let list = self.list(self.tab()).window();
        match self.tab() {
            Tab::UseCounts => {
                let bar = pixels(32);
                let (left, below) = (gap + bar + gap, top + bar + gap);
                let (wide, tall) = (client.width - gap - left, bottom - below);
                self.list_bar.place(Area { x: left, y: top, width: wide, height: bar });
                self.use_bar.place(Area { x: gap, y: below, width: bar, height: tall });
                list.place(Area { x: left, y: below, width: wide, height: tall });
            }
            Tab::PhysicalPages => {
                let row = self.filter_field.window().height();
                let y = bottom - row;
                list.place(Area { x: gap, y: top, width, height: y - gap - top });
                let widths = [pixels(40), pixels(130), pixels(20)];
                let mut x = gap;
                for (control, width) in self.filter_row().into_iter().zip(widths) {
                    control.place(Area { x, y, width, height: row });
                    x += width + pixels(4);
                }
                let value = Area { x, y, width: client.width - gap - x, height: row };
                self.filter_value.window().place(value);
            }
            _ => list.place(Area { x: gap, y: top, width, height: bottom - top }),
        }
    }
}

fn empty_name(what: &[Empty]) -> String {
    match EMPTY.iter().find(|entry| what == [entry.0]) {
        Some((.., name)) => format!("the {name}"),
        None => "all five".to_owned(),
    }
}

/// What the status bar says about a finished scan.
fn report(files: &Files, time: Duration) -> String {
    let Snapshot { scan, .. } = &*files.snapshot;
    let pages = grouped(scan.pages.len() as u64);
    let mut text = format!("Full scan of {pages} pages took {:.2} s.", time.as_secs_f64());
    if scan.unread > 0 {
        text += &format!(" Windows gave no answer about {} of them.", grouped(scan.unread));
    }
    text
}

impl Handler for App {
    fn resized(&self) {
        // The height is zero while the window is minimized.
        if self.window.client().height > 0 {
            self.arrange();
        }
    }

    fn dpi_changed(&self) {
        let old = self.dpi.replace(self.window.dpi());
        let dpi = self.dpi.get();
        // The old ones go when they are no longer in use, which is at the end of this function.
        let _font = self.font.replace(Font::for_dpi(dpi));
        let _icons = self.icons.replace((look::swatches(dpi), look::expanders(dpi)));
        self.use_font_and_icons();
        for tab in Tab::ALL {
            for column in 0..tab.columns().len() {
                let width = i64::from(self.list(tab).column_width(column)) * i64::from(dpi) / i64::from(old);
                self.list(tab).set_column_width(column, width as i32);
            }
        }
        self.arrange();
        self.window.redraw();
    }

    fn command(&self, command: u16) {
        match command {
            command::ENTER if self.filter_value.window().has_focus() => self.filter_by(self.filter_value.text()),
            command::ENTER if self.tab() == Tab::FileDetails => {
                if let Some(row) = self.list(Tab::FileDetails).selected() {
                    self.use_file_row(row, None);
                }
            }
            command::ESCAPE if self.filter_value.window().has_focus() => self.focused(),
            command::OPEN => self.open(),
            command::SAVE => self.save(),
            command::FIND => dialogs::open_find(self.window),
            command::REFRESH => self.read_memory(),
            command::EXIT => self.window.close(),
            command::ABOUT => dialogs::show_information(self.window, &format!("About {TITLE}"), ABOUT),
            command::NEXT_TAB => self.move_tab(1),
            command::PREVIOUS_TAB => self.move_tab(TABS - 1),
            command::EMPTY_ALL => self.empty(EMPTY.iter().map(|entry| entry.0).collect()),
            _ => {
                let at = usize::from(command.wrapping_sub(command::EMPTY));
                if let Some(&(what, ..)) = EMPTY.get(at) {
                    self.empty(vec![what]);
                }
            }
        }
    }

    fn focused(&self) {
        self.list(self.tab()).window().focus();
    }

    fn woken(&self) {
        self.read_news();
    }

    fn tab_changed(&self) {
        self.show_tab();
    }

    fn picked(&self, combo_box: u16) {
        match combo_box {
            control::FILTER_FIELD => self.change_field(),
            control::FILTER_VALUE => self.filter_by(self.filter_value.selected_text().unwrap_or_default()),
            _ => {}
        }
    }

    fn dropping_down(&self, combo_box: u16) {
        if combo_box == control::FILTER_VALUE {
            self.fill_values();
        }
    }

    fn find(&self, query: &Query) {
        self.start_find(query);
    }

    fn paint(&self, panel: u16, canvas: &Canvas) {
        let Some(table) = self.use_counts.borrow().clone() else { return };
        match panel {
            control::LIST_BAR => look::paint_lists(canvas, table.by_list()),
            control::USE_BAR => look::paint_uses(canvas, table.by_use()),
            _ => {}
        }
    }

    fn cell(&self, table: u16, row: usize, column: usize, out: &mut String) {
        if let Some(tab) = Tab::from_id(table) {
            self.table(tab).cell(row, column, out);
        }
    }

    fn row_starting_with(&self, table: u16, text: &str, from: usize) -> Option<usize> {
        // Physical Pages is too long to go through at every key. Find does that in the background.
        let tab = Tab::from_id(table).filter(|&tab| tab != Tab::PhysicalPages)?;
        starting_with(&*self.table(tab), text, from)
    }

    fn row_icon(&self, table: u16, row: usize) -> (Option<i32>, i32) {
        match Tab::from_id(table) {
            // The last row is the total and has no color.
            Some(Tab::UseCounts) => (Some(row as i32).filter(|_| row + 1 < self.table(Tab::UseCounts).rows()), 0),
            Some(Tab::FileDetails) => match self.file_details.borrow().line(row) {
                Some(Line::File { is_open: true, .. }) => (Some(look::OPEN), 0),
                Some(Line::File { is_open: false, .. }) => (Some(look::CLOSED), 0),
                _ => (None, 1),
            },
            _ => (None, 0),
        }
    }

    fn heading_clicked(&self, table: u16, column: usize) {
        let Some(tab) = Tab::from_id(table) else { return };
        // The columns of File Details after the first two are about single pages.
        if tab == Tab::FileDetails && column > 1 {
            return;
        }
        let mut sorts = self.sorts.get();
        sorts[tab as usize] = sorts[tab as usize].clicked(column, tab.columns());
        self.sorts.set(sorts);
        self.show_sort(tab);
        self.update_table();
    }

    fn row_used(&self, table: u16, row: usize, how: RowUse) {
        if Tab::from_id(table) == Some(Tab::FileDetails) {
            self.use_file_row(row, Some(how));
        }
    }
}

const ABOUT: &str = concat!(
    "Fast RAMMap ",
    env!("CARGO_PKG_VERSION"),
    "\n\nShows how Windows is using physical memory, laid out like RAMMap by Mark Russinovich and \
     Bryce Cogswell of Sysinternals. It is a separate program and is not made or endorsed by \
     Microsoft.\n\nThe layouts of the Windows calls it makes come from System Informer (phnt) and from \
     MemInfo by Pavel Yosifovich and Alex Ionescu, both under the MIT license. Saved files are \
     compressed with lz4_flex, also under the MIT license."
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_commands_have_names() {
        assert_eq!(empty_name(&[Empty::StandbyList]), "the standby list");
        assert_eq!(empty_name(&EMPTY.map(|entry| entry.0)), "all five");
    }
}
