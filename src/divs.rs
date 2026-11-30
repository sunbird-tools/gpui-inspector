//! Divs and their GPUI element ids, from the prepaint GPUI's element wrapper
//! (`Drawable<Div>`, shared with `Stateful<Div>`) runs for every div.
//!
//! That prepaint is only reached through the two element vtables, so swapping
//! their slots wraps it without patching code Sunbird may also hook.

use std::sync::{
   Mutex,
   PoisonError,
   atomic::{
      AtomicUsize,
      Ordering,
   },
};

use phoenix_hook::{
   image::Image,
   pattern::Pattern,
};

use crate::win;

/// The literal only the element wrappers' prepaints load.
const BEFORE_PREPAINT: &[u8] = b"must call request_layout before prepaint";
/// `cmp byte ptr [reg+390h],0FFh`: the div's element id is `None`.
const ID_CHECK: Pattern = Pattern::new("80 ?? 90 03 00 00 FF");
/// Where the wrapper keeps the div's boxed `Interactivity`, and where that
/// keeps the `ElementId`.
const INTERACTIVITY: usize = 0x88;
pub const ELEMENT_ID: usize = 0x390;

#[derive(Debug, flub::Error)]
pub enum Error {
   #[error("div prepaint: {0}")]
   Locate(&'static str),
   #[error(transparent)]
   Hook(#[from] phoenix_hook::Error),
}

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The vtable slots and the stub they held.
static SLOTS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

type Prepaint = unsafe extern "C" fn(usize, usize, usize) -> usize;

/// Where the wrapper keeps the bounds prepaint laid the div out at.
const BOUNDS: usize = 0x28;

/// A `SharedString` at `at`: a tag byte, then a pointer and a length. Tag
/// `0x18` borrows a `&'static str`; `0x19` holds an `Arc<str>`, whose text
/// follows its two counts.
fn shared_string(at: usize) -> Option<String> {
   const STATIC: u8 = 0x18;
   const ARC: u8 = 0x19;
   let tag = win::read_usize(at)?.to_le_bytes()[0];
   let ptr = win::read_usize(at + 8)?;
   let len = win::read_usize(at + 16)?;
   let text = match tag {
      STATIC if len < 512 => ptr,
      ARC if len < 512 => ptr + 16,
      _ => return None,
   };
   String::from_utf8(win::read_bytes(text, len)?).ok()
}

/// The `ElementId` at `at`, as GPUI prints it, when the div has one.
fn element_id(at: usize) -> Option<String> {
   const INTEGER: u8 = 1;
   const NAME: u8 = 2;
   const NAMED_INTEGER: u8 = 5;
   const NONE: u8 = 0xFF;
   match win::read_usize(at)?.to_le_bytes()[0] {
      NONE => None,
      INTEGER => Some(win::read_usize(at + 8)?.to_string()),
      NAME => shared_string(at + 8),
      NAMED_INTEGER => Some(format!("{}-{}", shared_string(at + 16)?, win::read_usize(at + 8)?)),
      tag => Some(format!("(id kind {tag})")),
   }
}

extern "C" fn prepaint(this: usize, window: usize, cx: usize) -> usize {
   let element = std::panic::catch_unwind(|| {
      let interactivity = win::read_usize(this + INTERACTIVITY)?;
      let element = element_id(interactivity + ELEMENT_ID)?;
      crate::recorder(|rec| rec.div_start(window, element));
      Some(())
   })
   .ok()
   .flatten();
   // SAFETY: ORIGINAL is the stub the slots held, which takes these arguments.
   let original: Prepaint = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
   // SAFETY: forwarding the caller's own arguments.
   let ret = unsafe { original(this, window, cx) };
   if element.is_some() {
      let _ = std::panic::catch_unwind(|| {
         let word = |at: usize| win::read_usize(this + BOUNDS + at).unwrap_or_default();
         let (xy, wh) = (word(0), word(8));
         #[expect(clippy::cast_possible_truncation, reason = "two f32s per word")]
         let bounds = crate::tree::Bounds {
            x: f32::from_bits(xy as u32),
            y: f32::from_bits((xy >> 32) as u32),
            w: f32::from_bits(wh as u32),
            h: f32::from_bits((wh >> 32) as u32),
         };
         crate::recorder(|rec| rec.div_end(window, bounds));
      });
   }
   ret
}

/// Finds the div prepaint and points both element vtables at [`prepaint`].
pub fn install(image: &Image<'static>) -> Result<(), Error> {
   // Rust merges literals, so the message can sit in more than one blob.
   let literals = image.find_bytes(BEFORE_PREPAINT);
   let mut funcs = literals
      .iter()
      .flat_map(|&literal| image.rip_refs(literal..literal + 1))
      .filter_map(|(field, _)| image.function_containing(field))
      .filter(|&func| image.read(func, 0x200).is_some_and(|code| !ID_CHECK.find_in(code).is_empty()))
      .collect::<Vec<_>>();
   funcs.sort_unstable();
   funcs.dedup();
   let [func] = funcs[..] else {
      return Err(Error::Locate("expected one prepaint reading the element id"));
   };
   // The vtables hold a `jmp rel32` stub to it, which has no unwind entry.
   let stubs = image
      .rip_refs(func..func + 1)
      .into_iter()
      .map(|(field, _)| field - 1)
      .filter(|&at| image.read(at, 1) == Some(&[0xE9]))
      .map(|stub| (stub, image.pointers_to(stub)))
      .filter(|(_, slots)| !slots.is_empty())
      .collect::<Vec<_>>();
   let [(stub, ref slots)] = stubs[..] else {
      return Err(Error::Locate("expected one vtable stub jumping to the prepaint"));
   };
   ORIGINAL.store(stub, Ordering::Release);
   let detour = prepaint as *const () as usize;
   let writes = slots.iter().map(|&slot| (slot, detour)).collect::<Vec<_>>();
   // SAFETY: each slot is an aligned vtable word holding `stub`, and the
   // detour takes the same arguments; a call reads the slot once.
   unsafe { image.swap_words(&writes) }?;
   *SLOTS.lock().unwrap_or_else(PoisonError::into_inner) =
      slots.iter().map(|&slot| (slot, stub)).collect();
   let base = image.pdata.map_or(0, |(base, ..)| base);
   win::log(&format!(
      "div prepaint +{:#x}, vtable slots {:x?}",
      func - base,
      slots.iter().map(|slot| slot - base).collect::<Vec<_>>()
   ));
   Ok(())
}

/// Puts the vtable slots back.
pub fn uninstall(image: &Image<'static>) {
   let slots = std::mem::take(&mut *SLOTS.lock().unwrap_or_else(PoisonError::into_inner));
   // SAFETY: restoring the words `install` replaced.
   if let Err(err) = unsafe { image.swap_words(&slots) } {
      win::log(&format!("restoring the div vtables: {err}"));
   }
}
