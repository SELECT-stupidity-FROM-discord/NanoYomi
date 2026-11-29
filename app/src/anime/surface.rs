//! The native view mpv draws the video into. It sits over the window, so Nano keeps it exactly under a GPUI placeholder.

use gpui::Window;

pub use imp::Surface;

#[cfg(target_os = "macos")]
mod imp {
    use super::Window;
    use objc2::{MainThreadMarker, MainThreadOnly};
    use objc2::rc::Retained;
    use objc2_app_kit::NSView;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    pub struct Surface {
        view: Retained<NSView>,
    }

    impl Surface {
        pub fn new(window: &Window) -> Result<Surface, String> {
            let mtm = MainThreadMarker::new().ok_or("the video view has to be made on the main thread")?;
            let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
            let RawWindowHandle::AppKit(h) = handle.as_raw() else { return Err("this window has no AppKit view".into()) };
            // SAFETY: the window's content view stays alive while the window does.
            let parent: Retained<NSView> = unsafe { Retained::retain(h.ns_view.as_ptr().cast()) }.ok_or("the window has no content view")?;
            let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
            parent.addSubview(&view);
            Ok(Surface { view })
        }

        /// What mpv's `wid` wants: the view's address.
        pub fn wid(&self) -> i64 {
            Retained::as_ptr(&self.view) as i64
        }

        /// Logical pixels from the window's top-left corner.
        pub fn set_bounds(&self, x: f32, y: f32, w: f32, h: f32) {
            // SAFETY: plain AppKit getters on the main thread.
            let Some(parent) = (unsafe { self.view.superview() }) else { return };
            let top = if parent.isFlipped() { y as f64 } else { parent.frame().size.height - (y + h) as f64 };
            self.view.setFrame(NSRect::new(NSPoint::new(x as f64, top), NSSize::new(w as f64, h as f64)));
        }
    }

    impl Drop for Surface {
        fn drop(&mut self) {
            self.view.removeFromSuperview();
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::Window;

    /// Windows and Linux don't have one yet, so the built-in player hands over to an external one there.
    pub struct Surface;

    impl Surface {
        pub fn new(_: &Window) -> Result<Surface, String> {
            Err("The built-in player isn't available on this system yet".into())
        }

        pub fn wid(&self) -> i64 {
            0
        }

        pub fn set_bounds(&self, _: f32, _: f32, _: f32, _: f32) {}
    }
}
