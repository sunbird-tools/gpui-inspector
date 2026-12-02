//! The inspector page and its JSON on 127.0.0.1:4249, until `POST /quit`.

use std::{
   io::{
      BufRead as _,
      BufReader,
      Write as _,
   },
   net::{
      TcpListener,
      TcpStream,
   },
   time::{
      Duration,
      Instant,
   },
};

use serde::Serialize;

use crate::{
   recorder,
   tree::{
      self,
      Node,
   },
   win,
};

/// 4242 is Sunbird's debug shell and 4243 is often taken.
pub const ADDR: &str = "127.0.0.1:4249";
const PAGE: &str = include_str!("page.html");

/// The views under the mouse, outermost first, in the window it is over: the
/// one whose outermost view fills the client area.
pub fn under_cursor() -> Option<(win::Cursor, Vec<Node>)> {
   let cursor = win::cursor()?;
   let fills = |node: &Node| {
      (node.bounds.w - cursor.width).abs() < 2.0 && (node.bounds.h - cursor.height).abs() < 2.0
   };
   let chain = recorder(|rec| {
      rec.frames(Instant::now())
         .into_iter()
         .find(|roots| roots.iter().any(fills))
         .map(|roots| {
            tree::chain(roots, cursor.x, cursor.y)
               .into_iter()
               .map(|node| Node {
                  children: Vec::new(),
                  ..node.clone()
               })
               .collect()
         })
   })?;
   Some((cursor, chain))
}

/// Each window's view tree.
fn frames() -> Vec<Vec<Node>> {
   recorder(|rec| rec.frames(Instant::now()).into_iter().map(<[Node]>::to_vec).collect())
}

fn reply(stream: &mut TcpStream, status: &str, kind: &str, body: &[u8]) {
   let head = format!(
      "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: \
       no-store\r\nConnection: close\r\n\r\n",
      body.len()
   );
   let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(body));
}

fn json(stream: &mut TcpStream, value: &impl Serialize) {
   let body = serde_json::to_vec(value).unwrap_or_default();
   reply(stream, "200 OK", "application/json", &body);
}

fn accessibility(stream: &mut TcpStream, enabled: Option<bool>) {
   match crate::native::accessibility(enabled) {
      Ok(status) => json(stream, &status),
      Err(error) => {
         #[derive(Serialize)]
         struct Error { error: String }
         let body = serde_json::to_vec(&Error { error }).unwrap_or_default();
         reply(stream, "409 Conflict", "application/json", &body);
      },
   }
}

/// Answers one request, and returns whether it asked to quit.
fn handle(mut stream: TcpStream) -> bool {
   let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
   let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
   let mut lines = BufReader::new(&stream).lines();
   let Some(Ok(request)) = lines.next() else {
      return false;
   };
   // Only pages served from this address may read it, which keeps other sites
   // out through DNS rebinding.
   let headers: Vec<_> = lines.map_while(Result::ok).take_while(|line| !line.is_empty()).collect();
   let hosts: Vec<_> = headers.iter().filter_map(|line| line.split_once(':'))
      .filter(|(name, _)| name.eq_ignore_ascii_case("host")).map(|(_, v)| v.trim()).collect();
   let origin_ok = headers.iter().filter_map(|line| line.split_once(':'))
      .filter(|(name, _)| name.eq_ignore_ascii_case("origin"))
      .all(|(_, value)| value.trim() == format!("http://{ADDR}"));
   if hosts != [ADDR] || !origin_ok {
      reply(&mut stream, "403 Forbidden", "text/plain", b"wrong host");
      return false;
   }
   let mut parts = request.split(' ');
   match (parts.next(), parts.next()) {
      (Some("GET"), Some("/")) => reply(&mut stream, "200 OK", "text/html", PAGE.as_bytes()),
      (Some("GET"), Some("/hover")) => json(&mut stream, &crate::overlay::latest()),
      (Some("GET"), Some("/frames")) => json(&mut stream, &frames()),
      (Some("GET"), Some("/api/v1/snapshot")) => json(&mut stream, &crate::api::snapshot()),
      (Some("GET"), Some("/api/v1/accessibility")) => accessibility(&mut stream, None),
      (Some("POST"), Some("/api/v1/accessibility/enable")) => accessibility(&mut stream, Some(true)),
      (Some("POST"), Some("/api/v1/accessibility/disable")) => accessibility(&mut stream, Some(false)),
      (Some("POST"), Some("/rescan")) => {
         crate::rescan();
         reply(&mut stream, "200 OK", "text/plain", b"rescanning");
      },
      (Some("POST"), Some("/freeze")) => {
         let frozen = crate::overlay::toggle_freeze();
         reply(&mut stream, "200 OK", "text/plain", if frozen { b"frozen" } else { b"live" });
      },
      (Some("POST"), Some(path)) if path.starts_with("/select?index=") => {
         match path["/select?index=".len()..].parse() {
            Ok(index) => {
               crate::overlay::select(index);
               reply(&mut stream, "200 OK", "text/plain", b"selected");
            },
            Err(_) => reply(&mut stream, "400 Bad Request", "text/plain", b"bad index"),
         }
      },
      (Some("POST"), Some("/outline")) => {
         let on = crate::overlay::toggle();
         reply(&mut stream, "200 OK", "text/plain", if on { b"on" } else { b"off" });
      },
      (Some("POST"), Some("/quit")) => {
         reply(&mut stream, "200 OK", "text/plain", b"unloading");
         return true;
      },
      _ => reply(&mut stream, "404 Not Found", "text/plain", b"not found"),
   }
   false
}

pub fn run(listener: &TcpListener) {
   win::log(&format!("serving http://{ADDR}/"));
   for stream in listener.incoming().flatten() {
      if handle(stream) {
         return;
      }
   }
}
