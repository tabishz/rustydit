//! macOS Finder-open support: files/folders opened via Finder,
//! Dock, or `open -a Rustydit <path>` arrive as the
//! `application:openFiles:` delegate message — winit does not
//! forward these (it handles drag-and-drop only), so without this
//! the paths would be silently dropped. We add the method to
//! winit's NSApplication delegate class at runtime and forward
//! the paths through the same `AppUserEvent::OpenPaths` channel
//! as IPC-forwarded CLI invocations.
//!
//! Minimal hand-rolled ObjC FFI (libobjc msgSend family); the
//! editor is macOS-only for this path. Registration is
//! idempotent and best-effort: any failure leaves the app running
//! without Finder-open handling rather than crashing.

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use winit::event_loop::EventLoopProxy;

use crate::app::AppUserEvent;

type Id = *mut c_void;
type Sel = Id;

static OPEN_PROXY: OnceLock<Mutex<Option<EventLoopProxy<AppUserEvent>>>> = OnceLock::new();

fn proxy_slot() -> &'static Mutex<Option<EventLoopProxy<AppUserEvent>>> {
    OPEN_PROXY.get_or_init(|| Mutex::new(None))
}

/// Appends a line to `$RUSTEDIT_OPEN_LOG` when set; Finder-open
/// plumbing is otherwise silent, which makes warm-instance
/// failures hard to diagnose.
fn debug_log(msg: &str) {
    use std::io::Write;
    if let Ok(path) = std::env::var("RUSTEDIT_OPEN_LOG")
        && let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let _ = writeln!(f, "{msg}");
    }
}

static INITIAL_PATHS: OnceLock<Vec<PathBuf>> = OnceLock::new();

/// Canonical (or absolutized) form used only for comparing
/// Finder-open paths against this process's startup paths.
fn absolutize(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    })
}

/// Records the paths this process was started with (argv). AppKit
/// synthesizes an `openFiles:` event from file arguments in argv
/// during launch — including the folder argument a spawned child
/// window inherits — so forwarding those verbatim would make each
/// folder child spawn another child forever. The IMP drops any
/// path already in this set; such files are already open (or the
/// folder already the workspace) via the normal startup path.
pub fn register_initial_paths(paths: &[PathBuf]) {
    let _ = INITIAL_PATHS.set(paths.iter().map(|p| absolutize(p)).collect());
    debug_log(&format!("register_initial_paths: {paths:?}"));
}

/// Stores the event-loop proxy Finder-open paths are forwarded
/// through. Called from `run_editor` before the loop starts.
pub fn register_open_proxy(proxy: EventLoopProxy<AppUserEvent>) {
    if let Ok(mut slot) = proxy_slot().lock() {
        *slot = Some(proxy);
    }
    debug_log("register_open_proxy done");
}

#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn object_getClass(obj: Id) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn class_addMethod(cls: Id, sel: Sel, imp: usize, types: *const c_char) -> bool;
    fn class_getInstanceMethod(cls: Id, sel: Sel) -> Id;
    fn class_getName(cls: Id) -> *const c_char;
    fn objc_msgSend();
}

type MsgSendId = unsafe extern "C" fn(Id, Sel) -> Id;
type MsgSendUsize = unsafe extern "C" fn(Id, Sel) -> usize;
type MsgSendIdIdx = unsafe extern "C" fn(Id, Sel, usize) -> Id;
type MsgSendCStr = unsafe extern "C" fn(Id, Sel) -> *const c_char;

unsafe fn msg_send_id(obj: Id, sel_name: &CStr) -> Id {
    let f: MsgSendId = unsafe { std::mem::transmute(objc_msgSend as *const () as usize) };
    unsafe { f(obj, sel_registerName(sel_name.as_ptr())) }
}

unsafe fn msg_send_usize(obj: Id, sel_name: &CStr) -> usize {
    let f: MsgSendUsize = unsafe { std::mem::transmute(objc_msgSend as *const () as usize) };
    unsafe { f(obj, sel_registerName(sel_name.as_ptr())) }
}

unsafe fn msg_send_id_idx(obj: Id, sel_name: &CStr, idx: usize) -> Id {
    let f: MsgSendIdIdx = unsafe { std::mem::transmute(objc_msgSend as *const () as usize) };
    unsafe { f(obj, sel_registerName(sel_name.as_ptr()), idx) }
}

unsafe fn msg_send_cstr(obj: Id, sel_name: &CStr) -> *const c_char {
    let f: MsgSendCStr = unsafe { std::mem::transmute(objc_msgSend as *const () as usize) };
    unsafe { f(obj, sel_registerName(sel_name.as_ptr())) }
}

type MsgSendBoolSel = unsafe extern "C" fn(Id, Sel, Sel) -> bool;

