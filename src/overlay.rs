//! Tracks what is under the mouse and outlines it over Discord's window: a
//! click-through layered window on its own thread, laid over the client area
//! while the mouse is on Discord. The view's ancestors get thin lines, the view
//! a thick blue one with its name and size in a tag above, and the innermost
//! UI Automation element a green one with its role and id in a tag below.
//!
//! Drawing outside GPUI keeps Discord's frames untouched. Everything painted in
//! [`KEY`] is see-through.

use std::{
   cell::RefCell,
   ffi::c_void,
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   thread::JoinHandle,
};

use serde::Serialize;

use crate::{
   serve,
   tree::{
      Bounds,
      Node,
   },
   uia::{
      Element,
      Uia,
   },
   win,
};

/// Magenta, which the outline colors avoid.
const KEY: u32 = rgb(255, 0, 255);
const VIEW: u32 = rgb(60, 140, 255);
const ANCESTOR: u32 = rgb(150, 160, 190);
const ELEMENT: u32 = rgb(40, 190, 110);
const TAG_TEXT: u32 = rgb(255, 255, 255);
const TICK_MS: u32 = 30;
/// How often the tree is redrawn in full while the mouse is on Discord, so
/// views that moved or appeared since show up.
// ponytail: a full redraw is the price of a correct tree; hooking the view
// cache's skip would make ordinary frames enough.
const RESCAN: std::time::Duration = std::time::Duration::from_millis(700);

static ON: AtomicBool = AtomicBool::new(true);
static STOP: AtomicBool = AtomicBool::new(false);
static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);
static LATEST: Mutex<Option<Hover>> = Mutex::new(None);

thread_local! {
   /// The overlay thread's UI Automation client and the last point it asked
   /// about, with the answer.
   static UIA: RefCell<(Option<Uia>, Option<Asked>)> = const { RefCell::new((None, None)) };
}

/// A screen point and the elements UI Automation found there.
type Asked = ((i32, i32), Vec<Element>);

/// What is under the mouse, as `/hover` returns it.
#[derive(Clone, Serialize)]
pub struct Hover {
   pub x:        f32,
   pub y:        f32,
   /// The views, outermost first.
   pub views:    Vec<Node>,
   /// The UI Automation elements, outermost first.
   pub elements: Vec<Element>,
   #[serde(skip)]
   cursor:       win::Cursor,
}

/// The last thing the mouse was over in Discord.
pub fn latest() -> Option<Hover> {
   LATEST.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
   r as u32 | (g as u32) << 8 | (b as u32) << 16
}

/// What the window shows, in its own physical pixels.
#[derive(Clone, PartialEq)]
struct Shown {
   /// Where the window sits on screen: the client area it covers.
   at:        Rect,
   ancestors: Vec<Rect>,
   view:      Rect,
   tag:       Vec<u16>,
   element:   Option<(Rect, Vec<u16>)>,
}

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Rect {
   left:   i32,
   top:    i32,
   right:  i32,
   bottom: i32,
}

#[repr(C)]
struct WndClass {
   size:       u32,
   style:      u32,
   proc:       extern "system" fn(*mut c_void, u32, usize, isize) -> isize,
   cls_extra:  i32,
   wnd_extra:  i32,
   instance:   *mut c_void,
   icon:       *mut c_void,
   cursor:     *mut c_void,
   background: *mut c_void,
   menu:       *const u16,
   name:       *const u16,
   small_icon: *mut c_void,
}

#[repr(C)]
struct Msg {
   hwnd:    *mut c_void,
   message: u32,
   wparam:  usize,
   lparam:  isize,
   time:    u32,
   pt:      [i32; 2],
   private: u32,
}

#[repr(C)]
struct Paint {
   hdc:      *mut c_void,
   erase:    i32,
   rect:     Rect,
   restore:  i32,
   update:   i32,
   reserved: [u8; 32],
}

