//! Probe: which functions hand a view's type name to GPUI's entity update, and
//! what they call next.

use std::collections::{
   HashMap,
   HashSet,
};

use phoenix_sigs::index::{
   Func,
   Index,
};

use crate::flow::{
   self,
   Val,
};

/// A call passing `"a::b::Type"` as `(ptr, len)` in arguments 2 and 3.
struct Named {
   func:   usize,
   callee: usize,
   name:   String,
   /// The call right after it in the same function.
   next:   Option<usize>,
}

fn type_name(ix: &Index<'_>, ptr: Val, len: Val) -> Option<String> {
   let (Val::Addr(ptr), Val::Imm(len)) = (ptr, len) else {
      return None;
   };
   if !(5..400).contains(&len) {
      return None;
   }
   let text = std::str::from_utf8(ix.image.read(ptr, len as usize)?).ok()?;
   let last = text.split('<').next()?.rsplit("::").next()?;
   (text.contains("::") && last.starts_with(|c: char| c.is_ascii_uppercase())).then(|| text.to_owned())
}

pub fn probe(ix: &Index<'_>) {
   let base = ix.image.pdata.map_or(0, |(base, ..)| base);
   let funcs = ix.heads(0, |_| true).into_iter().collect::<Vec<Func<'_>>>();
   let threads = std::thread::available_parallelism().map_or(1, usize::from);
   let chunk = funcs.len().div_ceil(threads).max(1);
   let named = std::thread::scope(|scope| {
      funcs
         .chunks(chunk)
         .map(|part| {
            scope.spawn(move || {
               let mut out = Vec::new();
               for func in part {
                  let mut calls = Vec::new();
                  flow::walk(ix, func, |call, _| {
                     calls.push((call.target, type_name(ix, call.args[2], call.args[3])));
                  });
                  for (at, (target, name)) in calls.iter().enumerate() {
                     if let (Some(callee), Some(name)) = (target, name) {
                        out.push(Named {
                           func:   func.start,
                           callee: *callee,
                           name:   name.clone(),
                           next:   calls.get(at + 1).and_then(|c| c.0),
                        });
                     }
                  }
               }
               out
            })
         })
         .collect::<Vec<_>>()
         .into_iter()
         .flat_map(|h| h.join().unwrap_or_default())
         .collect::<Vec<Named>>()
   });
   let mut by_callee = HashMap::<usize, (usize, HashSet<&str>)>::new();
   for n in &named {
      let e = by_callee.entry(n.callee).or_default();
      e.0 += 1;
      e.1.insert(&n.name);
   }
   let mut top = by_callee.iter().collect::<Vec<_>>();
   top.sort_by_key(|(_, (count, _))| std::cmp::Reverse(*count));
   println!("calls passing a type name: {}", named.len());
   for (callee, (count, names)) in top.iter().take(5) {
      println!("  callee {:#x}: {count} calls, {} names", *callee - base, names.len());
   }
   let Some(&(&update, _)) = top.first() else {
      return;
   };
   // Render entries: update-with-name functions that a closure vtable
   // `[drop, size, align, call, call]` holds.
   let candidates = named.iter().filter(|n| n.callee == update).map(|n| n.func).collect::<HashSet<usize>>();
   let width = ix.image.pointer_width;
   let mut held = HashSet::<usize>::new();
   for segment in ix.image.segments.iter().filter(|s| !s.executable) {
      for (at, word) in segment.bytes.chunks_exact(width).enumerate() {
         let value = u64::from_le_bytes(word.try_into().unwrap_or([0; 8])) as usize;
         if !candidates.contains(&value) || at < 4 {
            continue;
         }
         let read = |back: usize| ix.image.read_usize(segment.addr + (at - back) * width);
         let vtable = |slot: usize| {
            read(slot + 3).is_some_and(|size| size < 0x1000)
               && read(slot + 2).is_some_and(|align| align.is_power_of_two() && align <= 64)
         };
         // The entry is the vtable's first or second method.
         if vtable(0) || vtable(1) {
            held.insert(value);
         }
      }
   }
   let mut views = HashMap::<&str, Vec<usize>>::new();
   for n in named.iter().filter(|n| n.callee == update && held.contains(&n.func)) {
      let funcs = views.entry(n.name.as_str()).or_default();
      if !funcs.contains(&n.func) {
         funcs.push(n.func);
      }
   }
   let discord = views.iter().filter(|(name, _)| name.starts_with("discord") || name.starts_with("mana")).collect::<Vec<_>>();
   println!(
      "update functions held in a closure vtable: {} for {} types ({} discord/mana); exactly one: {}",
      held.len(),
      views.len(),
      discord.len(),
      discord.iter().filter(|(_, f)| f.len() == 1).count()
   );
   let mut sample = discord.iter().map(|(n, f)| (*n, f.clone())).collect::<Vec<_>>();
   sample.sort();
   for (name, funcs) in sample.iter().step_by(40).take(25) {
      let funcs = funcs.iter().map(|f| format!("{:#x}", f - base)).collect::<Vec<_>>().join(" ");
      println!("  {name}  {funcs}");
   }
   for want in ["user_panel_view::PanelView", "pane::ChatPaneView", "quick_switcher::QuickSwitcherView", "friends::FriendsPage", "rail::view::RailView"] {
      let hit = views.iter().filter(|(n, _)| n.ends_with(want)).map(|(n, f)| format!("{n} {:?}", f.iter().map(|f| format!("{:#x}", f - base)).collect::<Vec<_>>())).collect::<Vec<_>>();
      println!("  {want}: {hit:?}");
   }
}

