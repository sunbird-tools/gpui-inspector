//! Each window's view tree as of its last full redraw, and which views hold a
//! point.
//!
//! Views arrive as entries into GPUI's shared view prepaint. A view's children
//! can only enter while its own per-view prepaint runs, which reports its start
//! and end, so a view that never started one has returned by the time the next
//! view enters.
//!
//! Discord's view cache keeps clean views from entering at all, so an ordinary
//! frame only lists the views on the way to whatever changed, and piecing those
//! together leaves views where they were before they moved. After
//! [`Recorder::expect_full`] asks for a redraw of every view (which GPUI does
//! 200 to 300 ms later, measured), the largest frame of the next [`ROUND`]
//! replaces the tree once the round is over. Discord skips some of those
//! redraws, and then the round only saw ordinary frames, so a round's frame
//! must be at least half the tree it replaces, unless the tree is [`STALE`].
//!
//! Between full redraws, ordinary frames still move the views they visit: GPUI
//! lays out again whatever moved (scrolled rows), so each visit's bounds replace
//! the bounds of the same view in the tree. [`Recorder::settled`] tells when
//! views have stopped moving, so a full redraw can then fix the structure.

use std::{
   collections::HashMap,
   time::{
      Duration,
      Instant,
   },
};

use serde::Serialize;

/// A frame starts with the window's root view and may add deferred layers
/// (popovers, menus) as further roots right after it. So a new frame starts
/// when, with no prepaint running, the first view comes again or a view comes
/// after this long a pause.
const GAP: Duration = Duration::from_millis(4);
/// How long after a full redraw is asked for its frame may start.
const ROUND: Duration = Duration::from_millis(500);
/// A tree this old gives way to any round's frame, so a page with fewer views
/// still replaces a larger one.
const STALE: Duration = Duration::from_secs(3);
/// A frame nothing has entered for this long is over.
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
   /// GPUI's `EntityId`, or 0 for a div.
   pub id:       u64,
   /// The view's type path, when its view struct carried a readable one.
   pub name:     Option<&'static str>,
   /// A div's GPUI element id (`Div::id`).
   #[serde(skip_serializing_if = "Option::is_none")]
   pub element:  Option<String>,
   pub bounds:   Bounds,
   pub children: Vec<Self>,
}

struct Entry {
   node:        Node,
   parent:      Option<usize>,
   /// Its per-view prepaint is running, so views entering now are its children.
   prepainting: bool,
}

#[derive(Default)]
struct Window {
   id:        usize,
   entries:   Vec<Entry>,
   /// Indices into `entries` of the views that may still get children.
   open:      Vec<usize>,
   last:      Option<Instant>,
   /// When the frame being recorded started.
   started:   Option<Instant>,
   /// When a full redraw was last asked for.
   asked:     Option<Instant>,
   /// The largest frame since then, and its size.
   best:      Option<(usize, Vec<Node>)>,
   roots:     Vec<Node>,
   /// How many views `roots` holds, and when it was taken.
   size:      usize,
   taken:     Option<Instant>,
   /// When an ordinary frame last moved a view of the tree.
   moved:     Option<Instant>,
}

/// Gives each view in `nodes` the bounds `fresh` has for its id, and returns
/// whether any changed.
fn update_bounds(nodes: &mut [Node], fresh: &HashMap<u64, Bounds>) -> bool {
   let mut changed = false;
   for node in nodes {
      if node.id != 0
         && let Some(&bounds) = fresh.get(&node.id)
         && bounds != node.bounds
      {
         node.bounds = bounds;
         changed = true;
      }
      changed |= update_bounds(&mut node.children, fresh);
   }
   changed
}

impl Window {
   /// Closes the views above the innermost running prepaint.
   fn close_leaves(&mut self) {
      while self.open.last().is_some_and(|&at| !self.entries[at].prepainting) {
         self.open.pop();
      }
   }

