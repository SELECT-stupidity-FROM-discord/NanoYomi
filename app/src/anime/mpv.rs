//! libmpv, loaded when first needed so Nano builds and starts without it.
//! Only the few calls the built-in player uses are bound.

use libloading::Library;
use std::ffi::{CStr, CString, c_char, c_double, c_int, c_void};
use std::path::PathBuf;
use std::sync::OnceLock;

const FORMAT_STRING: c_int = 1;
const FORMAT_FLAG: c_int = 3;
const FORMAT_DOUBLE: c_int = 5;
const EVENT_SHUTDOWN: c_int = 1;
const EVENT_END_FILE: c_int = 7;
const EVENT_FILE_LOADED: c_int = 8;
const EVENT_PROPERTY_CHANGE: c_int = 22;

#[repr(C)]
struct RawEvent {
    id: c_int,
    error: c_int,
    userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct RawProperty {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct RawEndFile {
    reason: c_int,
    error: c_int,
}

type Handle = *mut c_void;

struct Lib {
    _lib: Library,
    create: unsafe extern "C" fn() -> Handle,
    initialize: unsafe extern "C" fn(Handle) -> c_int,
    set_option_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    set_property_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    get_property_string: unsafe extern "C" fn(Handle, *const c_char) -> *mut c_char,
    free: unsafe extern "C" fn(*mut c_void),
    command: unsafe extern "C" fn(Handle, *mut *const c_char) -> c_int,
    observe_property: unsafe extern "C" fn(Handle, u64, *const c_char, c_int) -> c_int,
    wait_event: unsafe extern "C" fn(Handle, c_double) -> *mut RawEvent,
    wakeup: unsafe extern "C" fn(Handle),
    terminate_destroy: unsafe extern "C" fn(Handle),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
}

/// Where a libmpv might be: an override, next to the app, then the usual install places.
fn candidates() -> Vec<PathBuf> {
    let names: &[&str] = if cfg!(target_os = "macos") {
        &["libmpv.2.dylib", "libmpv.dylib"]
    } else if cfg!(windows) {
        &["libmpv-2.dll", "mpv-2.dll", "libmpv.dll"]
    } else {
        &["libmpv.so.2", "libmpv.so.1", "libmpv.so"]
    };
    let mut dirs: Vec<PathBuf> = vec![];
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from)) {
        dirs.push(dir.join("mpv"));
        dirs.push(dir.join("../Frameworks"));
        dirs.push(dir);
    }
    for d in ["/opt/homebrew/lib", "/usr/local/lib"] {
        dirs.push(d.into());
    }
    let mut out: Vec<PathBuf> = std::env::var_os("NANO_LIBMPV").map(PathBuf::from).into_iter().collect();
    out.extend(dirs.iter().flat_map(|d| names.iter().map(move |n| d.join(n))));
    // The system's own search path, last.
    out.extend(names.iter().map(PathBuf::from));
    out
}

fn load() -> Result<Lib, String> {
    let lib = candidates()
        .into_iter()
        // SAFETY: loading libmpv runs its initialisers, which is what we want.
        .find_map(|p| unsafe { Library::new(&p).ok() })
        .ok_or("libmpv wasn't found. Install mpv, or put its library next to Nano.")?;
    // SAFETY: the signatures are libmpv's client API.
    unsafe {
        macro_rules! sym {
            ($n:literal) => {
                *lib.get($n).map_err(|e| format!("libmpv is missing {}: {e}", String::from_utf8_lossy($n)))?
            };
        }
        Ok(Lib {
            create: sym!(b"mpv_create\0"),
            initialize: sym!(b"mpv_initialize\0"),
            set_option_string: sym!(b"mpv_set_option_string\0"),
            set_property_string: sym!(b"mpv_set_property_string\0"),
            get_property_string: sym!(b"mpv_get_property_string\0"),
            free: sym!(b"mpv_free\0"),
            command: sym!(b"mpv_command\0"),
            observe_property: sym!(b"mpv_observe_property\0"),
            wait_event: sym!(b"mpv_wait_event\0"),
            wakeup: sym!(b"mpv_wakeup\0"),
            terminate_destroy: sym!(b"mpv_terminate_destroy\0"),
            error_string: sym!(b"mpv_error_string\0"),
            _lib: lib,
        })
    }
}

fn lib() -> Result<&'static Lib, String> {
    static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();
    LIB.get_or_init(load).as_ref().map_err(Clone::clone)
}

/// False when there's no libmpv, and the built-in player falls back to an external one.
pub fn available() -> bool {
    lib().is_ok()
}

pub fn unavailable_reason() -> Option<String> {
    lib().err()
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Double(f64),
    Flag(bool),
    Text(String),
    /// The property has no value right now.
    Unset,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Nothing,
    Shutdown,
    FileLoaded,
    /// `error` is true when playback failed instead of ending.
    EndFile { error: bool, eof: bool },
    Property { name: String, value: Value },
    Other,
}

pub struct Mpv {
    lib: &'static Lib,
    ctx: Handle,
}

// SAFETY: libmpv's client API may be called from any thread. Events are read by one thread only.
unsafe impl Send for Mpv {}
unsafe impl Sync for Mpv {}

fn cstr(s: &str) -> Result<CString, String> {
    CString::new(s).map_err(|_| "a value had a NUL byte".to_string())
}

