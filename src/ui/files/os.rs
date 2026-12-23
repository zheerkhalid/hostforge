//! Small questions to Windows about the mouse, for drag and drop across windows.

use eframe::egui::{pos2, Context, Pos2};

/// The mouse in window coordinates (egui does not see it while another program
/// drags something over the window).
#[cfg(windows)]
pub fn cursor(hwnd: Option<isize>, ctx: &Context) -> Option<Pos2> {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let h = HWND(hwnd? as *mut _);
    let mut p = POINT::default();
    unsafe {
        GetCursorPos(&mut p).ok()?;
        ScreenToClient(h, &mut p).as_bool().then_some(())?;
    }
    let k = ctx.pixels_per_point();
    Some(pos2(p.x as f32 / k, p.y as f32 / k))
}

/// The mouse is over something that is not this window.
#[cfg(windows)]
pub fn left_window(hwnd: Option<isize>) -> bool {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetCursorPos, WindowFromPoint, GA_ROOT};
    let Some(h) = hwnd else { return false };
    let mut p = POINT::default();
    unsafe {
        if GetCursorPos(&mut p).is_err() {
            return false;
        }
        GetAncestor(WindowFromPoint(p), GA_ROOT) != HWND(h as *mut _)
    }
}

#[cfg(not(windows))]
pub fn cursor(_: Option<isize>, _: &Context) -> Option<Pos2> {
    None
}
#[cfg(not(windows))]
pub fn left_window(_: Option<isize>) -> bool {
    false
}