   /// Takes the round's largest frame once the round is over.
   fn promote(&mut self, now: Instant) {
      if self.asked.is_none_or(|asked| now - asked <= ROUND) {
         return;
      }
      let Some((size, roots)) = self.best.take() else {
         return;
      };
      let stale = self.taken.is_none_or(|taken| now - taken > STALE);
      if size * 2 >= self.size || stale {
         self.roots = roots;
         self.size = size;
         self.taken = Some(now);
      }
   }

   /// Ends the frame, keeping its views if it is the largest one so far since
   /// a full redraw was asked for.
   fn commit(&mut self) {
      let entries = std::mem::take(&mut self.entries);
      self.open.clear();
      let fresh = entries
         .iter()
         .filter(|entry| entry.node.id != 0)
         .map(|entry| (entry.node.id, entry.node.bounds))
         .collect();
      if update_bounds(&mut self.roots, &fresh) {
         self.moved = self.started.or(self.last);
      }
      let in_round = match (self.asked, self.started.take()) {
         (Some(asked), Some(started)) => started >= asked && started - asked <= ROUND,
         _ => false,
      };
      let size = entries.len();
      if !in_round || self.best.as_ref().is_some_and(|(best, _)| size <= *best) {
         return;
      }
      // Children come after their parent, so going backwards finishes each
      // child before it moves into its parent.
      let mut kids = vec![Vec::new(); entries.len()];
      let mut roots = Vec::new();
      for (at, entry) in entries.into_iter().enumerate().rev() {
         let mut node = entry.node;
         node.children = std::mem::take(&mut kids[at]);
         node.children.reverse();
         match entry.parent {
            Some(parent) => kids[parent].push(node),
            None => roots.push(node),
         }
      }
      roots.reverse();
      self.best = Some((size, roots));
   }
}

/// Fed by the hooks on Discord's UI thread, read by the server.
#[derive(Default)]
pub struct Recorder {
   windows: HashMap<usize, Window>,
   /// Names seen per entity, for visits whose view struct had none.
   names:   HashMap<u64, &'static str>,
   /// The last full redraw asked for, which windows seen later still expect.
   asked:   Option<Instant>,
}

