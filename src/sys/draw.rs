//! Fonts, small pictures and filled rectangles.

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, CreateFontIndirectW, DC_BRUSH, DeleteDC, DeleteObject, FillRect, GetDC,
    GetStockObject, HDC, HFONT, ReleaseDC, SelectObject, SetDCBrushColor,
};
use windows_sys::Win32::UI::Controls::{
    HIMAGELIST, ILC_COLOR24, ILC_MASK, ImageList_AddMasked, ImageList_Create, ImageList_Destroy,
};
use windows_sys::Win32::UI::HiDpi::SystemParametersInfoForDpi;
use windows_sys::Win32::UI::WindowsAndMessaging::{NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS};

/// A position and size in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Red, green and blue as `0xRRGGBB`.
pub type Color = u32;

/// Windows keeps colors with blue first.
fn windows_color(color: Color) -> u32 {
    color.swap_bytes() >> 8
}

/// Somewhere to draw. Only lent out for the length of a call, so it cannot outlive its target.
pub struct Canvas {
    dc: HDC,
    /// Where the canvas starts on its target.
    left: i32,
    pub width: i32,
    pub height: i32,
}

impl Canvas {
    /// `dc` must stay valid for as long as the canvas does.
    pub(super) fn new(dc: HDC, width: i32, height: i32) -> Self {
        Self { dc, left: 0, width, height }
    }

    pub fn fill(&self, area: Area, color: Color) {
        let left = self.left + area.x;
        let rect = RECT { left, top: area.y, right: left + area.width, bottom: area.y + area.height };
        // SAFETY: Windows checks the handles, and `rect` is a live local.
        unsafe {
            SetDCBrushColor(self.dc, windows_color(color));
            FillRect(self.dc, &rect, GetStockObject(DC_BRUSH));
        }
    }
}

/// The font Windows uses for messages and dialogs.
pub struct Font(HFONT);

impl Font {
    pub fn for_dpi(dpi: u32) -> Self {
        let size = size_of::<NONCLIENTMETRICSW>() as u32;
        let mut metrics = NONCLIENTMETRICSW { cbSize: size, ..Default::default() };
        // SAFETY: `metrics` is a live structure that states its own size, and the font call only
        // reads from it.
        unsafe {
            SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS, size, (&raw mut metrics).cast(), 0, dpi);
            Self(CreateFontIndirectW(&metrics.lfMessageFont))
        }
    }

    pub(super) fn handle(&self) -> HFONT {
        self.0
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        // SAFETY: this font was created here and nothing else deletes it.
        unsafe { DeleteObject(self.0) };
    }
}

/// Small square pictures for tables and their headings.
pub struct Icons(HIMAGELIST);

impl Icons {
    /// Draws `count` pictures of `size` pixels. Whatever `draw` leaves alone is see-through.
    pub fn new(size: i32, count: usize, draw: impl Fn(usize, &Canvas)) -> Self {
        const SEE_THROUGH: Color = 0xFF00FF;
        let count = count as i32;
        // SAFETY: every handle is created here, checked by Windows on each use, and released once.
        // The bitmap is taken out of the device context before the image list copies it.
        unsafe {
            let screen = GetDC(null_mut());
            let dc = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, size * count, size);
            ReleaseDC(null_mut(), screen);
            let before = SelectObject(dc, bitmap);
            for at in 0..count {
                let canvas = Canvas { dc, left: at * size, width: size, height: size };
                canvas.fill(Area { x: 0, y: 0, width: size, height: size }, SEE_THROUGH);
                draw(at as usize, &canvas);
            }
            SelectObject(dc, before);
            DeleteDC(dc);
            let list = ImageList_Create(size, size, ILC_COLOR24 | ILC_MASK, count, 0);
            ImageList_AddMasked(list, bitmap, windows_color(SEE_THROUGH));
            DeleteObject(bitmap);
            Self(list)
        }
    }

    pub(super) fn handle(&self) -> HIMAGELIST {
        self.0
    }
}

impl Drop for Icons {
    fn drop(&mut self) {
        // SAFETY: this list was created here, and tables are told not to delete it themselves.
        unsafe { ImageList_Destroy(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_are_turned_round() {
        assert_eq!(windows_color(0x123456), 0x563412);
        assert_eq!(windows_color(0xFF0000), 0x0000FF);
    }
}
