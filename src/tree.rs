//! Each window's view tree as of its last frame, and which views hold a point.
//!
//! Views arrive as entries into GPUI's shared view prepaint. A view's children
//! can only enter while its own per-view prepaint runs, which reports its start
//! and end, so a view that never started one has returned by the time the next
//! view enters.
//!
//! Discord's view cache keeps clean views from entering at all, so a frame only
//! lists the views on the way to whatever changed. Each view keeps the children
//! it had before, with the ones that came again swapped in. A view that went
//! away stays until a rescan ([`Recorder::clear`] and a full redraw).
// ponytail: stale views linger until a rescan; hooking the cache's skip would
// let a frame drop exactly the children it no longer has.

use std::{
   collections::HashMap,
   time::{
      Duration,
      Instant,
   },
};

use serde::Serialize;

/// A frame starts with the window's root view and may add deferred layers
/// (popovers, menus) as further roots, so a frame ends when the root comes
/// again or when nothing has entered for this long.
const IDLE: Duration = Duration::from_millis(30);

/// A rectangle in the window's logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Bounds {
   pub x: f32,
   pub y: f32,
   pub w: f32,
   pub h: f32,
}

impl Bounds {
   fn contains(&self, x: f32, y: f32) -> bool {
      (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
   }
}

/// One view GPUI prepainted.
#[derive(Clone, Debug, Serialize)]
pub struct Node {
   /// GPUI's `EntityId`.
   pub id:       u64,
   /// The view's type path, when its view struct carried a readable one.
   pub name:     Option<&'static str>,
   pub bounds:   Bounds,
   pub children: Vec<Self>,
}

struct Entry {
   node:       Node,
   parent:     Option<usize>,
   /// Its per-view prepaint is running, so views entering now are its children.
   prepainting: bool,
}

#[derive(Default)]
struct Window {
   entries: Vec<Entry>,
   /// Indices into `entries` of the views that may still get children.
   open:    Vec<usize>,
   last:    Option<Instant>,
   roots:   Vec<Node>,
}

/// `old` with each child that came again swapped for its new version, then the
/// children it did not have.
fn merge(old: &[Node], mut new: Vec<Node>) -> Vec<Node> {
   let mut out = old
      .iter()
      .map(|child| {
         new.iter()
            .position(|again| again.id == child.id)
            .map_or_else(|| child.clone(), |at| new.remove(at))
      })
      .collect::<Vec<_>>();
   out.append(&mut new);
   out
}

impl Window {
   /// Closes the views above the innermost running prepaint.
   fn close_leaves(&mut self) {
      while self.open.last().is_some_and(|&at| !self.entries[at].prepainting) {
         self.open.pop();
      }
   }

   /// Folds the frame's entries into [`Self::roots`].
   fn commit(&mut self) {
      if self.entries.is_empty() {
         return;
      }
      let mut previous = HashMap::new();
      let mut stack = self.roots.iter().collect::<Vec<_>>();
      while let Some(node) = stack.pop() {
         previous.entry(node.id).or_insert(node);
         stack.extend(&node.children);
      }
      let entries = std::mem::take(&mut self.entries);
      self.open.clear();
      // Children come after their parent, so going backwards finishes each
      // child before it moves into its parent.
      let mut kids = vec![Vec::new(); entries.len()];
      let mut roots = Vec::new();
      for (at, entry) in entries.into_iter().enumerate().rev() {
         let mut node = entry.node;
         let mut own = std::mem::take(&mut kids[at]);
         own.reverse();
         node.children = merge(previous.get(&node.id).map_or(&[], |old| &old.children), own);
         match entry.parent {
            Some(parent) => kids[parent].push(node),
            None => roots.push(node),
         }
      }
      roots.reverse();
      self.roots = roots;
   }
}

/// Fed by the hooks on Discord's UI thread, read by the server.
#[derive(Default)]
pub struct Recorder {
   windows: HashMap<usize, Window>,
   /// Names seen per entity, for visits whose view struct had none.
   names:   HashMap<u64, &'static str>,
}

impl Recorder {
   /// A view entering the shared prepaint.
   pub fn visit(&mut self, window: usize, mut node: Node, now: Instant) {
      match node.name {
         Some(name) => {
            self.names.insert(node.id, name);
         },
         None => node.name = self.names.get(&node.id).copied(),
      }
      let w = self.windows.entry(window).or_default();
      if w.entries.first().is_some_and(|root| root.node.id == node.id)
         || w.last.is_some_and(|last| now - last > IDLE)
      {
         w.commit();
      }
      w.close_leaves();
      w.last = Some(now);
      w.entries.push(Entry {
         node,
         parent: w.open.last().copied(),
         prepainting: false,
      });
      w.open.push(w.entries.len() - 1);
   }

   /// The last view to enter starts its own prepaint.
   pub fn enter(&mut self, window: usize) {
      let Some(w) = self.windows.get_mut(&window) else {
         return;
      };
      if let Some(&at) = w.open.last() {
         w.entries[at].prepainting = true;
      }
   }

