//! The elements under the mouse, through UI Automation.
//!
//! GPUI's accessibility layer (`gpui-pre`'s `window/a11y`) gives Discord's
//! elements a role, the element id GPUI got from `Div::id` (`user-panel-mute`,
//! `message-content-<id>`) and bounds. Views stop at the view (a whole message
//! is one `RowView`); these go down to the parts inside it.
//!
//! UI Automation answers by messaging Discord's UI thread, so this must never
//! run there, or while holding a lock that thread takes.

use std::ffi::c_void;

use serde::Serialize;

use crate::tree::Bounds;

/// The innermost elements come first and the walk stops at the window, so
/// this only cuts off unusually deep trees.
const MAX_DEPTH: usize = 16;
/// Names can be whole messages.
const MAX_NAME: usize = 80;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Element {
   /// The localized role, like `button` or `text`.
   pub role:   String,
   /// The automation id, which is GPUI's element id when it has one.
   pub id:     String,
   pub name:   String,
   /// In the window's logical pixels.
   pub bounds: Bounds,
}

#[repr(C)]
#[derive(Default)]
/// The `RECT` `get_CurrentBoundingRectangle` fills, in screen pixels (the
/// .NET wrapper's doubles are its own).
struct Rect {
   left:   i32,
   top:    i32,
   right:  i32,
   bottom: i32,
}

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

/// `CLSID_CUIAutomation`.
static CLSID: Guid = Guid(0xFF48_DBA4, 0x60EF, 0x4201, [0xAA, 0x87, 0x54, 0x10, 0x3E, 0xEF, 0x59, 0x4E]);
/// `IID_IUIAutomation`.
static IID: Guid = Guid(0x30CB_E57D, 0xD9D0, 0x452A, [0xAB, 0x13, 0x7A, 0xC5, 0xAC, 0x48, 0x25, 0xEE]);

/// Vtable slots, from `UIAutomationClient.h`.
const RELEASE: usize = 2;
const ELEMENT_FROM_POINT: usize = 7;
const RAW_VIEW_WALKER: usize = 16;
const GET_PARENT: usize = 3;
const LOCALIZED_CONTROL_TYPE: usize = 22;
const NAME: usize = 23;
const AUTOMATION_ID: usize = 29;
const NATIVE_WINDOW_HANDLE: usize = 36;
const BOUNDING_RECTANGLE: usize = 43;

#[link(name = "ole32")]
unsafe extern "system" {
   fn CoInitializeEx(reserved: *mut c_void, flags: u32) -> i32;
   fn CoCreateInstance(
      clsid: *const Guid,
      outer: *mut c_void,
      context: u32,
      iid: *const Guid,
      out: *mut *mut c_void,
   ) -> i32;
   fn CoUninitialize();
}

#[link(name = "oleaut32")]
unsafe extern "system" {
   fn SysStringLen(bstr: *const u16) -> u32;
   fn SysFreeString(bstr: *const u16);
}

/// The function in `object`'s vtable at `slot`.
///
/// # Safety
///
/// `object` is a live COM object whose vtable has a `F` at `slot`.
unsafe fn method<F: Copy>(object: *mut c_void, slot: usize) -> F {
   // SAFETY: forwarded from the caller; a COM object starts with its vtable.
   unsafe {
      let vtable = *object.cast::<*const usize>();
      std::mem::transmute_copy(&*vtable.add(slot))
   }
}

/// # Safety
///
/// `object` is null or a live COM object this code owns a reference to.
unsafe fn release(object: *mut c_void) {
   if !object.is_null() {
      // SAFETY: forwarded from the caller.
      unsafe { method::<extern "system" fn(*mut c_void) -> u32>(object, RELEASE)(object) };
   }
}

/// # Safety
///
/// `element` is a live `IUIAutomationElement` and `slot` a `BSTR` getter.
unsafe fn string(element: *mut c_void, slot: usize) -> String {
   let mut bstr: *const u16 = std::ptr::null();
   // SAFETY: forwarded from the caller; the BSTR is ours to free.
   unsafe {
      let get = method::<extern "system" fn(*mut c_void, *mut *const u16) -> i32>(element, slot);
      if get(element, &raw mut bstr) < 0 || bstr.is_null() {
         return String::new();
      }
      let text = std::slice::from_raw_parts(bstr, SysStringLen(bstr) as usize);
      let text = String::from_utf16_lossy(text);
      SysFreeString(bstr);
      text
   }
}

/// A UI Automation client for one thread.
pub struct Uia {
   automation: *mut c_void,
   walker:     *mut c_void,
}