/// Owned metadata and tree from one recorder lock, for agent snapshots.
pub struct WindowSnapshot {
   pub id:              usize,
   pub tree_age_ms:     Option<u128>,
   pub activity_age_ms: Option<u128>,
   pub roots:           Vec<Node>,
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
      let asked = self.asked;
      let id = self.windows.len() + 1;
      let w = self.windows.entry(window).or_insert_with(|| {
         Window {
            id,
            asked,
            ..Window::default()
         }
      });
      w.close_leaves();
      let new_frame = w.open.is_empty()
         && (w.entries.is_empty()
            || w.entries.first().is_some_and(|root| root.node.id == node.id)
            || w.last.is_some_and(|last| now - last > GAP));
      if new_frame {
         w.commit();
         w.promote(now);
         w.started = Some(now);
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

   /// A div with an element id starts its prepaint, inside whatever view or
   /// div is being prepainted. Its bounds come when it ends ([`Self::div_end`]).
   pub fn div_start(&mut self, window: usize, element: String) {
      let Some(w) = self.windows.get_mut(&window) else {
         return;
      };
      w.close_leaves();
      if w.open.is_empty() {
         // Outside any view: not part of a frame being recorded.
         return;
      }
      w.entries.push(Entry {
         node:        Node {
            id:       0,
            name:     None,
            element:  Some(element),
            bounds:   Bounds {
               x: 0.0,
               y: 0.0,
               w: 0.0,
               h: 0.0,
            },
            children: Vec::new(),
         },
         parent:      w.open.last().copied(),
         prepainting: true,
      });
      w.open.push(w.entries.len() - 1);
   }

   /// The innermost div's prepaint ends, having laid it out at `bounds`.
   pub fn div_end(&mut self, window: usize, bounds: Bounds) {
      let Some(w) = self.windows.get_mut(&window) else {
         return;
      };
      w.close_leaves();
      if let Some(&at) = w.open.last()
         && w.entries[at].node.element.is_some()
      {
         w.entries[at].node.bounds = bounds;
         w.entries[at].prepainting = false;
         w.open.pop();
      }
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

   /// Whether views moved and then stayed put for `quiet`, once per stop.
   pub fn settled(&mut self, now: Instant, quiet: Duration) -> bool {
      let mut settled = false;
      for w in self.windows.values_mut() {
         if w.moved.is_some_and(|moved| now - moved > quiet) {
            w.moved = None;
            settled = true;
         }
      }
      settled
   }

   /// GPUI took a request to redraw every view by `now`.
   pub fn expect_full(&mut self, now: Instant) {
      self.asked = Some(now);
      for w in self.windows.values_mut() {
         w.promote(now);
         w.asked = Some(now);
      }
   }

   /// Each window's views from its last full redraw, in paint order.
   pub fn frames(&mut self, now: Instant) -> Vec<&[Node]> {
      self
         .windows
         .values_mut()
         .map(|w| {
            if w.last.is_some_and(|last| now - last > IDLE) {
               w.commit();
            }
            w.promote(now);
            &*w.roots
         })
         .collect()
   }

   pub fn snapshot(&mut self, now: Instant) -> Vec<WindowSnapshot> {
      // Commit idle frames and promote finished redraw rounds before copying.
      self.frames(now);
      let mut windows: Vec<_> = self
         .windows
         .values()
         .map(|w| {
            WindowSnapshot {
               id:              w.id,
               tree_age_ms:     w.taken.map(|at| now.duration_since(at).as_millis()),
               activity_age_ms: w.last.map(|at| now.duration_since(at).as_millis()),
               roots:           w.roots.clone(),
            }
         })
         .collect();
      windows.sort_unstable_by_key(|w| w.id);
      windows
   }
}

/// The views holding `(x, y)`, outermost first. The root is the one painted
/// last, since deferred layers (popovers, menus) are roots of their own, but
/// not an empty layer as large as the window. Under it the chain is the
/// deepest one; of equally deep ones, the one ending in the smaller view, then
/// the one painted last. Large layers painted over their siblings (a scroll
/// area's `LeafView`, full-window layers whose own views were never recorded)
/// would otherwise cover everything before them.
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
   let largest = roots.iter().map(|root| root.bounds.w * root.bounds.h).fold(0.0, f32::max);
   let empty_layer = |root: &Node| root.children.is_empty() && root.bounds.w * root.bounds.h >= largest;
   let Some(root) = roots.iter().rev().find(|root| root.bounds.contains(x, y) && !empty_layer(root))
   else {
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
         element: None,
         bounds: Bounds { x, y, w, h },
         children: Vec::new(),
      }
   }

