//! The HUD window's platform layer (Electron: `transparent` + `vibrancy`,
//! `setIgnoreMouseEvents(…, {forward:true})` and the band's opacity fade).
//! Frost is a system material composited below the transparent wgpu surface:
//! NSVisualEffectView on macOS, the DWM transient (acrylic) backdrop on
//! Windows 11. The fade is the window's own alpha, so the frost fades with the
//! band instead of outliving it. While faded the window passes clicks through;
//! the cursor is then read globally to tell when it comes back over the band.
//! Linux compositors offer no portable material: the band stays opaque there.
use iced::window;
use raw_window_handle::RawWindowHandle;

fn raw(window: &dyn window::Window) -> Option<RawWindowHandle> {
    window.window_handle().ok().map(|h| h.as_raw())
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::{
        ClassType, MainThreadMarker, MainThreadOnly, rc::Retained, runtime::NSObjectProtocol,
    };
    use objc2_app_kit::{
        NSAutoresizingMaskOptions, NSEvent, NSView, NSVisualEffectBlendingMode,
        NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindow,
        NSWindowOrderingMode,
    };
    use std::ffi::c_void;

    fn ns_window(view: *mut c_void) -> Option<Retained<NSWindow>> {
        MainThreadMarker::new()?;
        // SAFETY: window::run lends a live AppKit NSView on the main thread.
        // Only the retained window escapes this borrow.
        unsafe { view.cast::<NSView>().as_ref() }?.window()
    }

    pub fn frost(view: *mut c_void) {
        let Some(window) = ns_window(view) else {
            return;
        };
        let Some(content) = window.contentView() else {
            return;
        };
        // SAFETY: the retained content view is attached to this live window
        // and its hierarchy is accessed only on AppKit's main thread.
        let Some(parent) = (unsafe { content.superview() }) else {
            return;
        };
        if parent
            .subviews()
            .iter()
            .any(|child| child.isKindOfClass(NSVisualEffectView::class()))
        {
            return;
        }

        let fx = NSVisualEffectView::initWithFrame(
            NSVisualEffectView::alloc(window.mtm()),
            content.frame(),
        );
        fx.setMaterial(NSVisualEffectMaterial::HUDWindow);
        fx.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        fx.setState(NSVisualEffectState::Active);
        fx.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        fx.setWantsLayer(true);
        if let Some(layer) = fx.layer() {
            layer.setCornerRadius(12.0);
            layer.setMasksToBounds(true);
        }
        // The parent retains its child. Drop our owning reference on return.
        parent.addSubview_positioned_relativeTo(&fx, NSWindowOrderingMode::Below, Some(&content));
        window.setOpaque(false);
        window.setHasShadow(false);
    }

    pub fn alpha(view: *mut c_void, value: f64) {
        if let Some(window) = ns_window(view) {
            window.setAlphaValue(value);
        }
    }

    pub fn cursor_inside(view: *mut c_void) -> Option<bool> {
        let window = ns_window(view)?;
        if window.isKeyWindow() {
            return Some(true);
        }
        let frame = window.frame();
        let at = NSEvent::mouseLocation();
        Some(
            at.x >= frame.origin.x
                && at.x <= frame.origin.x + frame.size.width
                && at.y >= frame.origin.y
                && at.y <= frame.origin.y + frame.size.height,
        )
    }
}

#[cfg(target_os = "windows")]
mod win {
    use windows_sys::Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Dwm::DwmSetWindowAttribute,
        UI::WindowsAndMessaging::*,
    };
    pub fn frost(hwnd: isize) {
        let hwnd = hwnd as HWND;
        let backdrop: i32 = 3; // DWMSBT_TRANSIENTWINDOW (acrylic)
        let corner: i32 = 2; // DWMWCP_ROUND
        // SAFETY: hwnd belongs to the live HUD. Both attribute buffers are
        // i32 values valid for the duration of the synchronous DWM calls.
        unsafe {
            DwmSetWindowAttribute(hwnd, 38, &backdrop as *const _ as _, 4); // DWMWA_SYSTEMBACKDROP_TYPE
            DwmSetWindowAttribute(hwnd, 33, &corner as *const _ as _, 4); // DWMWA_WINDOW_CORNER_PREFERENCE
        }
    }
    pub fn alpha(hwnd: isize, value: f64) {
        let hwnd = hwnd as HWND;
        // SAFETY: the callback runs on the owning thread with a live HWND.
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            if style & WS_EX_LAYERED as isize == 0 {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED as isize);
            }
            SetLayeredWindowAttributes(hwnd, 0, (value.clamp(0.0, 1.0) * 255.0) as u8, LWA_ALPHA);
        }
    }
    pub fn cursor_inside(hwnd: isize) -> Option<bool> {
        // SAFETY: comparing the returned opaque handle never dereferences it.
        if unsafe { GetForegroundWindow() } == hwnd as HWND {
            return Some(true);
        }
        let mut at = POINT { x: 0, y: 0 };
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: both output buffers are writable and hwnd is live in window::run.
        unsafe {
            (GetCursorPos(&mut at) != 0 && GetWindowRect(hwnd as HWND, &mut rect) != 0).then(|| {
                at.x >= rect.left && at.x < rect.right && at.y >= rect.top && at.y < rect.bottom
            })
        }
    }
}