/// Probe: the closures passed as arguments 13 and 14 to `mount` (an RVA),
/// and the type each one's call method updates.
pub fn probe_mount(ix: &Index<'_>, mount: usize) {
   let base = ix.image.pdata.map_or(0, |(base, ..)| base);
   let mount = base + mount;
   let width = ix.image.pointer_width;
   let mut callers = ix.call_sites(mount).into_iter().filter_map(|site| ix.function(site)).collect::<Vec<_>>();
   callers.sort_by_key(|f| f.start);
   callers.dedup_by_key(|f| f.start);
   let mut found = Vec::new();
   let mut no_vtable = 0;
   for caller in &callers {
      flow::walk(ix, caller, |call, _| {
         if call.target != Some(mount) {
            return;
         }
         let Val::Addr(vtable) = call.args[14] else {
            no_vtable += 1;
            return;
         };
         let methods = (3..6).filter_map(|slot| ix.image.read_usize(vtable + slot * width)).collect::<Vec<_>>();
         // A type name passed anywhere in the vtable's methods, or in what
         // they call, two calls deep.
         let mut name = None;
         let mut level = methods.clone();
         for _ in 0..3 {
            let mut next = Vec::new();
            for &func in &level {
               let Some(func) = ix.function(func).filter(|f| f.start == func && f.size() < 0x4000) else {
                  continue;
               };
               flow::walk(ix, &func, |inner, _| {
                  if name.is_none() {
                     name = (0..8)
                        .find_map(|at| type_name(ix, inner.args[at], inner.args[at + 1]))
                        .map(|n| (n, func.start));
                  }
                  next.extend(inner.target);
               });
               if name.is_some() {
                  break;
               }
            }
            if name.is_some() {
               break;
            }
            next.truncate(32);
            level = next;
         }
         found.push((caller.start, vtable, name));
      });
   }
   let named = found.iter().filter(|f| f.2.is_some()).count();
   let mut names = found.iter().filter_map(|f| f.2.as_ref().map(|n| n.0.as_str())).collect::<Vec<_>>();
   names.sort_unstable();
   names.dedup();
   println!(
      "{} callers, {} mount calls, {} without a vtable at arg 14, {} with a named render entry, {} distinct types",
      callers.len(),
      found.len(),
      no_vtable,
      named,
      names.len()
   );
   for name in names.iter().step_by(names.len().max(1) / 30 + 1) {
      let entry = found.iter().find_map(|f| f.2.as_ref().filter(|n| n.0 == *name).map(|n| n.1)).unwrap_or(0);
      println!("  {:#x} {name}", entry - base);
   }
   for (caller, vtable, name) in found.iter().filter(|f| f.2.is_none()).take(5) {
      println!("  unnamed: caller {:#x} vtable {:#x}", caller - base, vtable - base);
   }
}