impl Mpv {
    /// Made but not started. Set options, then call `start`.
    pub fn new() -> Result<Mpv, String> {
        let lib = lib()?;
        // mpv refuses to start under a locale that formats numbers with commas, and AppKit may have set one.
        // SAFETY: called before any other thread reads the locale for this.
        unsafe { libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr()) };
        // SAFETY: plain constructor.
        let ctx = unsafe { (lib.create)() };
        if ctx.is_null() {
            return Err("libmpv couldn't start".into());
        }
        Ok(Mpv { lib, ctx })
    }

    fn check(&self, code: c_int) -> Result<(), String> {
        if code >= 0 {
            return Ok(());
        }
        // SAFETY: returns a static string.
        let text = unsafe { CStr::from_ptr((self.lib.error_string)(code)) }.to_string_lossy().into_owned();
        Err(text)
    }

    pub fn option(&self, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (cstr(name)?, cstr(value)?);
        // SAFETY: both strings outlive the call.
        self.check(unsafe { (self.lib.set_option_string)(self.ctx, n.as_ptr(), v.as_ptr()) }).map_err(|e| format!("{name}: {e}"))
    }

    pub fn start(&self) -> Result<(), String> {
        // SAFETY: valid handle.
        self.check(unsafe { (self.lib.initialize)(self.ctx) })
    }

    pub fn set(&self, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (cstr(name)?, cstr(value)?);
        // SAFETY: both strings outlive the call.
        self.check(unsafe { (self.lib.set_property_string)(self.ctx, n.as_ptr(), v.as_ptr()) }).map_err(|e| format!("{name}: {e}"))
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let n = cstr(name).ok()?;
        // SAFETY: the returned string is copied and then freed with mpv_free.
        unsafe {
            let p = (self.lib.get_property_string)(self.ctx, n.as_ptr());
            if p.is_null() {
                return None;
            }
            let text = CStr::from_ptr(p).to_string_lossy().into_owned();
            (self.lib.free)(p.cast());
            Some(text)
        }
    }

    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect::<Result<_, _>>()?;
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        // SAFETY: the array is null-terminated and its strings outlive the call.
        self.check(unsafe { (self.lib.command)(self.ctx, ptrs.as_mut_ptr()) }).map_err(|e| format!("{}: {e}", args.first().unwrap_or(&"")))
    }

    pub fn observe(&self, id: u64, name: &str, kind: Kind) -> Result<(), String> {
        let n = cstr(name)?;
        let format = match kind {
            Kind::Double => FORMAT_DOUBLE,
            Kind::Flag => FORMAT_FLAG,
            Kind::Text => FORMAT_STRING,
        };
        // SAFETY: the name is copied by libmpv.
        self.check(unsafe { (self.lib.observe_property)(self.ctx, id, n.as_ptr(), format) })
    }

    /// Waits for the next event. Call from one thread only.
    pub fn wait(&self, seconds: f64) -> Event {
        // SAFETY: the event lives until the next call, and it's read before then.
        unsafe {
            let ev = &*(self.lib.wait_event)(self.ctx, seconds);
            match ev.id {
                0 => Event::Nothing,
                EVENT_SHUTDOWN => Event::Shutdown,
                EVENT_FILE_LOADED => Event::FileLoaded,
                EVENT_END_FILE if !ev.data.is_null() => {
                    let end = &*(ev.data as *const RawEndFile);
                    // Reasons: 0 ended, 2 stopped, 3 quit, 4 error.
                    Event::EndFile { error: end.reason == 4, eof: end.reason == 0 }
                }
                EVENT_PROPERTY_CHANGE if !ev.data.is_null() => {
                    let p = &*(ev.data as *const RawProperty);
                    let name = CStr::from_ptr(p.name).to_string_lossy().into_owned();
                    let value = if p.data.is_null() {
                        Value::Unset
                    } else {
                        match p.format {
                            FORMAT_DOUBLE => Value::Double(*(p.data as *const f64)),
                            FORMAT_FLAG => Value::Flag(*(p.data as *const c_int) != 0),
                            FORMAT_STRING => Value::Text(CStr::from_ptr(*(p.data as *const *const c_char)).to_string_lossy().into_owned()),
                            _ => Value::Unset,
                        }
                    };
                    Event::Property { name, value }
                }
                _ => Event::Other,
            }
        }
    }

    /// Makes a `wait` that's blocking return early.
    pub fn wake(&self) {
        // SAFETY: valid handle.
        unsafe { (self.lib.wakeup)(self.ctx) }
    }
}

#[derive(Clone, Copy)]
pub enum Kind {
    Double,
    Flag,
    Text,
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // SAFETY: the last owner is dropping, so no thread is inside a call.
        unsafe { (self.lib.terminate_destroy)(self.ctx) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_headless_and_answers() {
        if !available() {
            eprintln!("no libmpv here, skipping");
            return;
        }
        let m = Mpv::new().unwrap();
        for (k, v) in [("vo", "null"), ("ao", "null"), ("idle", "yes")] {
            m.option(k, v).unwrap();
        }
        m.start().unwrap();
        assert!(m.get("mpv-version").unwrap().starts_with("mpv"));
        assert!(m.option("no-such-option", "1").is_err());
        m.observe(1, "pause", Kind::Flag).unwrap();
        m.set("pause", "yes").unwrap();
        let mut seen = false;
        for _ in 0..10 {
            if let Event::Property { name, value } = m.wait(0.5) {
                if name == "pause" && value == Value::Flag(true) {
                    seen = true;
                    break;
                }
            }
        }
        assert!(seen, "never heard the pause change");
    }
}
