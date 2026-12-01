//! Versioned snapshots for clients that do not control the mouse.

use std::time::Instant;

use serde::Serialize;

use crate::tree::{
   Bounds,
   Node,
};

#[derive(Serialize)]
pub struct Snapshot {
   api_version:      u32,
   coordinate_space: &'static str,
   hit_test:         &'static str,
   unavailable:      [&'static str; 4],
   windows:          Vec<Window>,
}

#[derive(Serialize)]
struct Window {
   id:              String,
   tree_age_ms:     Option<u128>,
   activity_age_ms: Option<u128>,
   roots:           Vec<SnapshotNode>,
}

#[derive(Serialize)]
struct SnapshotNode {
   // EntityId can exceed JavaScript's exact integer range.
   entity_id: Option<String>,
   name:      Option<&'static str>,
   element:   Option<String>,
   bounds:    Bounds,
   children:  Vec<Self>,
}

impl From<Node> for SnapshotNode {
   fn from(node: Node) -> Self {
      Self {
         entity_id: node.element.is_none().then(|| node.id.to_string()),
         name:      node.name,
         element:   node.element,
         bounds:    node.bounds,
         children:  node.children.into_iter().map(Self::from).collect(),
      }
   }
}

pub fn snapshot() -> Snapshot {
   let windows = crate::recorder(|rec| rec.snapshot(Instant::now()));
   Snapshot {
      api_version:      1,
      coordinate_space: "window_client_logical_pixels",
      hit_test:         "bounds_heuristic_not_input_dispatch",
      unavailable:      ["text", "style", "view_state", "screen_coordinates"],
      windows:          windows
         .into_iter()
         .map(|w| {
            Window {
               id:              format!("w{}", w.id),
               tree_age_ms:     w.tree_age_ms,
               activity_age_ms: w.activity_age_ms,
               roots:           w.roots.into_iter().map(SnapshotNode::from).collect(),
            }
         })
         .collect(),
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn preserves_large_entity_ids_and_distinguishes_divs() {
      let mut node = Node {
         id:       u64::MAX,
         name:     Some("example::View"),
         element:  None,
         bounds:   Bounds {
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 10.0,
         },
         children: Vec::new(),
      };
      let value = serde_json::to_value(SnapshotNode::from(node.clone())).unwrap();
      assert_eq!(value["entity_id"], u64::MAX.to_string());
      node.id = 0;
      node.element = Some("button".to_owned());
      assert!(SnapshotNode::from(node).entity_id.is_none());
   }
}
