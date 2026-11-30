//! The few Win32 calls the inspector makes.

use std::{
   ffi::c_void,
   io::Write as _,
};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
   x: i32,
   y: i32,
}

#[repr(C)]
#[derive(Default)]
struct Rect {
   left:   i32,
   top:    i32,
   right:  i32,
   bottom: i32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
   fn GetCurrentProcess() -> *mut c_void;
   fn GetCurrentProcessId() -> u32;
   fn ReadProcessMemory(
      process: *mut c_void,
      addr: *const c_void,
      buf: *mut c_void,
      len: usize,
      read: *mut usize,
   ) -> i32;
   fn FreeLibraryAndExitThread(module: *mut c_void, code: u32) -> !;
}

#[link(name = "user32")]
unsafe extern "system" {
   fn GetCursorPos(point: *mut Point) -> i32;
   fn WindowFromPoint(point: Point) -> *mut c_void;
   fn GetAncestor(hwnd: *mut c_void, flags: u32) -> *mut c_void;
   fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
   fn ScreenToClient(hwnd: *mut c_void, point: *mut Point) -> i32;
   fn GetClientRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
   fn GetDpiForWindow(hwnd: *mut c_void) -> u32;
   fn EnumWindows(callback: extern "system" fn(*mut c_void, isize) -> i32, param: isize) -> i32;
   fn SendMessageTimeoutW(
      hwnd: *mut c_void,
      msg: u32,
      wparam: usize,
      lparam: isize,
      flags: u32,
      ms: u32,
      result: *mut usize,
   ) -> isize;
   fn GetClassNameW(hwnd: *mut c_void, name: *mut u16, len: i32) -> i32;
}

/// Reads a word without faulting on unmapped memory.
pub fn read_usize(addr: usize) -> Option<usize> {
   let mut value = 0usize;
   let mut read = 0usize;
   // SAFETY: ReadProcessMemory checks `addr` and writes at most 8 bytes into
   // `value`.
   let ok = unsafe {
      ReadProcessMemory(
         GetCurrentProcess(),
         addr as *const c_void,
         (&raw mut value).cast(),
         size_of::<usize>(),
         &raw mut read,
      )
   };
   (ok != 0 && read == size_of::<usize>()).then_some(value)
}

/// Reads `len` bytes without faulting on unmapped memory.
pub fn read_bytes(addr: usize, len: usize) -> Option<Vec<u8>> {
   let mut buf = vec![0u8; len];
   let mut read = 0usize;
   // SAFETY: ReadProcessMemory checks `addr` and writes at most `len` bytes
   // into `buf`.
   let ok = unsafe {
      ReadProcessMemory(
         GetCurrentProcess(),
         addr as *const c_void,
         buf.as_mut_ptr().cast(),
         len,
         &raw mut read,
      )
   };
   (ok != 0 && read == len).then_some(buf)
}

/// Where the mouse is over one of this process's windows.
#[derive(Clone)]
pub struct Cursor {
   /// In the window's logical pixels, as GPUI lays out.
   pub x:      f32,
   pub y:      f32,
   /// The client area, in logical pixels.
   pub width:  f32,
   pub height: f32,
   /// Physical pixels per logical pixel.
   pub scale:  f32,
   /// The client area's top left on screen, in physical pixels.
   pub left:   i32,
   pub top:    i32,
}

pub fn cursor() -> Option<Cursor> {
   const GA_ROOT: u32 = 2;
   let mut point = Point::default();
   // SAFETY: plain user32 calls on out-params owned here; a stale window
   // handle only makes them fail.
   unsafe {
      if GetCursorPos(&raw mut point) == 0 {
         return None;
      }
      let hwnd = GetAncestor(WindowFromPoint(point), GA_ROOT);
      let mut pid = 0;
      GetWindowThreadProcessId(hwnd, &raw mut pid);
      if hwnd.is_null() || pid != GetCurrentProcessId() {
         return None;
      }
      let screen = point;
      let mut rect = Rect::default();
      if ScreenToClient(hwnd, &raw mut point) == 0 || GetClientRect(hwnd, &raw mut rect) == 0 {
         return None;
      }
      #[expect(clippy::cast_precision_loss, reason = "pixel counts are small")]
      let scale = GetDpiForWindow(hwnd).max(1) as f32 / 96.0;
      #[expect(clippy::cast_precision_loss, reason = "pixel counts are small")]
      Some(Cursor {
         x:      point.x as f32 / scale,
         y:      point.y as f32 / scale,
         width:  (rect.right - rect.left) as f32 / scale,
         height: (rect.bottom - rect.top) as f32 / scale,
         scale,
         left: screen.x - point.x,
         top: screen.y - point.y,
      })
   }
}

/// Makes GPUI redraw every view of this process's GPUI windows, cached or not,
/// and returns once each window has taken the request.
///
/// GPUI refreshes a window when the system appearance may have changed, which
/// `WM_SETTINGCHANGE` with `ImmersiveColorSet` announces. Discord re-reads the
/// same theme, so nothing visible changes. Never call this from Discord's UI
/// thread or while holding a lock it takes.
pub fn refresh_windows() {
   const WM_SETTINGCHANGE: u32 = 0x1A;
   const SMTO_ABORTIFHUNG: u32 = 2;
   const TIMEOUT_MS: u32 = 500;
   extern "system" fn each(hwnd: *mut c_void, _: isize) -> i32 {
      let area = "ImmersiveColorSet".encode_utf16().chain([0]).collect::<Vec<u16>>();
      let mut pid = 0;
      let mut class = [0u16; 32];
      // SAFETY: `hwnd` comes from EnumWindows, and `area` and `class` outlive
      // the synchronous calls that read and write them.
      unsafe {
         GetWindowThreadProcessId(hwnd, &raw mut pid);
         let len = GetClassNameW(hwnd, class.as_mut_ptr(), 32);
         let gpui = class.get(..usize::try_from(len).unwrap_or(0)) == Some(&GPUI_CLASS[..]);
         if pid == GetCurrentProcessId() && gpui {
            let mut result = 0;
            SendMessageTimeoutW(
               hwnd,
               WM_SETTINGCHANGE,
               0,
               area.as_ptr() as isize,
               SMTO_ABORTIFHUNG,
               TIMEOUT_MS,
               &raw mut result,
            );
         }
      }
      1
   }
   // SAFETY: `each` matches EnumWindowsProc.
   unsafe { EnumWindows(each, 0) };
}

/// The window class GPUI registers for its windows, `Zed::Window`.
const GPUI_CLASS: [u16; 11] = [
   b'Z' as u16, b'e' as u16, b'd' as u16, b':' as u16, b':' as u16, b'W' as u16, b'i' as u16,
   b'n' as u16, b'd' as u16, b'o' as u16, b'w' as u16,
];

/// Appends to `%TEMP%\gpui-inspector.log`, since a DLL inside Discord has no
/// console.
pub fn log(line: &str) {
   let path = std::env::temp_dir().join("gpui-inspector.log");
   if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
      let _ = writeln!(file, "{line}");
   }
}

/// Unloads this DLL and ends the calling thread.
pub fn unload(module: usize) -> ! {
   // SAFETY: `module` is this DLL's own handle from DllMain, and nothing of it
   // runs after this thread exits: the hook is gone and the server stopped.
   unsafe { FreeLibraryAndExitThread(module as *mut c_void, 0) }
}
