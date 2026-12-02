//! `gpui_inspector.dll`, loaded into a running Desktop Phoenix by `inject`.
//!
//! GPUI prepaints views through one shared function, which takes the view's
//! entity id, its layout bounds, the view and the window, and makes one call to
//! the per-view prepaint, inside which the view's children enter. Observing the
//! shared function's entry and wrapping that one call records each window's
//! view tree; `overlay` outlines the view under the mouse over Discord, and
//! `serve` lists its chain on 127.0.0.1:4249.

mod api;
mod divs;
mod native;
mod overlay;
mod serve;
mod tree;
mod win;

use std::{
   collections::HashMap,
   panic::{
      self,
      AssertUnwindSafe,
   },
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicUsize,
         Ordering,
      },
   },
   time::Instant,
};

use phoenix_hook::{
   Observed,
   image::Image,
   pattern::Pattern,
   x86::Regs,
};

use crate::tree::{
   Bounds,
   Node,
   Recorder,
};

/// `lea r8,[rbp+10h]` (the bounds), `mov rcx,rsi`, `mov rdx,r14`, then the
/// `call rel32` to the per-view prepaint, in GPUI's shared view prepaint.
// ponytail: a byte pattern from one build; it belongs in `crates/sigs` as a
// locator `sigscan check` covers once this moves into Sunbird.
const PREPAINT_CALL: Pattern = Pattern::new("4C 8D 45 10 48 89 F1 4C 89 F2 E8");
const CALL_AT: usize = 10;

// The December 2 layout adds a shared argument before the window and moves
// the bounds temporary to rbp+40h. Include all eight outgoing stack arguments
// to distinguish this call from unrelated functions using the same registers.
const PREPAINT_CALL_V2: Pattern = Pattern::new(
   "48 89 5C 24 48 48 89 7C 24 40 44 88 44 24 38 4C 89 54 24 30 \
    4C 89 5C 24 28 4C 89 7C 24 20 4C 8D 45 40 48 89 F1 4C 89 F2 E8",
);
const CALL_AT_V2: usize = 40;
const SHARED_FRAME_V2: Pattern = Pattern::new(
   "55 41 57 41 56 41 55 41 54 56 57 53 48 81 EC 08 01 00 00 \
    48 8D AC 24 80 00 00 00",
);
const SHARED_WINDOW_V2: Pattern = Pattern::new("48 8B BD 30 01 00 00");

/// The shared prepaint's stack arguments, as offsets from its entry stack
/// pointer (argument `n` sits at `8 * n`).
const BOUNDS_ARG: usize = 5 * 8;
const VIEW_ARG: usize = 7 * 8;
static WINDOW_ARG: AtomicUsize = AtomicUsize::new(12 * 8);