   fn names(rec: &mut Recorder, now: Instant, x: f32, y: f32) -> Vec<&'static str> {
      let frames = rec.frames(now);
      chain(frames[0], x, y).iter().map(|n| n.name.unwrap()).collect()
   }

   #[test]
   fn snapshots_keep_window_identity_and_report_freshness() {
      let now = Instant::now();
      let mut rec = Recorder::default();
      rec.expect_full(now);
      for window in [200, 100] {
         rec.visit(window, view(1, 0.0, 0.0, 100.0, 100.0), now);
         rec.leave(window);
      }
      let later = now + Duration::from_millis(600);
      let captured = rec.snapshot(later);
      assert_eq!(captured.iter().map(|w| w.id).collect::<Vec<_>>(), [1, 2]);
      assert_eq!(captured[0].tree_age_ms, Some(0));
      assert_eq!(captured[0].activity_age_ms, Some(600));
      assert_eq!(captured[0].roots.len(), 1);
      rec.visit(100, view(1, 20.0, 0.0, 100.0, 100.0), later);
      rec.leave(100);
      rec.visit(300, view(2, 0.0, 0.0, 100.0, 100.0), later);
      rec.leave(300);
      let next = rec.snapshot(later + Duration::from_millis(40));
      assert_eq!(next.iter().map(|w| w.id).collect::<Vec<_>>(), [1, 2, 3]);
      assert_eq!(next[1].roots[0].bounds.x, 20.0);
      assert_eq!(captured[1].roots[0].bounds.x, 0.0);
      assert_eq!(next[0].tree_age_ms, Some(40));
      assert_eq!(next[2].tree_age_ms, None);
   }

   #[test]
   fn keeps_only_full_frames() {
      let t0 = Instant::now();
      let mut rec = Recorder::default();
      rec.visit(1, view(0, 0.0, 0.0, 100.0, 100.0), t0);
      rec.expect_full(t0);
      // Frame 1, full: root > (left, right > button, layer), then a popover
      // root. Left has no prepaint of its own, so right is its sibling.
      let t1 = t0 + Duration::from_millis(40);
      let after = Duration::from_millis(600);
      rec.visit(1, view(0, 0.0, 0.0, 100.0, 100.0), t1);
      rec.enter(1);
      rec.visit(1, view(1, 0.0, 0.0, 50.0, 100.0), t1);
      rec.visit(1, view(2, 50.0, 0.0, 50.0, 100.0), t1);
      rec.enter(1);
      rec.visit(1, view(3, 60.0, 10.0, 10.0, 10.0), t1);
      rec.leave(1);
      // A full-window layer painted last, whose own views were not recorded.
      rec.visit(1, view(6, 0.0, 0.0, 100.0, 100.0), t1);
      rec.leave(1);
      rec.visit(1, view(4, 0.0, 50.0, 20.0, 20.0), t1);
      // An empty deferred layer as large as the window, painted last.
      rec.visit(1, view(6, 0.0, 0.0, 100.0, 100.0), t1);

      let t2 = t0 + after;
      assert_eq!(names(&mut rec, t2, 65.0, 15.0), ["Root", "Right", "Button"]);
      // Left and the layer are equally deep, and left is smaller.
      assert_eq!(names(&mut rec, t2, 10.0, 10.0), ["Root", "Left"]);
      assert_eq!(names(&mut rec, t2, 10.0, 60.0), ["Popover"]);
      assert_eq!(names(&mut rec, t2, 200.0, 0.0), Vec::<&str>::new());

      // Frame 2, ordinary: only the path to a modal comes. The tree stays as
      // the full frame left it.
      rec.visit(1, view(0, 0.0, 0.0, 100.0, 100.0), t2);
      rec.enter(1);
      rec.visit(1, view(1, 0.0, 0.0, 50.0, 100.0), t2);
      rec.enter(1);
      rec.visit(1, view(5, 0.0, 0.0, 30.0, 30.0), t2);
      rec.leave(1);
      rec.leave(1);
      let t3 = t2 + after;
      assert_eq!(names(&mut rec, t3, 65.0, 15.0), ["Root", "Right", "Button"]);
      assert_eq!(names(&mut rec, t3, 10.0, 10.0), ["Root", "Left"]);

      // Frame 3, full again: the modal shows, and the popover is gone. A
      // smaller frame in the same round does not replace it.
      rec.expect_full(t3);
      let t3b = t3 + Duration::from_millis(40);
      rec.visit(1, view(0, 0.0, 0.0, 100.0, 100.0), t3b);
      rec.enter(1);
      rec.visit(1, view(1, 0.0, 0.0, 50.0, 100.0), t3b);
      rec.enter(1);
      rec.visit(1, view(5, 0.0, 0.0, 30.0, 30.0), t3b);
      rec.leave(1);
      rec.visit(1, view(2, 50.0, 0.0, 50.0, 100.0), t3b);
      rec.enter(1);
      rec.visit(1, view(3, 60.0, 10.0, 10.0, 10.0), t3b);
      rec.leave(1);
      rec.leave(1);
      let t3c = t3b + Duration::from_millis(40);
      rec.visit(1, view(0, 0.0, 0.0, 100.0, 100.0), t3c);
      rec.leave(1);
      let t4 = t3 + after;
      assert_eq!(names(&mut rec, t4, 10.0, 10.0), ["Root", "Left", "Modal"]);
      assert_eq!(names(&mut rec, t4, 10.0, 60.0), ["Root", "Left"]);
      assert_eq!(rec.frames(t4)[0].len(), 1);

      // A round in which Discord skipped the redraw saw only a small frame.
      rec.expect_full(t4);
      let t4b = t4 + Duration::from_millis(40);
      rec.visit(1, view(0, 0.0, 0.0, 100.0, 100.0), t4b);
      rec.leave(1);
      let t5 = t4 + after;
      assert_eq!(names(&mut rec, t5, 10.0, 10.0), ["Root", "Left", "Modal"]);

      // Scrolling: an ordinary frame lays the button out lower, and the tree
      // follows before any full redraw.
      rec.visit(1, view(0, 0.0, 0.0, 100.0, 100.0), t5);
      rec.enter(1);
      rec.visit(1, view(3, 60.0, 50.0, 10.0, 10.0), t5);
      rec.leave(1);
      let t6 = t5 + Duration::from_millis(40);
      assert_eq!(names(&mut rec, t6, 65.0, 55.0), ["Root", "Right", "Button"]);
      assert_eq!(names(&mut rec, t6, 65.0, 15.0), ["Root", "Right"]);
      let quiet = Duration::from_millis(150);
      assert!(!rec.settled(t6, quiet));
      assert!(rec.settled(t6 + quiet, quiet));
      assert!(!rec.settled(t6 + quiet, quiet));


      // Recording that starts inside a frame (on right) still finds the next
      // frame's root.
      let mut late = Recorder::default();
      late.visit(1, view(2, 50.0, 0.0, 50.0, 100.0), t0);
      late.leave(1);
      late.expect_full(t0);
      for t in [t1, t1 + Duration::from_millis(40)] {
         late.visit(1, view(0, 0.0, 0.0, 100.0, 100.0), t);
         late.enter(1);
         late.visit(1, view(2, 50.0, 0.0, 50.0, 100.0), t);
         late.enter(1);
         late.visit(1, view(3, 60.0, 10.0, 10.0, 10.0), t);
         late.leave(1);
         late.leave(1);
      }
      assert_eq!(names(&mut late, t2, 65.0, 15.0), ["Root", "Right", "Button"]);
   }
   #[test]
   fn nests_named_divs_in_views() {
      let t0 = Instant::now();
      let mut rec = Recorder::default();
      rec.expect_full(t0);
      let t1 = t0 + Duration::from_millis(40);
      rec.visit(1, view(0, 0.0, 0.0, 100.0, 100.0), t1);
      rec.enter(1);
      rec.visit(1, view(3, 60.0, 50.0, 10.0, 10.0), t1);
      rec.enter(1);
      rec.div_start(1, "send-button".to_owned());
      rec.div_start(1, "icon".to_owned());
      rec.div_end(1, Bounds { x: 62.0, y: 52.0, w: 2.0, h: 2.0 });
      rec.div_end(1, Bounds { x: 61.0, y: 51.0, w: 5.0, h: 5.0 });
      rec.leave(1);
      rec.leave(1);
      let frames = rec.frames(t1 + Duration::from_millis(600));
      let ids = |x, y| {
         chain(frames[0], x, y)
            .iter()
            .map(|n| n.element.clone().unwrap_or_else(|| n.name.unwrap().to_owned()))
            .collect::<Vec<_>>()
      };
      assert_eq!(ids(62.5, 52.5), ["Root", "Button", "send-button", "icon"]);
      assert_eq!(ids(65.0, 55.0), ["Root", "Button", "send-button"]);
   }
}