unsafe fn class_name(obj: Id) -> String {
    if obj.is_null() {
        return "<null>".to_string();
    }
    let cls = unsafe { object_getClass(obj) };
    if cls.is_null() {
        return "<no-class>".to_string();
    }
    let name = unsafe { class_getName(cls) };
    if name.is_null() {
        return "<unnamed>".to_string();
    }
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

unsafe fn responds_to(obj: Id, sel_name: &CStr) -> bool {
    if obj.is_null() {
        return false;
    }
    let f: MsgSendBoolSel = unsafe { std::mem::transmute(objc_msgSend as *const () as usize) };
    unsafe {
        f(
            obj,
            sel_registerName(c"respondsToSelector:".as_ptr()),
            sel_registerName(sel_name.as_ptr()),
        )
    }
}

/// `application:openFiles:` implementation (IMP signature:
/// self, cmd, application, filenames — four args): extracts the paths
/// and forwards them as an open request. Elements may be NSURL
/// (modern AppKit: use `path`) or NSString (legacy: `UTF8String`)
/// — probing with `respondsToSelector:` avoids sending an
/// unrecognized selector, which would abort the process.
extern "C" fn application_open_files(_this: Id, _cmd: Id, _app: Id, filenames: Id) {
    debug_log(&format!(
        "application_open_files fired, filenames null={} class={} responds(count)={} responds(objectAtIndex:)={} responds(description)={}",
        filenames.is_null(),
        unsafe { class_name(filenames) },
        !filenames.is_null() && unsafe { responds_to(filenames, c"count") },
        !filenames.is_null() && unsafe { responds_to(filenames, c"objectAtIndex:") },
        !filenames.is_null() && unsafe { responds_to(filenames, c"description") },
    ));
    if filenames.is_null() || !unsafe { responds_to(filenames, c"count") } {
        debug_log("application_open_files: no count responder, returning");
        return;
    }
    let count = unsafe { msg_send_usize(filenames, c"count") };
    let mut paths = Vec::new();
    for i in 0..count {
        let entry = unsafe { msg_send_id_idx(filenames, c"objectAtIndex:", i) };
        if entry.is_null() {
            continue;
        }
        let selector = if unsafe { responds_to(entry, c"path") } {
            c"path"
        } else if unsafe { responds_to(entry, c"UTF8String") } {
            c"UTF8String"
        } else {
            continue;
        };
        let cstr = unsafe { msg_send_cstr(entry, selector) };
        if cstr.is_null() {
            continue;
        }
        let text = unsafe { CStr::from_ptr(cstr) }.to_string_lossy();
        if !text.is_empty() {
            paths.push(PathBuf::from(text.into_owned()));
        }
    }
    if paths.is_empty() {
        debug_log("application_open_files: extracted no paths, returning");
        return;
    }
    // Drop paths this process already started with (argv-synthesized
    // launch events; see `register_initial_paths`).
    if let Some(initial) = INITIAL_PATHS.get() {
        let before = paths.len();
        paths.retain(|p| !initial.iter().any(|q| q == &absolutize(p)));
        if paths.len() != before {
            debug_log(&format!(
                "application_open_files: dropped argv-synthesized dup(s), {before} -> {}",
                paths.len()
            ));
        }
        if paths.is_empty() {
            return;
        }
    }
    debug_log(&format!("application_open_files: forwarding {paths:?}"));
    if let Ok(slot) = proxy_slot().lock()
        && let Some(proxy) = slot.as_ref()
    {
        match proxy.send_event(AppUserEvent::OpenPaths(paths)) {
            Ok(()) => debug_log("application_open_files: send_event Ok"),
            Err(e) => debug_log(&format!("application_open_files: send_event Err: {e}")),
        }
    } else {
        debug_log("application_open_files: proxy slot empty");
    }
}

/// Adds `application:openFiles:` to winit's application delegate
/// class (once). Safe to call repeatedly and before the delegate
/// exists (a later call from `resumed` retries).
pub fn install_open_files_handler() {
    unsafe {
        let app_class = objc_getClass(c"NSApplication".as_ptr());
        if app_class.is_null() {
            return;
        }
        let app = msg_send_id(app_class, c"sharedApplication");
        if app.is_null() {
            return;
        }
        let delegate = msg_send_id(app, c"delegate");
        if delegate.is_null() {
            debug_log("install: delegate null");
            return;
        }
        let delegate_cls = object_getClass(delegate);
        if delegate_cls.is_null() {
            debug_log("install: delegate class null");
            return;
        }
        let sel = sel_registerName(c"application:openFiles:".as_ptr());
        if !class_getInstanceMethod(delegate_cls, sel).is_null() {
            debug_log("install: application:openFiles: already present, skipping");
            return; // already installed (or winit gained one)
        }
        let imp = application_open_files as *const () as usize;
        let added = class_addMethod(delegate_cls, sel, imp, c"v@:@".as_ptr());
        debug_log(&format!("install: class_addMethod -> {added}"));
    }
}
