//! Windows platform helpers: DXGI display enumeration (maps each monitor to the
//! exact adapter/output pair FFmpeg's `ddagrab` needs), top-level window list,
//! recycle-bin delete and local time.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct DisplayInfo {
    /// Stable id, e.g. "\\.\DISPLAY1".
    pub id: String,
    pub name: String,
    pub gpu: String,
    pub adapter: u32,
    pub output: u32,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub primary: bool,
    #[serde(skip)]
    pub hmonitor: isize,
}

#[derive(Serialize, Clone, Debug)]
pub struct WindowInfo {
    pub hwnd: i64,
    pub title: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

fn wstr(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

#[cfg(windows)]
pub fn list_displays() -> Vec<DisplayInfo> {
    use windows::Win32::Graphics::Dxgi::*;
    let mut out: Vec<DisplayInfo> = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return out;
        };
        let mut a = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let gpu = adapter
                .GetDesc1()
                .map(|d| wstr(&d.Description))
                .unwrap_or_default();
            let mut o = 0u32;
            while let Ok(output) = adapter.EnumOutputs(o) {
                if let Ok(desc) = output.GetDesc() {
                    let r = desc.DesktopCoordinates;
                    let dup = out
                        .iter()
                        .any(|d| d.x == r.left && d.y == r.top && d.width == r.right - r.left);
                    if desc.AttachedToDesktop.as_bool() && !dup {
                        out.push(DisplayInfo {
                            id: wstr(&desc.DeviceName),
                            name: String::new(),
                            gpu: gpu.clone(),
                            adapter: a,
                            output: o,
                            x: r.left,
                            y: r.top,
                            width: r.right - r.left,
                            height: r.bottom - r.top,
                            primary: r.left == 0 && r.top == 0,
                            hmonitor: desc.Monitor.0 as isize,
                        });
                    }
                }
                o += 1;
            }
            a += 1;
        }
    }
    out.sort_by_key(|d| (!d.primary, d.x, d.y));
    for (i, d) in out.iter_mut().enumerate() {
        d.name = format!(
            "Display {}{} — {}×{}",
            i + 1,
            if d.primary { " (primary)" } else { "" },
            d.width,
            d.height
        );
    }
    out
}

#[cfg(windows)]
pub fn list_windows() -> Vec<WindowInfo> {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::*;

    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let list = &mut *(lparam.0 as *mut Vec<WindowInfo>);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOOLWINDOW.0 != 0 {
            return BOOL(1);
        }
        if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
            if !owner.0.is_null() {
                return BOOL(1);
            }
        }
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut core::ffi::c_void,
            4,
        );
        if cloaked != 0 {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            return BOOL(1);
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return BOOL(1);
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(hwnd, &mut buf);
        let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        if title.trim().is_empty() || title == "Program Manager" {
            return BOOL(1);
        }
        list.push(WindowInfo {
            hwnd: hwnd.0 as i64,
            title,
        });
        BOOL(1)
    }

    let mut list: Vec<WindowInfo> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

/// Restores + focuses a window and returns its visible bounds (physical px,
/// virtual-desktop coordinates) plus the HMONITOR it is on.
#[cfg(windows)]
pub fn prepare_window(hwnd: i64) -> Result<(Rect, isize), String> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
    use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let h = HWND(hwnd as isize as *mut core::ffi::c_void);
        if !IsWindow(Some(h)).as_bool() {
            return Err("The selected window no longer exists".into());
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
            std::thread::sleep(std::time::Duration::from_millis(350));
        }
        let _ = SetForegroundWindow(h);
        std::thread::sleep(std::time::Duration::from_millis(150));
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut core::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            GetWindowRect(h, &mut r).map_err(|e| e.to_string())?;
        }
        let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        Ok((
            Rect {
                x: r.left,
                y: r.top,
                w: r.right - r.left,
                h: r.bottom - r.top,
            },
            mon.0 as isize,
        ))
    }
}

/// Moves a file to the Recycle Bin (undoable delete).
#[cfg(windows)]
pub fn recycle(path: &str) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::*;
    let from: Vec<u16> = path.encode_utf16().chain([0u16, 0u16]).collect();
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    if r == 0 {
        Ok(())
    } else {
        Err(format!("Could not delete file (code {r})"))
    }
}

/// Local time as "YYYY-MM-DD HH.MM.SS".
#[cfg(windows)]
pub fn local_stamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}.{:02}.{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

pub fn cpu_cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
}
