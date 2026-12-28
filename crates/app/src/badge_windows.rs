//! The number on the taskbar button, drawn here rather than by the UI library.
//!
//! The picture is sixteen pixels wide on a screen that is not scaled. A round
//! mark leaves "99+" about twelve of them, and a font made that small is a
//! smudge. So the mark is a pill as wide as the picture once there are three
//! signs in it, and where a font has too few pixels the signs are drawn pixel
//! by pixel.

use std::cell::{Cell, RefCell};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, CreateBitmap,
            CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CENTER,
            DT_NOCLIP, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FW_BOLD, GdiFlush, HGDIOBJ,
            OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            Threading::GetCurrentThreadId,
        },
        UI::{
            HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
            Shell::{DefSubclassProc, ITaskbarList3, RemoveWindowSubclass, SetWindowSubclass, TaskbarList},
            WindowsAndMessaging::{
                CreateIconIndirect, DestroyIcon, EnumThreadWindows, GW_OWNER, GWL_EXSTYLE, GetWindow,
                GetWindowLongPtrW, HICON, ICONINFO, RegisterWindowMessageW, SM_CXSMICON, WM_DPICHANGED,
                WM_NCDESTROY, WS_EX_TOOLWINDOW,
            },
        },
    },
    core::{BOOL, HSTRING, Result, w},
};

thread_local! {
    static COUNT: Cell<u32> = const { Cell::new(0) };
    static BUTTON_CREATED: Cell<u32> = const { Cell::new(0) };
}

/// Puts a count on the taskbar button of every window, or takes it off.
pub fn show(count: u32) {
    COUNT.set(count);
    refresh();
}

/// Puts the count on the buttons again, for a window that has just opened.
pub fn refresh() {
    if BUTTON_CREATED.get() == 0 {
        // SAFETY: a valid string.
        BUTTON_CREATED.set(unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) });
    }
    for window in windows() {
        // SAFETY: a window of this thread. Adding it again changes nothing,
        // and it is taken off as the window is destroyed.
        unsafe {
            let _ = SetWindowSubclass(window, Some(watch), SUBCLASS, 0);
        }
        apply(window);
    }
}

const SUBCLASS: usize = 0x9EA4;

/// The shell makes a window's button some time after the window, and again when
/// Explorer restarts, both without what was on it. At another scale the picture
/// is another size.
unsafe extern "system" fn watch(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: passes on what it was given.
    let result = unsafe { DefSubclassProc(window, message, wparam, lparam) };
    if message == WM_NCDESTROY {
        // SAFETY: added by `refresh`.
        unsafe {
            let _ = RemoveWindowSubclass(window, Some(watch), SUBCLASS);
        }
    } else if message == BUTTON_CREATED.get() || message == WM_DPICHANGED {
        apply(window);
    }
    result
}

/// The windows of this thread that have a button on the taskbar.
fn windows() -> Vec<HWND> {
    unsafe extern "system" fn look(window: HWND, found: LPARAM) -> BOOL {
        // SAFETY: plain calls on a window the enumeration just named, and
        // `found` is the cell below, which outlives the enumeration.
        unsafe {
            let owned = GetWindow(window, GW_OWNER).is_ok_and(|owner| !owner.is_invalid());
            let tool = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
            if !owned && !tool {
                (*(found.0 as *const RefCell<Vec<HWND>>)).borrow_mut().push(window);
            }
        }
        true.into()
    }
    let found = RefCell::new(Vec::new());
    // SAFETY: see above.
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(look), LPARAM(&raw const found as isize));
    }
    found.into_inner()
}

fn apply(window: HWND) {
    if let Err(e) = overlay(window, COUNT.get()) {
        log::debug!("no badge on the taskbar yet: {e}");
    }
}

fn overlay(window: HWND, count: u32) -> Result<()> {
    // SAFETY: COM is set up on the UI thread, which is where this runs. The
    // taskbar copies the icon, so it goes away here whatever came of it.
    unsafe {
        let taskbar: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
        taskbar.HrInit()?;
        if count == 0 {
            return taskbar.SetOverlayIcon(window, HICON::default(), None);
        }
        let label = label(count);
        let size = GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(window).max(96)).max(16) as usize;
        let icon = icon(&picture(&label, size), size)?;
        let set = taskbar.SetOverlayIcon(window, icon, &HSTRING::from(label));
        let _ = DestroyIcon(icon);
        set
    }
}

fn label(count: u32) -> String {
    if count > 99 { "99+".into() } else { count.to_string() }
}