#[link(name = "user32")]
unsafe extern "system" {
   fn RegisterClassExW(class: *const WndClass) -> u16;
   fn UnregisterClassW(name: *const u16, instance: *mut c_void) -> i32;
   fn CreateWindowExW(
      ex_style: u32,
      class: *const u16,
      title: *const u16,
      style: u32,
      x: i32,
      y: i32,
      w: i32,
      h: i32,
      parent: *mut c_void,
      menu: *mut c_void,
      instance: *mut c_void,
      param: *mut c_void,
   ) -> *mut c_void;
   fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
   fn GetMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32) -> i32;
   fn DispatchMessageW(msg: *const Msg) -> isize;
   fn PostQuitMessage(code: i32);
   fn DestroyWindow(hwnd: *mut c_void) -> i32;
   fn SetLayeredWindowAttributes(hwnd: *mut c_void, key: u32, alpha: u8, flags: u32) -> i32;
   fn SetTimer(hwnd: *mut c_void, id: usize, ms: u32, proc: *const c_void) -> usize;
   fn SetWindowPos(
      hwnd: *mut c_void,
      after: *mut c_void,
      x: i32,
      y: i32,
      w: i32,
      h: i32,
      flags: u32,
   ) -> i32;
   fn ShowWindow(hwnd: *mut c_void, cmd: i32) -> i32;
   fn InvalidateRect(hwnd: *mut c_void, rect: *const Rect, erase: i32) -> i32;
   fn BeginPaint(hwnd: *mut c_void, paint: *mut Paint) -> *mut c_void;
   fn EndPaint(hwnd: *mut c_void, paint: *const Paint) -> i32;
   fn FillRect(hdc: *mut c_void, rect: *const Rect, brush: *mut c_void) -> i32;
   fn FrameRect(hdc: *mut c_void, rect: *const Rect, brush: *mut c_void) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
   fn CreateSolidBrush(color: u32) -> *mut c_void;
   fn DeleteObject(object: *mut c_void) -> i32;
   fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
   fn CreateFontW(
      height: i32,
      width: i32,
      escapement: i32,
      orientation: i32,
      weight: i32,
      italic: u32,
      underline: u32,
      strike: u32,
      charset: u32,
      precision: u32,
      clip: u32,
      quality: u32,
      pitch: u32,
      face: *const u16,
   ) -> *mut c_void;
   fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
   fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
   fn TextOutW(hdc: *mut c_void, x: i32, y: i32, text: *const u16, len: i32) -> i32;
   fn GetTextExtentPoint32W(hdc: *mut c_void, text: *const u16, len: i32, size: *mut [i32; 2])
   -> i32;
}

fn wide(text: &str) -> Vec<u16> {
   text.encode_utf16().chain([0]).collect()
}

/// Flips the outline, and returns whether it is now on.
pub fn toggle() -> bool {
   !ON.fetch_xor(true, Ordering::Relaxed)
}

/// `b` in logical pixels to the window's physical pixels.
#[expect(clippy::cast_possible_truncation, reason = "on-screen pixel coordinates")]
fn physical(b: Bounds, scale: f32) -> Rect {
   Rect {
      left:   (b.x * scale).round() as i32,
      top:    (b.y * scale).round() as i32,
      right:  ((b.x + b.w) * scale).round() as i32,
      bottom: ((b.y + b.h) * scale).round() as i32,
   }
}

/// What is under the mouse now, asking UI Automation again only when the
/// mouse moved.
fn track() -> Option<Hover> {
   let (cursor, views) = serve::under_cursor()?;
   #[expect(clippy::cast_possible_truncation, reason = "on-screen pixel coordinates")]
   let point = (
      cursor.left + (cursor.x * cursor.scale).round() as i32,
      cursor.top + (cursor.y * cursor.scale).round() as i32,
   );
   let elements = UIA.with_borrow_mut(|(uia, last)| {
      if let Some((at, elements)) = last
         && *at == point
      {
         return elements.clone();
      }
      if uia.is_none() {
         *uia = Uia::new();
      }
      let elements = uia.as_ref().map_or_else(Vec::new, |uia| {
         uia.at(point.0, point.1, cursor.left, cursor.top, cursor.scale)
      });
      *last = Some((point, elements.clone()));
      elements
   });
   Some(Hover {
      x: cursor.x,
      y: cursor.y,
      views,
      elements,
      cursor,
   })
}

/// What to draw for `hover`.
fn shown(hover: &Hover) -> Option<Shown> {
   let cursor = &hover.cursor;
   let (view, ancestors) = hover.views.split_last()?;
   #[expect(clippy::cast_possible_truncation, reason = "on-screen pixel sizes")]
   let at = Rect {
      left:   cursor.left,
      top:    cursor.top,
      right:  cursor.left + (cursor.width * cursor.scale).round() as i32,
      bottom: cursor.top + (cursor.height * cursor.scale).round() as i32,
   };
   let short = view.name.map_or("(no name)", |name| {
      let plain = name.split('<').next().unwrap_or(name);
      plain.rsplit("::").next().unwrap_or(plain)
   });
   let element = hover.elements.last().map(|element| {
      let id = if element.id.is_empty() { String::new() } else { format!(" #{}", element.id) };
      let tag = format!("{}{id}  {:.0}×{:.0}", element.role, element.bounds.w, element.bounds.h);
      (physical(element.bounds, cursor.scale), tag.encode_utf16().collect())
   });
   Some(Shown {
      at,
      // The root fills the window, so its outline would only frame the edges.
      ancestors: ancestors.iter().skip(1).map(|node| physical(node.bounds, cursor.scale)).collect(),
      view: physical(view.bounds, cursor.scale),
      tag: format!("{short}  {:.0}×{:.0}", view.bounds.w, view.bounds.h).encode_utf16().collect(),
      element,
   })
}