#[derive(Debug, flub::Error)]
pub enum Error {
   #[error("Discord.exe is not loaded in this process")]
   NoImage,
   #[error("the view prepaint call matched {0} times, expected once")]
   Pattern(usize),
   #[error("no function holds the view prepaint call")]
   Shared,
   #[error("the shared prepaint's window argument does not match the supported layout")]
   SharedAbi,
   #[error(transparent)]
   Hook(#[from] phoenix_hook::Error),
}

/// The per-view prepaint's twelve integer arguments: out slot, state, bounds,
/// view, then eight on the stack with the window ninth.
type Prepaint = unsafe extern "C" fn(
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
) -> usize;

struct Hooks {
   site:     usize,
   bytes:    Vec<u8>,
   observed: Observed,
}

static IMAGE: OnceLock<Image<'static>> = OnceLock::new();
static PREPAINT: AtomicUsize = AtomicUsize::new(0);
static RECORDER: Mutex<Option<Recorder>> = Mutex::new(None);
static HOOKS: Mutex<Option<Hooks>> = Mutex::new(None);
static MODULE: AtomicUsize = AtomicUsize::new(0);

fn recorder<R>(f: impl FnOnce(&mut Recorder) -> R) -> R {
   let mut guard = RECORDER.lock().unwrap_or_else(PoisonError::into_inner);
   f(guard.get_or_insert_with(Recorder::default))
}

/// Where a view's name comes from, read off the function its view struct
/// starts with, `fn(out, data)`, which builds the view's `AnyView`.
#[derive(Clone, Copy)]
enum NameAt {
   /// It stores a literal `type_name::<V>()` into the `AnyView`.
   Literal(&'static str),
   /// It copies an existing `AnyView` out of `data`, name included.
   Data,
   Unknown,
}

/// `lea rax,[rip+name]`, `mov [rsi+28h],rax`, `mov qword ptr [rsi+30h],len`.
const LITERAL: Pattern = Pattern::new("48 8D 05 ?? ?? ?? ?? 48 89 46 28 48 C7 46 30");
/// `mov rsi,rdx`, `mov rdi,rcx`, the entity clone, then `mov rax,[rsi+30h]`
/// and `movups xmm0,[rsi+20h]`.
const COPY: Pattern = Pattern::new("48 89 D6 48 89 CF E8 ?? ?? ?? ?? 48 8B 46 30 0F 10 46 20");

fn name_at(image: &'static Image<'static>, func: usize) -> NameAt {
   let Some(code) = image.read(func, 0x40) else {
      return NameAt::Unknown;
   };
   if let Some(&at) = LITERAL.find_in(code).first() {
      let field = |off: usize| {
         let bytes = code.get(at + off..at + off + 4)?;
         Some(i32::from_le_bytes(bytes.try_into().ok()?))
      };
      let (Some(rel), Some(len)) = (field(3), field(15)) else {
         return NameAt::Unknown;
      };
      let ptr = (func + at + 7).wrapping_add_signed(rel as isize);
      return usize::try_from(len)
         .ok()
         .and_then(|len| image.read(ptr, len))
         .and_then(type_path)
         .map_or(NameAt::Unknown, NameAt::Literal);
   }
   if !COPY.find_in(code).is_empty() {
      return NameAt::Data;
   }
   NameAt::Unknown
}

/// `bytes` when they read as a Rust type path.
fn type_path(bytes: &'static [u8]) -> Option<&'static str> {
   let text = std::str::from_utf8(bytes).ok()?;
   let path = text.chars().all(|c| c.is_ascii_alphanumeric() || "_:<>, &'()[];".contains(c));
   (path && text.contains("::")).then_some(text)
}

/// An `AnyView`'s type name, after its entity handle and render function.
fn any_view_name(image: &'static Image<'static>, any_view: usize) -> Option<&'static str> {
   let ptr = win::read_usize(any_view + 0x28)?;
   let len = win::read_usize(any_view + 0x30)?;
   type_path(image.read(ptr, len.min(512))?)
}

/// The type name the view struct at `view` carries, for the view entity `id`.
fn view_name(view: usize, id: u64) -> Option<&'static str> {
   static NAMES: Mutex<Option<HashMap<usize, NameAt>>> = Mutex::new(None);
   let image = IMAGE.get()?;
   let func = win::read_usize(view)?;
   // Some callers pass the `AnyView` itself, which starts with the entity id.
   if win::read_usize(func) == usize::try_from(id).ok() {
      return any_view_name(image, func);
   }
   let at = *NAMES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .get_or_insert_with(HashMap::new)
      .entry(func)
      .or_insert_with(|| name_at(image, func));
   match at {
      NameAt::Literal(name) => Some(name),
      // `data` holds the `AnyView` 8 bytes in, after what looks like a borrow
      // flag.
      NameAt::Data => any_view_name(image, win::read_usize(view + 8)? + 8),
      NameAt::Unknown => None,
   }
}

extern "C" fn on_shared(_: usize, regs: &Regs) {
   let _ = panic::catch_unwind(AssertUnwindSafe(|| {
      let rsp = std::ptr::from_ref(&regs.ret).addr();
      let arg = |off: usize| win::read_usize(rsp + off);
      let (Some(bounds), Some(view), Some(window)) =
         (arg(BOUNDS_ARG), arg(VIEW_ARG), arg(WINDOW_ARG.load(Ordering::Relaxed)))
      else {
         return;
      };
      let word = |at: usize| win::read_usize(at).unwrap_or_default();
      let (xy, wh) = (word(bounds), word(bounds + 8));
      #[expect(clippy::cast_possible_truncation, reason = "two f32s per word")]
      let bounds = Bounds {
         x: f32::from_bits(xy as u32),
         y: f32::from_bits((xy >> 32) as u32),
         w: f32::from_bits(wh as u32),
         h: f32::from_bits((wh >> 32) as u32),
      };
      let id = (regs.r8 << 32) | (regs.rdx & 0xFFFF_FFFF);
      let node = Node {
         id,
         name: view_name(view, id),
         element: None,
         bounds,
         children: Vec::new(),
      };
      recorder(|rec| rec.visit(window, node, Instant::now()));
   }));
}

extern "C" fn prepaint(
   out: usize,
   state: usize,
   bounds: usize,
   view: usize,
   a5: usize,
   a6: usize,
   a7: usize,
   a8: usize,
   window: usize,
   a10: usize,
   a11: usize,
   a12: usize,
) -> usize {
   let _ = panic::catch_unwind(AssertUnwindSafe(|| recorder(|rec| rec.enter(window))));
   // SAFETY: PREPAINT is the call's original target, stored before the call was
   // redirected, and takes exactly these arguments.
   let original: Prepaint = unsafe { std::mem::transmute(PREPAINT.load(Ordering::Acquire)) };
   // SAFETY: forwarding the caller's own arguments.
   let ret = unsafe { original(out, state, bounds, view, a5, a6, a7, a8, window, a10, a11, a12) };
   let _ = panic::catch_unwind(AssertUnwindSafe(|| recorder(|rec| rec.leave(window))));
   ret
}

fn install() -> Result<(), Error> {
   // SAFETY: Discord.exe stays loaded for the life of the process.
   let image = unsafe { Image::loaded() }
      .into_iter()
      .find(|image| image.file_name().eq_ignore_ascii_case("Discord.exe"))
      .ok_or(Error::NoImage)?;
   let image = IMAGE.get_or_init(|| image);
   let mut sites: Vec<_> = image.scan(PREPAINT_CALL)
      .into_iter().map(|site| (site + CALL_AT, 12 * 8)).collect();
   sites.extend(image.scan(PREPAINT_CALL_V2)
      .into_iter().map(|site| (site + CALL_AT_V2, 13 * 8)));
   let [(site, window_arg)] = sites[..] else {
      return Err(Error::Pattern(sites.len()));
   };
   let shared = image.function_containing(site).ok_or(Error::Shared)?;
   if window_arg == 13 * 8 {
      let code = image.read(shared, 0x100).ok_or(Error::SharedAbi)?;
      // Eight pushes and a 108h frame put rbp at entry_rsp-C8h. Loading the
      // window from rbp+130h therefore reads entry_rsp+68h, shared argument 13.
      if SHARED_FRAME_V2.find_in(code).first() != Some(&0)
         || SHARED_WINDOW_V2.find_in(code).len() != 1
      {
         return Err(Error::SharedAbi);
      }
   }
   let bytes = image.read(site, 5).ok_or(Error::NoImage)?.to_vec();
   let rel = i32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
   PREPAINT.store((site + 5).wrapping_add_signed(rel as isize), Ordering::Release);
   WINDOW_ARG.store(window_arg, Ordering::Relaxed);

   phoenix_hook::shadowhook::init()?;
   // SAFETY: `shared` starts a function and the stub keeps its arguments.
   let observed = unsafe { phoenix_hook::x86::observe(image, shared, on_shared, 0) }?;
   // SAFETY: `prepaint` takes the target's arguments. The five-byte write is
   // not atomic, so a thread could in theory run the call mid-write; the UI
   // thread reaches it about once a millisecond while drawing.
   if let Err(err) = unsafe { image.hook_call(site, &[], prepaint as *const () as usize) } {
      // SAFETY: undoing the observe just made.
      let _ = unsafe { observed.remove() };
      return Err(err.into());
   }
   let base = image.pdata.map_or(0, |(base, ..)| base);
   win::log(&format!("observing +{:#x}, wrapping its call at +{:#x}", shared - base, site - base));
   if let Err(err) = divs::install(image) {
      win::log(&format!("divs not recorded: {err}"));
   }
   *HOOKS.lock().unwrap_or_else(PoisonError::into_inner) = Some(Hooks {
      site,
      bytes,
      observed,
   });
   Ok(())
}

/// Puts both hooks back. Their stubs stay mapped, so a thread inside one
/// finishes.
fn uninstall() {
   native::restore();
   let Some(hooks) = HOOKS.lock().unwrap_or_else(PoisonError::into_inner).take() else {
      return;
   };
   if let Some(image) = IMAGE.get() {
      divs::uninstall(image);
      // SAFETY: restoring the bytes `install` read from the same site.
      if let Err(err) = unsafe { image.write_code(hooks.site, &hooks.bytes) } {
         win::log(&format!("restoring the prepaint call: {err}"));
      }
   }
   // SAFETY: removing the observe `install` made.
   if let Err(err) = unsafe { hooks.observed.remove() } {
      win::log(&format!("removing the observer: {err}"));
   }
}

/// Has GPUI redraw every view, so the next frame replaces the tree with a
/// complete one.
pub fn rescan() {
   win::refresh_windows();
   recorder(|rec| rec.expect_full(Instant::now()));
}

fn run() {
   match std::net::TcpListener::bind(serve::ADDR) {
      Err(err) => win::log(&format!("binding {}: {err}", serve::ADDR)),
      Ok(listener) => {
         match install() {
            Ok(()) => {
               rescan();
               let overlay = overlay::start(MODULE.load(Ordering::Acquire));
               serve::run(&listener);
               overlay::stop(overlay);
            },
            Err(err) => win::log(&format!("not installed: {err}")),
         }
      },
   }
   uninstall();
   // Any prepaint already inside a hook returns within a frame.
   std::thread::sleep(std::time::Duration::from_millis(500));
   win::unload(MODULE.load(Ordering::Acquire));
}

/// Starts [`run`] on its own thread, since the loader lock is held here.
#[unsafe(no_mangle)]
extern "system" fn DllMain(module: usize, reason: u32, _: usize) -> i32 {
   const DLL_PROCESS_ATTACH: u32 = 1;
   if reason == DLL_PROCESS_ATTACH {
      MODULE.store(module, Ordering::Release);
      std::thread::spawn(run);
   }
   1
}