/// An icon of a square picture.
fn icon(pixels: &[u32], size: usize) -> Result<HICON> {
    // Nothing is cut out by the mask; the picture has its own transparency.
    // Its rows are padded to two bytes.
    let mask = vec![0u8; size.div_ceil(16) * 2 * size];
    let side = size as i32;
    // SAFETY: both bitmaps are of the size their bits are, and the icon has
    // copies of them.
    unsafe {
        let color = CreateBitmap(side, side, 1, 32, Some(pixels.as_ptr().cast()));
        let mask = CreateBitmap(side, side, 1, 1, Some(mask.as_ptr().cast()));
        let icon = CreateIconIndirect(&ICONINFO { fIcon: true.into(), hbmMask: mask, hbmColor: color, ..Default::default() });
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        icon
    }
}

const RED: [f32; 3] = [196., 43., 28.];

/// The mark with its number, `size` square, as `0xAARRGGBB`.
fn picture(label: &str, size: usize) -> Vec<u32> {
    let side = size as f32;
    // Round for one sign or two, and for more as high as it has to be.
    let height = if label.len() > 2 { (side * 0.75).round() } else { side };
    let top = ((side - height) / 2.).floor();
    let radius = if label.len() > 2 { height * 0.4 } else { height / 2. };
    let text = if size < 20 { pixel_text(label, size) } else { font_text(label, size, height) };

    let mut pixels = Vec::with_capacity(size * size);
    for y in 0..size {
        for x in 0..size {
            // How far outside the corners' circles the middle of the pixel is.
            let away = |at: f32, from: f32, to: f32| (from + radius - at).max(at - (to - radius)).max(0.);
            let dx = away(x as f32 + 0.5, 0., side);
            let dy = away(y as f32 + 0.5, top, top + height);
            let alpha = (radius - dx.hypot(dy) + 0.5).clamp(0., 1.);
            let ink = f32::from(text[y * size + x]) / 255.;
            let [r, g, b] = RED.map(|c| (c + (255. - c) * ink).round() as u32);
            pixels.push(((alpha * 255.).round() as u32) << 24 | r << 16 | g << 8 | b);
        }
    }
    pixels
}

/// The signs a badge has, seven pixels high.
const SIGNS: [(char, [&str; 7]); 11] = [
    ('0', [".##.", "#..#", "#..#", "#..#", "#..#", "#..#", ".##."]),
    ('1', [".#.", "##.", ".#.", ".#.", ".#.", ".#.", "###"]),
    ('2', [".##.", "#..#", "...#", "..#.", ".#..", "#...", "####"]),
    ('3', ["###.", "...#", "...#", ".##.", "...#", "...#", "###."]),
    ('4', ["#..#", "#..#", "#..#", "####", "...#", "...#", "...#"]),
    ('5', ["####", "#...", "###.", "...#", "...#", "...#", "###."]),
    ('6', [".##.", "#...", "#...", "###.", "#..#", "#..#", ".##."]),
    ('7', ["####", "...#", "...#", "..#.", "..#.", ".#..", ".#.."]),
    ('8', [".##.", "#..#", "#..#", ".##.", "#..#", "#..#", ".##."]),
    ('9', [".##.", "#..#", "#..#", ".###", "...#", "...#", ".##."]),
    ('+', ["...", "...", ".#.", "###", ".#.", "...", "..."]),
];

/// How much of each pixel the text covers, with [`SIGNS`].
fn pixel_text(label: &str, size: usize) -> Vec<u8> {
    let signs: Vec<&[&str; 7]> =
        label.chars().filter_map(|c| SIGNS.iter().find(|(sign, _)| *sign == c)).map(|(_, rows)| rows).collect();
    let width = signs.iter().map(|rows| rows[0].len() + 1).sum::<usize>().saturating_sub(1);
    let (mut left, top) = ((size - width) / 2, (size - 7) / 2);
    let mut ink = vec![0; size * size];
    for rows in signs {
        for (y, row) in rows.iter().enumerate() {
            for (x, _) in row.bytes().enumerate().filter(|(_, sign)| *sign == b'#') {
                ink[(top + y) * size + left + x] = 255;
            }
        }
        left += rows[0].len() + 1;
    }
    ink
}