extern "system" fn proc(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize {
   const WM_DESTROY: u32 = 0x02;
   const WM_PAINT: u32 = 0x0F;
   const WM_ERASEBKGND: u32 = 0x14;
   const WM_TIMER: u32 = 0x113;
   match msg {
      WM_TIMER => {
         tick(hwnd);
         0
      },
      WM_PAINT => {
         paint(hwnd);
         0
      },
      WM_ERASEBKGND => 1,
      WM_DESTROY => {
         // SAFETY: called on the window's own thread.
         unsafe { PostQuitMessage(0) };
         0
      },
      // SAFETY: the default handling for every other message.
      _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
   }
}

fn tick(hwnd: *mut c_void) {
   const SW_HIDE: i32 = 0;
   const SW_SHOWNOACTIVATE: i32 = 4;
   const HWND_TOPMOST: isize = -1;
   const SWP_NOACTIVATE: u32 = 0x10;
   if STOP.load(Ordering::Relaxed) {
      // SAFETY: `hwnd` is this thread's live window.
      unsafe { DestroyWindow(hwnd) };
      return;
   }
   thread_local! {
      static RESCANNED: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
   }
   let now = std::time::Instant::now();
   if win::cursor().is_some() && RESCANNED.get().is_none_or(|at| now - at > RESCAN) {
      RESCANNED.set(Some(now));
      crate::rescan();
   }
   let hover = std::panic::catch_unwind(track).ok().flatten();
   let wanted = hover.as_ref().filter(|_| ON.load(Ordering::Relaxed)).and_then(shown);
   if hover.is_some() {
      *LATEST.lock().unwrap_or_else(PoisonError::into_inner) = hover;
   }
   let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
   if *shown == wanted {
      return;
   }
   // SAFETY: `hwnd` is this thread's live window; the calls only move,
   // show and repaint it.
   unsafe {
      match &wanted {
         None => {
            ShowWindow(hwnd, SW_HIDE);
         },
         Some(next) => {
            if shown.as_ref().map(|s| s.at) != Some(next.at) {
               let Rect { left, top, right, bottom } = next.at;
               let topmost = HWND_TOPMOST as *mut c_void;
               SetWindowPos(hwnd, topmost, left, top, right - left, bottom - top, SWP_NOACTIVATE);
            }
            InvalidateRect(hwnd, std::ptr::null(), 0);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
         },
      }
   }
   *shown = wanted;
}

/// A two-pixel frame inside `rect`.
///
/// # Safety
///
/// `hdc` is a live device context and `brush` a live brush.
unsafe fn thick(hdc: *mut c_void, rect: Rect, brush: *mut c_void) {
   let inner = Rect {
      left:   rect.left + 1,
      top:    rect.top + 1,
      right:  rect.right - 1,
      bottom: rect.bottom - 1,
   };
   // SAFETY: forwarded from the caller.
   unsafe {
      FrameRect(hdc, &raw const rect, brush);
      FrameRect(hdc, &raw const inner, brush);
   }
}

fn paint(hwnd: *mut c_void) {
   const TRANSPARENT: i32 = 1;
   const NONANTIALIASED_QUALITY: u32 = 3;
   const FW_SEMIBOLD: i32 = 600;
   let shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner).clone();
   let mut ps = Paint {
      hdc:      std::ptr::null_mut(),
      erase:    0,
      rect:     Rect::default(),
      restore:  0,
      update:   0,
      reserved: [0; 32],
   };
   // SAFETY: BeginPaint/EndPaint pair on this thread's window; every GDI
   // object made here is selected out and deleted before returning.
   unsafe {
      let hdc = BeginPaint(hwnd, &raw mut ps);
      let key = CreateSolidBrush(KEY);
      FillRect(hdc, &raw const ps.rect, key);
      DeleteObject(key);
      if let Some(shown) = shown {
         let ancestor = CreateSolidBrush(ANCESTOR);
         for rect in &shown.ancestors {
            FrameRect(hdc, rect, ancestor);
         }
         DeleteObject(ancestor);
         let view = CreateSolidBrush(VIEW);
         thick(hdc, shown.view, view);
         // Anti-aliased text would fringe in the key color.
         let face = wide("Segoe UI");
         let font = CreateFontW(
            -16,
            0,
            0,
            0,
            FW_SEMIBOLD,
            0,
            0,
            0,
            0,
            0,
            0,
            NONANTIALIASED_QUALITY,
            0,
            face.as_ptr(),
         );
         let old = SelectObject(hdc, font);
         let len = i32::try_from(shown.tag.len()).unwrap_or(0);
         let mut size = [0i32; 2];
         GetTextExtentPoint32W(hdc, shown.tag.as_ptr(), len, &raw mut size);
         let (w, h) = (size[0] + 12, size[1] + 4);
         // Above the view, or inside its top when it touches the window's top.
         let top = if shown.view.top >= h { shown.view.top - h } else { shown.view.top };
         let tag = Rect {
            left: shown.view.left,
            top,
            right: shown.view.left + w,
            bottom: top + h,
         };
         FillRect(hdc, &raw const tag, view);
         SetBkMode(hdc, TRANSPARENT);
         SetTextColor(hdc, TAG_TEXT);
         TextOutW(hdc, tag.left + 6, tag.top + 2, shown.tag.as_ptr(), len);
         if let Some((rect, text)) = &shown.element {
            let green = CreateSolidBrush(ELEMENT);
            thick(hdc, *rect, green);
            let len = i32::try_from(text.len()).unwrap_or(0);
            GetTextExtentPoint32W(hdc, text.as_ptr(), len, &raw mut size);
            let (w, h) = (size[0] + 12, size[1] + 4);
            // Below the element, or inside its bottom at the window's bottom.
            let window_h = shown.at.bottom - shown.at.top;
            let top = if rect.bottom + h <= window_h { rect.bottom } else { rect.bottom - h };
            let tag = Rect {
               left: rect.left,
               top,
               right: rect.left + w,
               bottom: top + h,
            };
            FillRect(hdc, &raw const tag, green);
            TextOutW(hdc, tag.left + 6, tag.top + 2, text.as_ptr(), len);
            DeleteObject(green);
         }
         SelectObject(hdc, old);
         DeleteObject(font);
         DeleteObject(view);
      }
      EndPaint(hwnd, &raw const ps);
   }
}

