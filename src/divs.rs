//! Divs and their GPUI element ids, from the prepaints GPUI's element wrappers
//! (`Drawable<Div>` and `Stateful<Div>`) run for every div.
//!
//! These prepaints are reached through element vtables, so swapping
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
// New builds outline the ID read into a getter taking the Div at wrapper+80h.
// Verify both the call setup and its callee, not just the wrapper's panic text.
const ID_CALL: Pattern = Pattern::new(
   "4C 8D B1 80 00 00 00 C6 85 ?? ?? ?? ?? 01 \
    48 8D 8D ?? ?? ?? ?? 4C 89 F2 E8",
);
const ID_GETTER: Pattern = Pattern::new(
   "48 8B 5A 08 0F B6 BB 90 03 00 00 81 FF FF 00 00 00",
);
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

static ORIGINAL: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
/// The vtable slots and the stub they held.
static SLOTS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

type Prepaint = unsafe extern "C" fn(usize, usize, usize) -> usize;

/// Where the wrapper keeps the bounds prepaint laid the div out at.
const BOUNDS: usize = 0x28;

fn reads_element_id(image: &Image<'_>, func: usize) -> bool {
   let Some(code) = image.read(func, 0x200) else {
      return false;
   };
   if !ID_CHECK.find_in(code).is_empty() {
      return true;
   }
   ID_CALL.find_in(code).into_iter().any(|at| {
      let Some(bytes) = code.get(at + 25..at + 29) else {
         return false;
      };
      let rel = i32::from_le_bytes(bytes.try_into().expect("four-byte call displacement"));
      let target = (func + at + 29).wrapping_add_signed(rel as isize);
      image.function_containing(target) == Some(target)
         && image.read(target, 0x50).is_some_and(|getter| !ID_GETTER.find_in(getter).is_empty())
   })
}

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

extern "C" fn prepaint<const SLOT: usize>(this: usize, window: usize, cx: usize) -> usize {
   let element = std::panic::catch_unwind(|| {
      let interactivity = win::read_usize(this + INTERACTIVITY)?;
      let element = element_id(interactivity + ELEMENT_ID)?;
      crate::recorder(|rec| rec.div_start(window, element));
      Some(())
   })
   .ok()
   .flatten();
   // SAFETY: ORIGINAL is the stub the slots held, which takes these arguments.
   let original: Prepaint = unsafe { std::mem::transmute(ORIGINAL[SLOT].load(Ordering::Acquire)) };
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

/// Finds the div prepaints and wraps their element vtables.
pub fn install(image: &Image<'static>) -> Result<(), Error> {
   // Rust merges literals, so the message can sit in more than one blob.
   let literals = image.find_bytes(BEFORE_PREPAINT);
   let mut funcs = literals
      .iter()
      .flat_map(|&literal| image.rip_refs(literal..literal + 1))
      .filter_map(|(field, _)| image.function_containing(field))
      .filter(|&func| reads_element_id(image, func))
      .collect::<Vec<_>>();
   funcs.sort_unstable();
   funcs.dedup();
   // Div and Stateful<Div> may share a prepaint or have separate functions.
   // Each distinct stub needs its own original, even though the ABI agrees.
   let mut stubs = Vec::new();
   for func in funcs {
      stubs.extend(image.rip_refs(func..func + 1)
         .into_iter()
         .map(|(field, _)| field - 1)
         .filter(|&at| image.read(at, 1) == Some(&[0xE9]))
         .map(|stub| (func, stub, image.pointers_to(stub)))
         .filter(|(_, _, slots)| !slots.is_empty()));
   }
   if stubs.is_empty() || stubs.len() > ORIGINAL.len() {
      return Err(Error::Locate("expected one or two element-id prepaints with vtable stubs"));
   }
   let detours = [prepaint::<0> as *const () as usize, prepaint::<1> as *const () as usize];
   let mut writes = Vec::new();
   let mut saved = Vec::new();
   for (index, &(_, stub, ref slots)) in stubs.iter().enumerate() {
      ORIGINAL[index].store(stub, Ordering::Release);
      writes.extend(slots.iter().map(|&slot| (slot, detours[index])));
      saved.extend(slots.iter().map(|&slot| (slot, stub)));
   }
   // SAFETY: each slot is an aligned vtable word holding `stub`, and the
   // detour takes the same arguments; a call reads the slot once.
   unsafe { image.swap_words(&writes) }?;
   *SLOTS.lock().unwrap_or_else(PoisonError::into_inner) = saved;
   let base = image.pdata.map_or(0, |(base, ..)| base);
   for (func, _, slots) in stubs {
      win::log(&format!(
         "div prepaint +{:#x}, vtable slots {:x?}",
         func - base,
         slots.iter().map(|slot| slot - base).collect::<Vec<_>>()
      ));
   }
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

#[cfg(test)]
mod tests {
   use std::borrow::Cow;

   use phoenix_hook::image::{Format, Segment};

   use super::*;

   fn fixture(call_target: i32, getter_offset: u8) -> Image<'static> {
      let mut bytes = vec![0xCC; 0x500];
      // The wrapper passes its embedded Div, not the wrapper itself, to the
      // outlined getter. Its displacement resolves from the end of the call.
      let call = [
         0x4C, 0x8D, 0xB1, 0x80, 0, 0, 0, 0xC6, 0x85, 0x1F, 2, 0, 0, 1,
         0x48, 0x8D, 0x8D, 0xB0, 0, 0, 0, 0x4C, 0x89, 0xF2, 0xE8,
      ];
      bytes[0xB9..0xD2].copy_from_slice(&call);
      bytes[0xD2..0xD6].copy_from_slice(&(call_target - 0xD6).to_le_bytes());
      bytes[0x300..0x311].copy_from_slice(&[
         0x48, 0x8B, 0x5A, 8, 0x0F, 0xB6, 0xBB, getter_offset, 3, 0, 0,
         0x81, 0xFF, 0xFF, 0, 0, 0,
      ]);
      bytes[0x400..0x404].copy_from_slice(&0x300u32.to_le_bytes());
      bytes[0x404..0x408].copy_from_slice(&0x350u32.to_le_bytes());
      bytes[0x408..0x40C].fill(0);
      Image {
         path: "fixture.exe".to_owned(),
         format: Format::Pe,
         build_id: None,
         segments: vec![Segment {
            addr: 0x1000,
            bytes: Cow::Owned(bytes),
            executable: true,
            writable: false,
         }],
         eh_frame_hdr: None,
         arm_exidx: None,
         pdata: Some((0x1000, 0x1400, 12)),
         pointer_width: 8,
         function_starts: None,
      }
   }

   #[test]
   fn outlined_id_requires_a_valid_getter_at_the_call_target() {
      assert!(reads_element_id(&fixture(0x300, 0x90), 0x1000));
      assert!(!reads_element_id(&fixture(0x301, 0x90), 0x1000));
      assert!(!reads_element_id(&fixture(0x300, 0x98), 0x1000));
      assert!(!reads_element_id(&fixture(0x900, 0x90), 0x1000));
   }
}