/// Engage the platform material behind the band (once per window).
pub(super) fn frost(window: &dyn window::Window) {
    match raw(window) {
        #[cfg(target_os = "macos")]
        Some(RawWindowHandle::AppKit(h)) => mac::frost(h.ns_view.as_ptr()),
        #[cfg(target_os = "windows")]
        Some(RawWindowHandle::Win32(h)) => win::frost(h.hwnd.get()),
        _ => {}
    }
}
/// Set the whole window's opacity (band and frost together).
pub(super) fn alpha(window: &dyn window::Window, value: f32) {
    match raw(window) {
        #[cfg(target_os = "macos")]
        Some(RawWindowHandle::AppKit(h)) => mac::alpha(h.ns_view.as_ptr(), value as f64),
        #[cfg(target_os = "windows")]
        Some(RawWindowHandle::Win32(h)) => win::alpha(h.hwnd.get(), value as f64),
        _ => {
            let _ = value;
        }
    }
}
/// Whether the user is at the band: it holds keyboard focus (the caret is in its composer),
/// or the cursor is over it, read globally so it works while clicks pass through.
pub(super) fn cursor_inside(window: &dyn window::Window) -> Option<bool> {
    match raw(window) {
        #[cfg(target_os = "macos")]
        Some(RawWindowHandle::AppKit(h)) => mac::cursor_inside(h.ns_view.as_ptr()),
        #[cfg(target_os = "windows")]
        Some(RawWindowHandle::Win32(h)) => win::cursor_inside(h.hwnd.get()),
        _ => None,
    }
}
/// Whether this platform can fade and pass clicks through (Linux keeps a solid band).
pub(super) const FADES: bool = cfg!(any(target_os = "macos", target_os = "windows"));

/// ui-test: post a real click at (x, y) (top-left window points) and then `text` as key presses
/// into the window through NSApplication's event queue, exactly as the window server would.
#[cfg(all(feature = "ui-test", target_os = "macos"))]
pub(super) fn synthesize(window: &dyn window::Window, x: f64, y: f64, text: &str) {
    use objc2::{msg_send, runtime::{AnyClass, AnyObject}};
    #[repr(C)] #[derive(Clone, Copy)] struct P { x: f64, y: f64 }
    unsafe impl objc2::Encode for P { const ENCODING: objc2::Encoding = objc2::Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]); }
    let Some(RawWindowHandle::AppKit(h)) = raw(window) else { return };
    unsafe {
        let view = h.ns_view.as_ptr() as *mut AnyObject;
        let win: *mut AnyObject = msg_send![view, window];
        let Some(win) = win.as_ref() else { return };
        let number: isize = msg_send![win, windowNumber];
        let content: *mut AnyObject = msg_send![win, contentView];
        #[repr(C)] #[derive(Clone, Copy)] struct S { w: f64, h: f64 }
        #[repr(C)] #[derive(Clone, Copy)] struct R { o: P, s: S }
        unsafe impl objc2::Encode for S { const ENCODING: objc2::Encoding = objc2::Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]); }
        unsafe impl objc2::Encode for R { const ENCODING: objc2::Encoding = objc2::Encoding::Struct("CGRect", &[P::ENCODING, S::ENCODING]); }
        let frame: R = msg_send![content, frame];
        let at = P { x, y: frame.s.h - y };
        let event = AnyClass::get(c"NSEvent").unwrap();
        let app_class = AnyClass::get(c"NSApplication").unwrap();
        let app: *mut AnyObject = msg_send![app_class, sharedApplication];
        let null: *mut AnyObject = std::ptr::null_mut();
        for kind in [1usize, 2usize] { // leftMouseDown, leftMouseUp
            let e: *mut AnyObject = msg_send![event, mouseEventWithType: kind, location: at, modifierFlags: 0usize, timestamp: 0.0f64, windowNumber: number, context: null, eventNumber: 0isize, clickCount: 1isize, pressure: 1.0f32];
            let _: () = msg_send![app, postEvent: e, atStart: false];
        }
        let ns_string = AnyClass::get(c"NSString").unwrap();
        for ch in text.chars() {
            let s = std::ffi::CString::new(ch.to_string()).unwrap();
            let chars: *mut AnyObject = msg_send![ns_string, stringWithUTF8String: s.as_ptr()];
            for kind in [10usize, 11usize] { // keyDown, keyUp
                let e: *mut AnyObject = msg_send![event, keyEventWithType: kind, location: at, modifierFlags: 0usize, timestamp: 0.0f64, windowNumber: number, context: null, characters: chars, charactersIgnoringModifiers: chars, isARepeat: false, keyCode: 4u16];
                let _: () = msg_send![app, postEvent: e, atStart: false];
            }
        }
    }
}
