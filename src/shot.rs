//! Screenshots of HostForge's own window only (PrintWindow on its HWND), for
//! `--screenshot`. The rest of the screen is never captured.

#[cfg(windows)]
pub fn capture_window(hwnd: isize, path: &std::path::Path) -> Result<(), String> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    unsafe {
        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        let mut r = RECT::default();
        GetClientRect(hwnd, &mut r).map_err(|e| e.to_string())?;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 {
            return Err("the window has no size".into());
        }
        let wdc = GetDC(hwnd);
        let mem = CreateCompatibleDC(wdc);
        let bmp = CreateCompatibleBitmap(wdc, w, h);
        let old = SelectObject(mem, bmp);
        // PW_CLIENTONLY | PW_RENDERFULLCONTENT (needed for OpenGL content).
        let ok = PrintWindow(hwnd, mem, PRINT_WINDOW_FLAGS(3)).as_bool();
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
        ReleaseDC(hwnd, wdc);
        if !ok || lines == 0 {
            return Err("PrintWindow failed".into());
        }
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2);
            px[3] = 255;
        }
        if let Some(p) = path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        image::save_buffer(path, &buf, w as u32, h as u32, image::ColorType::Rgba8).map_err(|e| e.to_string())
    }
}

#[cfg(not(windows))]
pub fn capture_window(_: isize, _: &std::path::Path) -> Result<(), String> {
    Err("Windows only".into())
}