fn run(module: usize) {
   const WS_POPUP: u32 = 0x8000_0000;
   const WS_EX_LAYERED: u32 = 0x8_0000;
   const WS_EX_TRANSPARENT: u32 = 0x20;
   const WS_EX_TOPMOST: u32 = 0x8;
   const WS_EX_TOOLWINDOW: u32 = 0x80;
   const WS_EX_NOACTIVATE: u32 = 0x800_0000;
   const LWA_COLORKEY: u32 = 1;
   let name = wide("GpuiInspectorOverlay");
   let instance = module as *mut c_void;
   let class = WndClass {
      size: u32::try_from(size_of::<WndClass>()).unwrap_or(0),
      style: 0,
      proc,
      cls_extra: 0,
      wnd_extra: 0,
      instance,
      icon: std::ptr::null_mut(),
      cursor: std::ptr::null_mut(),
      background: std::ptr::null_mut(),
      menu: std::ptr::null(),
      name: name.as_ptr(),
      small_icon: std::ptr::null_mut(),
   };
   // SAFETY: the class and window belong to this thread, which runs their
   // message loop until the window is destroyed and then unregisters the
   // class, so nothing of this DLL is left for Windows to call.
   unsafe {
      if RegisterClassExW(&raw const class) == 0 {
         win::log("overlay: RegisterClassExW failed");
         return;
      }
      let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
      let hwnd = CreateWindowExW(
         ex,
         name.as_ptr(),
         name.as_ptr(),
         WS_POPUP,
         0,
         0,
         0,
         0,
         std::ptr::null_mut(),
         std::ptr::null_mut(),
         instance,
         std::ptr::null_mut(),
      );
      if hwnd.is_null() {
         win::log("overlay: CreateWindowExW failed");
      } else {
         SetLayeredWindowAttributes(hwnd, KEY, 255, LWA_COLORKEY);
         SetTimer(hwnd, 1, TICK_MS, std::ptr::null());
         let mut msg = std::mem::zeroed::<Msg>();
         while GetMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            DispatchMessageW(&raw const msg);
         }
      }
      UnregisterClassW(name.as_ptr(), instance);
   }
}

/// Starts the overlay thread; [`stop`] ends it.
pub fn start(module: usize) -> JoinHandle<()> {
   STOP.store(false, Ordering::Relaxed);
   std::thread::spawn(move || run(module))
}

/// Destroys the window on its next tick and waits for its thread.
pub fn stop(thread: JoinHandle<()>) {
   STOP.store(true, Ordering::Relaxed);
   let _ = thread.join();
}