/// The same in the system's font, as large as fits the mark.
fn font_text(label: &str, size: usize, height: f32) -> Vec<u8> {
    let side = size as i32;
    let format = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: side,
            biHeight: -side,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ink = vec![0; size * size];
    // SAFETY: draws into a bitmap of its own, which is read after GDI has
    // finished and before it is released.
    unsafe {
        let dc = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        let Ok(bitmap) = CreateDIBSection(Some(dc), &format, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return ink;
        };
        let old = SelectObject(dc, HGDIOBJ(bitmap.0));
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, windows::Win32::Foundation::COLORREF(0x00FF_FFFF));
        let mut text: Vec<u16> = label.encode_utf16().collect();
        for font_height in (1..=side * 7 / 10).rev() {
            let font = CreateFontW(
                -font_height, 0, 0, 0, FW_BOLD.0 as i32, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, w!("Segoe UI"),
            );
            let old_font = SelectObject(dc, HGDIOBJ(font.0));
            let mut room = RECT { left: 0, top: 0, right: side, bottom: side };
            DrawTextW(dc, &mut text, &mut room, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP);
            SelectObject(dc, old_font);
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = GdiFlush();
            let drawn = std::slice::from_raw_parts_mut(bits.cast::<u32>(), size * size);
            // White on black, so that any channel is the coverage.
            let coverage: Vec<u8> = drawn.iter().map(|pixel| (pixel >> 8) as u8).collect();
            if let Some(centered) = centered(&coverage, size, label.len() > 2, height) {
                ink = centered;
                break;
            }
            drawn.fill(0);
        }
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(dc);
    }
    ink
}

/// The text moved to the middle by what it paints, or `None` if it is too
/// large for the mark.
fn centered(ink: &[u8], size: usize, wide: bool, height: f32) -> Option<Vec<u8>> {
    let (mut left, mut top, mut right, mut bottom) = (size, size, 0, 0);
    // Fainter pixels are only the soft edge of the text.
    for (at, _) in ink.iter().enumerate().filter(|(_, ink)| **ink >= 64) {
        let (x, y) = (at % size, at / size);
        (left, right) = (left.min(x), right.max(x + 1));
        (top, bottom) = (top.min(y), bottom.max(y + 1));
    }
    if left >= right {
        return None;
    }
    let (w, h, side) = ((right - left) as f32, (bottom - top) as f32, size as f32);
    let fits = match wide {
        true => w <= side * 0.875 && h <= height * 0.7,
        false => w.hypot(h) <= side * 0.875,
    };
    if !fits {
        return None;
    }
    let shift = |from: usize, to: usize| ((size - (to - from)) / 2) as isize - from as isize;
    let (dx, dy) = (shift(left, right), shift(top, bottom));
    Some(
        (0..size * size)
            .map(|at| {
                let x = (at % size).checked_add_signed(-dx).filter(|x| *x < size);
                let y = (at / size).checked_add_signed(-dy).filter(|y| *y < size);
                x.zip(y).map_or(0, |(x, y)| ink[y * size + x])
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn past_two_digits_the_number_is_only_that_there_are_more() {
        assert_eq!(label(7), "7");
        assert_eq!(label(99), "99");
        assert_eq!(label(100), "99+");
    }

    #[test]
    fn the_text_stays_inside_the_mark_at_every_scale() {
        for size in [16, 18, 20, 24, 28, 32, 40, 48] {
            for label in ["1", "7", "10", "42", "88", "99+"] {
                let pixels = picture(label, size);
                let mut written = 0;
                for (at, pixel) in pixels.iter().enumerate() {
                    let (alpha, green) = (pixel >> 24, pixel >> 8 & 0xFF);
                    // Green is 43 on the mark and 255 in the text.
                    if green > 150 {
                        written += 1;
                        assert_eq!(alpha, 255, "{label} at {size}: text on the edge at {}, {}", at % size, at / size);
                    }
                }
                assert!(written >= size / 3 * label.len(), "{label} at {size}: {written} pixels of text");
            }
        }
    }

    #[test]
    fn at_the_smallest_size_the_signs_are_apart() {
        // A column without any text between each two signs, which is what a
        // font that small does not leave.
        let ink = pixel_text("99+", 16);
        let used: Vec<bool> = (0..16).map(|x| (0..16).any(|y| ink[y * 16 + x] > 0)).collect();
        let signs = used.windows(2).filter(|pair| !pair[0] && pair[1]).count();
        assert_eq!(signs, 3);
    }

    #[test]
    fn an_icon_is_made_of_the_picture() {
        let icon = icon(&picture("99+", 16), 16).unwrap();
        // SAFETY: made just above.
        unsafe { DestroyIcon(icon) }.unwrap();
    }

    /// Writes the pictures to a file, to look at.
    #[test]
    #[ignore = "writes a file"]
    fn sheet() {
        let mut lines = String::new();
        for (label, size) in [("7", 16), ("42", 16), ("99+", 16), ("99+", 20), ("99+", 24), ("99+", 32)] {
            let pixels: Vec<String> = picture(label, size).iter().map(u32::to_string).collect();
            lines += &format!("{label};{size};{}\n", pixels.join(","));
        }
        std::fs::write(std::env::var("PEAKMAIL_BADGES").unwrap(), lines).unwrap();
    }
}
