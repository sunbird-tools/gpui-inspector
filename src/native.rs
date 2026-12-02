//! Expose only the native Accessibility tab, preserving the client's
//! environment.

use std::sync::{
   Mutex,
   PoisonError,
};

use phoenix_hook::{
   image::Image,
   pattern::Pattern,
};
use serde::Serialize;

const REGISTRY: Pattern = Pattern::new(
   "48 89 C8 48 8D 0D ?? ?? ?? ?? 48 89 08 48 8D 0D ?? ?? ?? ?? 48 89 48 08 89 50 10 48 C1 EA 20 \
    88 50 14 C3",
);
const FILTER: Pattern = Pattern::new(
   "48 8B 01 8B 08 0F B6 40 04 48 C1 E0 20 48 09 C8 48 8B 0A 0F B6 49 12 48 8D 15 ?? ?? ?? ?? 48 \
    63 0C 8A 48 01 D1 FF E1",
);
const ENTRY_SIZE: usize = 24;
const GATE_SHIFT: usize = 16;
const GATE_MASK: usize = 0xFF << GATE_SHIFT;

#[derive(Clone, Copy)]
struct Gate {
   slot:     usize,
   original: usize,
}

impl Gate {
   const fn visible(self) -> usize {
      self.original & !GATE_MASK
   }
}

static GATE: Mutex<Option<Gate>> = Mutex::new(None);

#[derive(Serialize)]
pub struct Status {
   menu_enabled: bool,
   overridden:   bool,
   instruction:  &'static str,
}

fn relative(image: &Image<'_>, field: usize) -> Option<usize> {
   let bytes = image.read(field, 4)?.try_into().ok()?;
   (field + 4).checked_add_signed(i32::from_le_bytes(bytes) as isize)
}

fn keyword(image: &Image<'_>, entry: usize, wanted: &[u8]) -> bool {
   let Some(ptr) = image.read_usize(entry) else {
      return false;
   };
   let Some(len) = image
      .read_usize(entry + 8)
      .filter(|len| (1..=32).contains(len))
   else {
      return false;
   };
   (0..len).any(|i| {
      let Some(at) = ptr.checked_add(i * 16) else {
         return false;
      };
      image.read_usize(at + 8) == Some(wanted.len())
         && image
            .read_usize(at)
            .and_then(|p| image.read(p, wanted.len()))
            == Some(wanted)
   })
}

fn locate(image: &Image<'_>) -> Result<Gate, String> {
   let filters = image.scan(FILTER);
   let [filter] = filters[..] else {
      return Err("Native DevTools visibility filter is missing or ambiguous in this build".into());
   };
   let table = relative(image, filter + 26).ok_or("Invalid visibility jump table")?;
   // Gate zero must return true; gate four must test capability byte two.
   let always = relative(image, table).and_then(|p| p.checked_sub(4));
   let development = relative(image, table + 16).and_then(|p| p.checked_sub(20));
   if always.and_then(|p| image.read(p, 2)) != Some(&[0xB0, 1])
      || development.and_then(|p| image.read(p, 3)) != Some(&[0xC1, 0xE8, 0x10])
   {
      return Err("Native DevTools visibility gates changed; refusing to patch".into());
   }
   let mut entries = Vec::new();
   for at in image.scan(REGISTRY) {
      let (Some(start), Some(end)) = (relative(image, at + 6), relative(image, at + 16)) else {
         continue;
      };
      let Some(size) = end.checked_sub(start) else {
         continue;
      };
      if !start.is_multiple_of(8)
         || !size.is_multiple_of(ENTRY_SIZE)
         || !(2..=256).contains(&(size / ENTRY_SIZE))
         || image.read(start, size).is_none()
      {
         continue;
      }
      for entry in (start..end).step_by(ENTRY_SIZE) {
         if keyword(image, entry, b"a11y") && keyword(image, entry, b"screen reader") {
            entries.push(entry + 16);
         }
      }
   }
   entries.sort_unstable();
   entries.dedup();
   let [slot] = entries[..] else {
      return Err(
         "Native Accessibility registry entry is missing or ambiguous in this build".into(),
      );
   };
   let original = image
      .read_usize(slot)
      .ok_or("Unreadable Accessibility gate")?;
   if !matches!((original & GATE_MASK) >> GATE_SHIFT, 0 | 4) {
      return Err("Native Accessibility uses an unknown gate; refusing to patch".into());
   }
   Ok(Gate { slot, original })
}