impl Uia {
   pub fn new() -> Option<Self> {
      const COINIT_MULTITHREADED: u32 = 0;
      const CLSCTX_INPROC_SERVER: u32 = 1;
      let mut automation = std::ptr::null_mut();
      let mut walker = std::ptr::null_mut();
      // SAFETY: COM is set up for this thread before use and torn down in
      // `drop`; each out-param is written only on success.
      unsafe {
         if CoInitializeEx(std::ptr::null_mut(), COINIT_MULTITHREADED) < 0 {
            return None;
         }
         let made = CoCreateInstance(
            &raw const CLSID,
            std::ptr::null_mut(),
            CLSCTX_INPROC_SERVER,
            &raw const IID,
            &raw mut automation,
         );
         if made < 0 || automation.is_null() {
            CoUninitialize();
            return None;
         }
         let get = method::<extern "system" fn(*mut c_void, *mut *mut c_void) -> i32>(
            automation,
            RAW_VIEW_WALKER,
         );
         if get(automation, &raw mut walker) < 0 {
            release(automation);
            CoUninitialize();
            return None;
         }
      }
      Some(Self { automation, walker })
   }

   /// The elements at screen point `(x, y)`, outermost first, below the
   /// window. `left`, `top` and `scale` turn their bounds into the window's
   /// logical pixels.
   pub fn at(&self, x: i32, y: i32, left: i32, top: i32, scale: f32) -> Vec<Element> {
      type FromPoint = extern "system" fn(*mut c_void, [i32; 2], *mut *mut c_void) -> i32;
      type Parent = extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> i32;
      type Handle = extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
      type Bounding = extern "system" fn(*mut c_void, *mut Rect) -> i32;
      let mut out = Vec::new();
      let mut element = std::ptr::null_mut();
      // SAFETY: every element comes from UI Automation with a reference this
      // loop releases once it has its parent.
      unsafe {
         let from_point = method::<FromPoint>(self.automation, ELEMENT_FROM_POINT);
         if from_point(self.automation, [x, y], &raw mut element) < 0 {
            return out;
         }
         while !element.is_null() && out.len() < MAX_DEPTH {
            let mut hwnd = std::ptr::null_mut();
            method::<Handle>(element, NATIVE_WINDOW_HANDLE)(element, &raw mut hwnd);
            if !hwnd.is_null() {
               break;
            }
            let mut rect = Rect::default();
            method::<Bounding>(element, BOUNDING_RECTANGLE)(element, &raw mut rect);
            let mut name = string(element, NAME);
            if let Some((at, _)) = name.char_indices().nth(MAX_NAME) {
               name.truncate(at);
               name.push('…');
            }
            #[expect(clippy::cast_precision_loss, reason = "on-screen coordinates")]
            out.push(Element {
               role: string(element, LOCALIZED_CONTROL_TYPE),
               id: string(element, AUTOMATION_ID),
               name,
               bounds: Bounds {
                  x: (rect.left - left) as f32 / scale,
                  y: (rect.top - top) as f32 / scale,
                  w: (rect.right - rect.left) as f32 / scale,
                  h: (rect.bottom - rect.top) as f32 / scale,
               },
            });
            let mut parent = std::ptr::null_mut();
            method::<Parent>(self.walker, GET_PARENT)(self.walker, element, &raw mut parent);
            release(element);
            element = parent;
         }
         release(element);
      }
      out.reverse();
      out
   }
}

impl Drop for Uia {
   fn drop(&mut self) {
      // SAFETY: both were made in `new` on this thread, which set up COM.
      unsafe {
         release(self.walker);
         release(self.automation);
         CoUninitialize();
      }
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   /// Asks about whatever window is under the mouse, so it is not part of
   /// the default run: `test --release -- --ignored`.
   #[test]
   #[ignore = "needs a desktop session"]
   fn reads_bounds_under_the_mouse() {
      #[link(name = "user32")]
      unsafe extern "system" {
         fn GetCursorPos(point: *mut [i32; 2]) -> i32;
      }
      let mut point = [0i32; 2];
      // SAFETY: writes the two-int POINT.
      assert_ne!(unsafe { GetCursorPos(&raw mut point) }, 0);
      let elements = Uia::new().expect("UI Automation").at(point[0], point[1], 0, 0, 1.0);
      let innermost = elements.last().expect("an element under the mouse");
      eprintln!("{} elements, innermost {} {:?}", elements.len(), innermost.role, innermost.bounds);
      let b = innermost.bounds;
      assert!(b.w > 0.0 && b.h > 0.0);
      #[expect(clippy::cast_precision_loss, reason = "screen coordinates")]
      let (x, y) = (point[0] as f32, point[1] as f32);
      assert!((b.x..=b.x + b.w).contains(&x) && (b.y..=b.y + b.h).contains(&y));
   }
}
