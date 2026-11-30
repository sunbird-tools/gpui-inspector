//! `inject` loads `gpui_inspector.dll` (beside this exe) into the running
//! Desktop Phoenix; `inject --eject` asks it to unhook and unload.
//!
//! Loading into the running process, rather than starting Discord with it,
//! leaves the owner's session and Sunbird as they are.

use std::{
   ffi::c_void,
   io::{
      Read as _,
      Write as _,
   },
   net::TcpStream,
   os::windows::ffi::OsStrExt as _,
   path::Path,
};

use misstep::{
   Result,
   bail,
};

#[repr(C)]
struct ProcessEntry {
   size:      u32,
   usage:     u32,
   pid:       u32,
   heap:      usize,
   module:    u32,
   threads:   u32,
   parent:    u32,
   priority:  i32,
   flags:     u32,
   exe:       [u16; 260],
}

#[link(name = "kernel32")]
unsafe extern "system" {
   fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
   fn Process32FirstW(snapshot: *mut c_void, entry: *mut ProcessEntry) -> i32;
   fn Process32NextW(snapshot: *mut c_void, entry: *mut ProcessEntry) -> i32;
   fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
   fn QueryFullProcessImageNameW(process: *mut c_void, flags: u32, buf: *mut u16, len: *mut u32)
   -> i32;
   fn CloseHandle(handle: *mut c_void) -> i32;
   fn VirtualAllocEx(
      process: *mut c_void,
      addr: *mut c_void,
      size: usize,
      kind: u32,
      protect: u32,
   ) -> *mut c_void;
   fn WriteProcessMemory(
      process: *mut c_void,
      addr: *mut c_void,
      buf: *const c_void,
      len: usize,
      written: *mut usize,
   ) -> i32;
   fn GetModuleHandleW(name: *const u16) -> *mut c_void;
   fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
   fn CreateRemoteThread(
      process: *mut c_void,
      attrs: *mut c_void,
      stack: usize,
      start: *mut c_void,
      param: *mut c_void,
      flags: u32,
      id: *mut u32,
   ) -> *mut c_void;
   fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
   fn GetExitCodeThread(thread: *mut c_void, code: *mut u32) -> i32;
}

fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
   text.as_ref().encode_wide().chain([0]).collect()
}

/// Every `Discord.exe` under a `DiscordPhoenix` folder; the Electron client
/// shares the file name.
fn phoenix_pids() -> Vec<u32> {
   const TH32CS_SNAPPROCESS: u32 = 2;
   const QUERY_LIMITED: u32 = 0x1000;
   let mut pids = Vec::new();
   // SAFETY: Toolhelp walks a snapshot owned here; `entry.size` is set as the
   // API requires, and every handle opened is closed.
   unsafe {
      let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
      let mut entry: ProcessEntry = std::mem::zeroed();
      entry.size = u32::try_from(size_of::<ProcessEntry>()).unwrap_or(0);
      let mut more = Process32FirstW(snapshot, &raw mut entry) != 0;
      while more {
         let exe = String::from_utf16_lossy(&entry.exe);
         if exe.trim_end_matches('\0').eq_ignore_ascii_case("Discord.exe") {
            let process = OpenProcess(QUERY_LIMITED, 0, entry.pid);
            let mut buf = [0u16; 1024];
            let mut len = 1024;
            if !process.is_null()
               && QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &raw mut len) != 0
               && String::from_utf16_lossy(&buf[..len as usize]).contains("\\DiscordPhoenix\\")
            {
               pids.push(entry.pid);
            }
            if !process.is_null() {
               CloseHandle(process);
            }
         }
         more = Process32NextW(snapshot, &raw mut entry) != 0;
      }
      CloseHandle(snapshot);
   }
   pids
}

fn inject(pid: u32, dll: &Path) -> Result<()> {
   const ALL_ACCESS: u32 = 0x001F_FFFF;
   const COMMIT_RESERVE: u32 = 0x3000;
   const READWRITE: u32 = 4;
   let path = wide(dll);
   let bytes = path.len() * 2;
   // SAFETY: the remote buffer is `bytes` long and holds the path when the
   // remote thread starts; LoadLibraryW has the thread-start signature and
   // kernel32 sits at the same address in every process of this session.
   unsafe {
      let process = OpenProcess(ALL_ACCESS, 0, pid);
      if process.is_null() {
         bail!("opening process {pid} failed");
      }
      let remote = VirtualAllocEx(process, std::ptr::null_mut(), bytes, COMMIT_RESERVE, READWRITE);
      let mut written = 0;
      if remote.is_null()
         || WriteProcessMemory(process, remote, path.as_ptr().cast(), bytes, &raw mut written) == 0
      {
         CloseHandle(process);
         bail!("writing the DLL path into {pid} failed");
      }
      let load = GetProcAddress(GetModuleHandleW(wide("kernel32").as_ptr()), c"LoadLibraryW".as_ptr().cast());
      let thread = CreateRemoteThread(process, std::ptr::null_mut(), 0, load, remote, 0, std::ptr::null_mut());
      if thread.is_null() {
         CloseHandle(process);
         bail!("starting LoadLibraryW in {pid} failed");
      }
      WaitForSingleObject(thread, 10_000);
      let mut module = 0;
      GetExitCodeThread(thread, &raw mut module);
      CloseHandle(thread);
      CloseHandle(process);
      if module == 0 {
         bail!("LoadLibraryW returned null in {pid}; see %TEMP%\\gpui-inspector.log");
      }
   }
   Ok(())
}

fn eject() -> Result<()> {
   let mut stream = TcpStream::connect("127.0.0.1:4249")?;
   stream.write_all(b"POST /quit HTTP/1.1\r\nHost: 127.0.0.1:4249\r\nContent-Length: 0\r\n\r\n")?;
   let mut reply = String::new();
   stream.read_to_string(&mut reply)?;
   println!("{}", reply.lines().last().unwrap_or_default());
   Ok(())
}

fn main() -> Result<()> {
   misstep::install_panic_hook();
   if std::env::args().any(|arg| arg == "--eject") {
      return eject();
   }
   let dll = std::env::current_exe()?.with_file_name("gpui_inspector.dll");
   if !dll.exists() {
      bail!("{} is missing", dll.display());
   }
   let pids = phoenix_pids();
   let [pid] = pids[..] else {
      bail!("expected one running Desktop Phoenix, found {pids:?}");
   };
   inject(pid, &dll)?;
   println!("loaded into {pid}; open http://127.0.0.1:4249/");
   Ok(())
}