   /// The innermost running prepaint ends.
   pub fn leave(&mut self, window: usize) {
      let Some(w) = self.windows.get_mut(&window) else {
         return;
      };
      w.close_leaves();
      if let Some(at) = w.open.pop() {
         w.entries[at].prepainting = false;
      }
   }

   /// Forgets every window's views, so the next full redraw starts over.
   pub fn clear(&mut self) {
      self.windows.clear();
   }

   /// Each window's views from its last finished frame, in paint order.
   pub fn frames(&mut self, now: Instant) -> Vec<&[Node]> {
      self
         .windows
         .values_mut()
         .map(|w| {
            if w.last.is_some_and(|last| now - last > IDLE) {
               w.commit();
            }
            &*w.roots
         })
         .collect()
   }
}

/// The views holding `(x, y)`, outermost first. The root is the one painted
/// last, since deferred layers (popovers, menus) are roots of their own. Under
/// it the chain is the deepest one; of equally deep ones, the one ending in
/// the smaller view, then the one painted last. Large layers painted over
/// their siblings (a scroll area's `LeafView`, full-window layers whose own
/// views were never recorded) would otherwise cover everything before them.
pub fn chain(roots: &[Node], x: f32, y: f32) -> Vec<&Node> {
   fn area(chain: &[&Node]) -> f32 {
      chain.last().map_or(f32::INFINITY, |node| node.bounds.w * node.bounds.h)
   }
   fn deepest(level: &[Node], x: f32, y: f32) -> Vec<&Node> {
      let mut best = Vec::new();
      for node in level.iter().filter(|node| node.bounds.contains(x, y)) {
         let mut chain = vec![node];
         chain.extend(deepest(&node.children, x, y));
         let better = chain.len() > best.len()
            || (chain.len() == best.len() && area(&chain) <= area(&best));
         if better {
            best = chain;
         }
      }
      best
   }
   let Some(root) = roots.iter().rev().find(|root| root.bounds.contains(x, y)) else {
      return Vec::new();
   };
   let mut chain = vec![root];
   chain.extend(deepest(&root.children, x, y));
   chain
}

#[cfg(test)]
mod tests {
   use super::*;

   const NAMES: [&str; 7] = ["Root", "Left", "Right", "Button", "Popover", "Modal", "Layer"];

   fn view(id: u64, x: f32, y: f32, w: f32, h: f32) -> Node {
      Node {
         id,
         name: Some(NAMES[usize::try_from(id).unwrap()]),
         bounds: Bounds { x, y, w, h },
         children: Vec::new(),
      }
   }

   fn names(rec: &mut Recorder, now: Instant, x: f32, y: f32) -> Vec<&'static str> {
      let frames = rec.frames(now);
      chain(frames[0], x, y).iter().map(|n| n.name.unwrap()).collect()
   }

   #[test]
   fn nests_by_prepaint_and_keeps_cached_children() {
      let t0 = Instant::now();
      let mut rec = Recorder::default();
      // Frame 1: root > (left, right > button), then a popover root. Left is
      // visited without a prepaint of its own, so right is its sibling.
      rec.visit(1, view(0, 0.0, 0.0, 100.0, 100.0), t0);
      rec.enter(1);
      rec.visit(1, view(1, 0.0, 0.0, 50.0, 100.0), t0);
      rec.visit(1, view(2, 50.0, 0.0, 50.0, 100.0), t0);
      rec.enter(1);
      rec.visit(1, view(3, 60.0, 10.0, 10.0, 10.0), t0);
      rec.leave(1);
      // A full-window layer painted last, whose own views were not recorded.
      rec.visit(1, view(6, 0.0, 0.0, 100.0, 100.0), t0);
      rec.leave(1);
      rec.visit(1, view(4, 0.0, 50.0, 20.0, 20.0), t0);

      let t1 = t0 + Duration::from_millis(40);
      assert_eq!(names(&mut rec, t1, 65.0, 15.0), ["Root", "Right", "Button"]);
      // Left and the layer are equally deep, and left is smaller.
      assert_eq!(names(&mut rec, t1, 10.0, 10.0), ["Root", "Left"]);
      assert_eq!(names(&mut rec, t1, 10.0, 60.0), ["Popover"]);
      assert_eq!(names(&mut rec, t1, 200.0, 0.0), Vec::<&str>::new());

      // Frame 2: only the path to left's new modal comes; right and its
      // button come from the cache and stay.
      rec.visit(1, view(0, 0.0, 0.0, 100.0, 100.0), t1);
      rec.enter(1);
      rec.visit(1, view(1, 0.0, 0.0, 50.0, 100.0), t1);
      rec.enter(1);
      rec.visit(1, view(5, 0.0, 0.0, 30.0, 30.0), t1);
      rec.leave(1);
      rec.leave(1);

      let t2 = t1 + Duration::from_millis(40);
      assert_eq!(names(&mut rec, t2, 65.0, 15.0), ["Root", "Right", "Button"]);
      assert_eq!(names(&mut rec, t2, 10.0, 10.0), ["Root", "Left", "Modal"]);
      // The popover was a root of its own, not drawn again.
      assert_eq!(names(&mut rec, t2, 10.0, 60.0), ["Root", "Left"]);
      assert_eq!(rec.frames(t2)[0].len(), 1);
   }
}
