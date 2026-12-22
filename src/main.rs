// No console window.
#![windows_subsystem = "windows"]

use std::env;

fn main() {
    let mut arguments = env::args_os().skip(1);
    // As in RAMMap, `-o` opens a saved file. Nothing on the command line empties memory.
    match (arguments.next(), arguments.next()) {
        (None, _) => fast_rammap::ui::run(None),
        (Some(switch), Some(file)) if switch == "-o" => fast_rammap::ui::run(Some(file.into())),
        _ => fast_rammap::ui::show_usage(),
    }
}
