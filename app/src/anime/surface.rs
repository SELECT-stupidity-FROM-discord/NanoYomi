//! Where the built-in player's video goes: an OpenGL view over the window that mpv draws into.
//! The view lets clicks fall through, so Nano's own screen gets the mouse and passes it on to mpv's controls.

use gpui::Window;

pub use imp::Surface;

// Apple deprecated OpenGL, but it still works and it's what libmpv's renderer draws with here.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
mod imp {
    use super::Window;
    use crate::anime::mpv::ProcFn;
    use objc2::rc::Retained;
    use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{NSOpenGLContext, NSOpenGLPixelFormat, NSView, NSWindowOcclusionState};
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::{CStr, c_char, c_void};
    use std::ptr::NonNull;

    define_class!(
        // SAFETY: NSView allows subclassing, and this adds no state.
        #[unsafe(super(NSView))]
        #[thread_kind = MainThreadOnly]
        #[name = "NanoVideoView"]
        struct VideoView;

        impl VideoView {
            // Nothing in this view takes the mouse, so Nano's screen under it does.
            #[unsafe(method(hitTest:))]
            fn hit_test(&self, _point: NSPoint) -> Option<&NSView> {
                None
            }
        }
    );

    pub struct Surface {
        view: Retained<VideoView>,
        gl: Retained<NSOpenGLContext>,
        mtm: MainThreadMarker,
    }

    impl Surface {
        pub fn new(window: &Window) -> Result<Surface, String> {
            let mtm = MainThreadMarker::new().ok_or("the video view has to be made on the main thread")?;
            let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
            let RawWindowHandle::AppKit(h) = handle.as_raw() else { return Err("this window has no AppKit view".into()) };
            // SAFETY: the window's content view stays alive while the window does.
            let parent: Retained<NSView> = unsafe { Retained::retain(h.ns_view.as_ptr().cast()) }.ok_or("the window has no content view")?;
            let view: Retained<VideoView> = unsafe { msg_send![mtm.alloc::<VideoView>(), initWithFrame: NSRect::ZERO] };
            // Sharp on Retina screens.
            let _: () = unsafe { msg_send![&*view, setWantsBestResolutionOpenGLSurface: true] };
            parent.addSubview(&view);

            // Double buffered, hardware, a core profile (which is what mpv's renderer wants) and 24-bit colour.
            let mut attributes = [5u32, 73, 99, 0x3200, 8, 24, 0];
            let format = unsafe { NSOpenGLPixelFormat::initWithAttributes(mtm.alloc::<NSOpenGLPixelFormat>(), NonNull::new(attributes.as_mut_ptr()).ok_or("no pixel format")?) }.ok_or("this Mac has no usable OpenGL")?;
            let gl = NSOpenGLContext::initWithFormat_shareContext(mtm.alloc::<NSOpenGLContext>(), &format, None).ok_or("OpenGL wouldn't start")?;
            gl.setView(Some(&view), mtm);
            // Never wait for the screen to refresh when swapping: mpv paces the frames itself, and a hidden window would block forever.
            let interval: i32 = 0;
            let _: () = unsafe { msg_send![&*gl, setValues: &interval as *const i32, forParameter: 222isize] };
            Ok(Surface { view, gl, mtm })
        }

        /// Logical pixels from the window's top-left corner. True when the size or place changed.
        pub fn set_bounds(&self, x: f32, y: f32, w: f32, h: f32) -> bool {
            // SAFETY: plain AppKit getters on the main thread.
            let Some(parent) = (unsafe { self.view.superview() }) else { return false };
            let top = if parent.isFlipped() { y as f64 } else { parent.frame().size.height - (y + h) as f64 };
            let frame = NSRect::new(NSPoint::new(x as f64, top), NSSize::new(w as f64, h as f64));
            let old = self.view.frame();
            if old.origin.x == frame.origin.x && old.origin.y == frame.origin.y && old.size.width == frame.size.width && old.size.height == frame.size.height {
                return false;
            }
            self.view.setFrame(frame);
            self.gl.update(self.mtm);
            true
        }

        /// The view sits over everything, so it stays hidden until there is a picture and the window's own loading screen shows through.
        pub fn set_hidden(&self, hidden: bool) {
            self.view.setHidden(hidden);
        }

        /// False while the window is minimized or fully covered, when drawing would only stall.
        pub fn visible(&self) -> bool {
            self.view.window().is_some_and(|w| !w.isMiniaturized() && w.occlusionState().contains(NSWindowOcclusionState::Visible))
        }

        pub fn make_current(&self) {
            self.gl.makeCurrentContext();
        }

        pub fn flush(&self) {
            self.gl.flushBuffer();
        }

        /// The view's size in real pixels.
        pub fn pixels(&self) -> (i32, i32) {
            let size = self.view.convertSizeToBacking(self.view.bounds().size);
            (size.width as i32, size.height as i32)
        }

        /// Real pixels per logical one, for turning a mouse position into mpv's.
        pub fn scale(&self) -> f32 {
            let (w, _) = self.pixels();
            let logical = self.view.bounds().size.width;
            if logical > 0. { w as f32 / logical as f32 } else { 1. }
        }
    }

    impl Drop for Surface {
        fn drop(&mut self) {
            NSOpenGLContext::clearCurrentContext();
            self.view.removeFromSuperview();
        }
    }

    /// OpenGL's functions come from its framework, which AppKit has already loaded.
    pub const GET_PROC: ProcFn = get_proc;

    unsafe extern "C" fn get_proc(_: *mut c_void, name: *const c_char) -> *mut c_void {
        // SAFETY: `name` is a C string from libmpv, and RTLD_DEFAULT searches what's loaded.
        unsafe { libc::dlsym(libc::RTLD_DEFAULT, CStr::from_ptr(name).as_ptr()) }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::Window;
    use crate::anime::mpv::ProcFn;
    use std::ffi::{c_char, c_void};

    /// Windows and Linux don't have one yet, so the built-in player hands over to an external one there.
    pub struct Surface;

    impl Surface {
        pub fn new(_: &Window) -> Result<Surface, String> {
            Err("The built-in player isn't available on this system yet".into())
        }

        pub fn set_bounds(&self, _: f32, _: f32, _: f32, _: f32) -> bool {
            false
        }

        pub fn set_hidden(&self, _: bool) {}

        pub fn visible(&self) -> bool {
            true
        }

        pub fn make_current(&self) {}

        pub fn flush(&self) {}

        pub fn pixels(&self) -> (i32, i32) {
            (0, 0)
        }

        pub fn scale(&self) -> f32 {
            1.
        }
    }

    pub const GET_PROC: ProcFn = get_proc;

    unsafe extern "C" fn get_proc(_: *mut c_void, _: *const c_char) -> *mut c_void {
        std::ptr::null_mut()
    }
}

pub use imp::GET_PROC;
