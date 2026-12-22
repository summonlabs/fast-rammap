//! Colors and small pictures. The colors are RAMMap's defaults.

use crate::memory::{list, row};
use crate::sys::draw::{Area, Canvas, Color, Icons};
use crate::sys::window::scale;
use crate::view::summary::LIST_ORDER;

/// By row of Use Counts.
const USE_COLORS: [Color; row::COUNT] = [
    0xFFFF80, 0xB0D7FF, 0xDDEEFF, 0xD2D2D2, 0x808000, 0x804000, 0x800000, 0x8080FF, 0xFF80C0, 0x000000, 0x808080,
    0xFFC080, 0xC0C0C0, 0x40FF80,
];

/// By column of Use Counts, from Active on.
const LIST_COLORS: [Color; list::COUNT] =
    [0xBDBD60, 0x849FBD, 0x00C000, 0x008000, 0x600000, 0xA5B1BD, 0x000000, 0xEA0000];

const BACKGROUND: Color = 0xFFFFFF;

/// The picture for a list, by its place among the columns. Rows use their own number.
pub fn list_icon(column: usize) -> i32 {
    (row::COUNT + column) as i32
}

/// Color swatches for the rows and columns of Use Counts.
pub fn swatches(dpi: u32) -> Icons {
    let size = scale(16, dpi);
    let edge = scale(1, dpi);
    let colors = [&USE_COLORS[..], &LIST_COLORS[..]].concat();
    Icons::new(size, colors.len(), |at, canvas| {
        let inside = Area { x: edge, y: edge, width: size - 2 * edge, height: size - 2 * edge };
        canvas.fill(inside, colors[at]);
    })
}

pub const CLOSED: i32 = 0;
pub const OPEN: i32 = 1;

/// The boxes with a plus or minus in front of the files in File Details.
pub fn expanders(dpi: u32) -> Icons {
    const FRAME: Color = 0x808080;
    const SIGN: Color = 0x202020;
    Icons::new(scale(16, dpi), 2, |at, canvas| {
        let line = scale(1, dpi);
        // An odd number of lines wide, so that the sign has a middle to sit on.
        let size = 9 * line;
        let start = (canvas.width - size) / 2;
        let square = |inset: i32| Area {
            x: start + inset * line,
            y: start + inset * line,
            width: size - 2 * inset * line,
            height: size - 2 * inset * line,
        };
        canvas.fill(square(0), FRAME);
        canvas.fill(square(1), BACKGROUND);
        canvas.fill(Area { x: start + 2 * line, y: start + 4 * line, width: 5 * line, height: line }, SIGN);
        if at as i32 == CLOSED {
            canvas.fill(Area { x: start + 4 * line, y: start + 2 * line, width: line, height: 5 * line }, SIGN);
        }
    })
}

/// The bar along the top of Use Counts: memory by list, from left to right.
pub fn paint_lists(canvas: &Canvas, pages: [u64; list::COUNT]) {
    let parts = LIST_ORDER.iter().zip(LIST_COLORS).map(|(&list, color)| (pages[list as usize], color));
    paint_parts(canvas, canvas.width, parts, |start, length| Area {
        x: start,
        y: 0,
        width: length,
        height: canvas.height,
    });
}

/// The bar down the side of Use Counts: memory by use, from top to bottom.
pub fn paint_uses(canvas: &Canvas, pages: [u64; row::COUNT]) {
    paint_parts(canvas, canvas.height, pages.into_iter().zip(USE_COLORS), |start, length| Area {
        x: 0,
        y: start,
        width: canvas.width,
        height: length,
    });
}

fn paint_parts(
    canvas: &Canvas,
    length: i32,
    parts: impl Iterator<Item = (u64, Color)> + Clone,
    area: impl Fn(i32, i32) -> Area,
) {
    let total: u64 = parts.clone().map(|(pages, _)| pages).sum();
    let mut above = 0;
    let mut start = 0;
    for (pages, color) in parts {
        above += pages;
        // From the running total, so that rounding never leaves a gap or adds up.
        let end = (u128::from(above) * length as u128).checked_div(total.into()).unwrap_or(0) as i32;
        canvas.fill(area(start, end - start), color);
        start = end;
    }
    canvas.fill(area(start, length - start), BACKGROUND);
}