/// `None` reads status; explicit booleans set visibility or restore the
/// original gate.
pub fn accessibility(enabled: Option<bool>) -> Result<Status, String> {
   let image = crate::IMAGE.get().ok_or("Inspector is not initialized")?;
   let mut guard = GATE.lock().unwrap_or_else(PoisonError::into_inner);
   let gate = if let Some(gate) = *guard {
      gate
   } else {
      let gate = locate(image)?;
      *guard = Some(gate);
      gate
   };
   let current = image
      .read_usize(gate.slot)
      .ok_or("Unreadable Accessibility gate")?;
   if current != gate.original && current != gate.visible() {
      return Err(
         "Accessibility metadata changed outside this tool; refusing to overwrite it".into(),
      );
   }
   let wanted = enabled.map_or(
      current,
      |on| if on { gate.visible() } else { gate.original },
   );
   if current != wanted {
      // SAFETY: one aligned registry word in the loaded image. All other fields
      // stay identical, and readers accept either complete visibility value.
      unsafe { image.swap_words(&[(gate.slot, wanted)]) }.map_err(|e| e.to_string())?;
   }
   drop(guard);
   if current != wanted {
      crate::rescan();
   }
   Ok(Status {
      menu_enabled: wanted & GATE_MASK == 0,
      overridden:   wanted != gate.original,
      instruction:  "Reopen the native DevTools overflow menu, then search Accessibility. \
                     Disabling restores menu visibility; it does not close an already-open tab.",
   })
}

pub fn restore() {
   if GATE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .is_none()
   {
      return;
   }
   if let Err(error) = accessibility(Some(false)) {
      crate::win::log(&format!("restoring native Accessibility gate: {error}"));
   }
}

#[cfg(test)]
mod tests {
   use std::borrow::Cow;

   use phoenix_hook::image::{
      Format,
      Segment,
   };

   use super::*;

   fn fixture() -> Image<'static> {
      let mut data = vec![0; 0x400];
      let put = |data: &mut [u8], at: usize, hex: &str| {
         let bytes: Vec<_> = hex
            .split_whitespace()
            .map(|b| u8::from_str_radix(b, 16).unwrap())
            .collect();
         data[at..at + bytes.len()].copy_from_slice(&bytes);
      };
      put(
         &mut data,
         0,
         "48 89 C8 48 8D 0D F6 01 00 00 48 89 08 48 8D 0D 1C 02 00 00 48 89 48 08 89 50 10 48 C1 \
          EA 20 88 50 14 C3",
      );
      put(
         &mut data,
         0x40,
         "48 8B 01 8B 08 0F B6 40 04 48 C1 E0 20 48 09 C8 48 8B 0A 0F B6 49 12 48 8D 15 E2 00 00 \
          00 48 63 0C 8A 48 01 D1 FF E1",
      );
      data[0x140..0x144].copy_from_slice(&0x60i32.to_le_bytes());
      data[0x150..0x154].copy_from_slice(&0x70i32.to_le_bytes());
      put(&mut data, 0x1A0, "B0 01");
      put(&mut data, 0x1B0, "C1 E8 10");
      data[0x200..0x208].copy_from_slice(&0x1280u64.to_le_bytes());
      data[0x208..0x210].copy_from_slice(&2u64.to_le_bytes());
      put(&mut data, 0x210, "1E 0A 04 00 00 00 00 00");
      data[0x280..0x288].copy_from_slice(&0x12C0u64.to_le_bytes());
      data[0x288..0x290].copy_from_slice(&4u64.to_le_bytes());
      data[0x290..0x298].copy_from_slice(&0x12D0u64.to_le_bytes());
      data[0x298..0x2A0].copy_from_slice(&13u64.to_le_bytes());
      data[0x2C0..0x2C4].copy_from_slice(b"a11y");
      data[0x2D0..0x2DD].copy_from_slice(b"screen reader");
      Image {
         path:            "native-fixture.exe".into(),
         format:          Format::Pe,
         build_id:        None,
         segments:        vec![Segment {
            addr:       0x1000,
            bytes:      Cow::Owned(data),
            executable: true,
            writable:   false,
         }],
         eh_frame_hdr:    None,
         arm_exidx:       None,
         pdata:           None,
         pointer_width:   8,
         function_starts: None,
      }
   }

   #[test]
   fn finds_gate_without_fixed_addresses_or_enum_ids() {
      let mut image = fixture();
      image.segments[0].bytes.to_mut()[0x210] = 72;
      let gate = locate(&image).unwrap();
      assert_eq!(gate.slot, 0x1210);
      assert_eq!(gate.original ^ gate.visible(), 4 << GATE_SHIFT);
      assert_eq!(gate.visible() & 0xFFFF, 0x0A48);
   }

   #[test]
   fn refuses_changed_filter_unknown_gates_and_ambiguous_entries() {
      let mut image = fixture();
      image.segments[0].bytes.to_mut()[0x1A1] = 0;
      assert!(locate(&image).is_err());
      let mut image = fixture();
      image.segments[0].bytes.to_mut()[0x212] = 3;
      assert!(locate(&image).is_err());
      let mut image = fixture();
      image.segments[0]
         .bytes
         .to_mut()
         .copy_within(0x200..0x218, 0x218);
      assert!(locate(&image).is_err());
      let mut image = fixture();
      image.segments[0].bytes.to_mut()[0x212] = 0;
      let gate = locate(&image).unwrap();
      assert_eq!(gate.original, gate.visible());
   }
}
