use std::cell::{Cell, RefCell};
use std::sync::Arc;

use anyhow::{Context, Result};
use egui::{CursorIcon, PointerButton};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplicationDidBecomeActiveNotification, NSBackingStoreType, NSColor, NSCursor,
    NSCursorFrameResizeDirections, NSCursorFrameResizePosition, NSEvent, NSResponder, NSScreen,
    NSScreenSaverWindowLevel, NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::CGSize;
use objc2_foundation::{
    MainThreadMarker, NSNotificationCenter, NSObject, NSPoint, NSRect, NSRunLoop,
    NSRunLoopCommonModes, NSSize,
};
use objc2_metal::{MTLDevice, MTLPixelFormat};
use objc2_quartz_core::{CADisplayLink, CAMetalLayer};

use crate::capture::MonitorGeometry;
use crate::overlay::{OverlayEvent, OverlayKey};

type EventCallback = Arc<dyn Fn(OverlayEvent) + Send + Sync>;

const KEYCODE_RETURN: u16 = 36;
const KEYCODE_ESCAPE: u16 = 53;
const KEYCODE_KP_ENTER: u16 = 76;

pub(super) struct WindowIvars {
    on_event: EventCallback,
    view: Retained<OverlayView>,
}

define_class!(
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = WindowIvars]
    pub(super) struct OverlayWindow;

    impl OverlayWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            true
        }

        #[unsafe(method(becomeKeyWindow))]
        fn become_key_window(&self) {
            unsafe {
                let _: () = msg_send![super(self), becomeKeyWindow];
            }
            self.ivars().view.apply_cursor_now();
            (self.ivars().on_event)(OverlayEvent::Focused(true));
        }

        #[unsafe(method(resignKeyWindow))]
        fn resign_key_window(&self) {
            unsafe {
                let _: () = msg_send![super(self), resignKeyWindow];
            }
            (self.ivars().on_event)(OverlayEvent::Focused(false));
        }

        #[unsafe(method(performClose:))]
        fn perform_close(&self, _sender: Option<&AnyObject>) {
            (self.ivars().on_event)(OverlayEvent::CloseRequested);
        }

        #[unsafe(method(applicationDidBecomeActive:))]
        fn application_did_become_active(&self, _notification: Option<&AnyObject>) {
            if !self.isKeyWindow() {
                self.makeKeyAndOrderFront(None);
            }
            self.ivars().view.apply_cursor_now();
        }
    }
);

pub(super) struct ViewIvars {
    on_event: EventCallback,
    cursor_icon: Cell<CursorIcon>,
    cursor: RefCell<Retained<NSCursor>>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    display_link: RefCell<Option<Retained<CADisplayLink>>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    pub(super) struct OverlayView;

    impl OverlayView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            unsafe {
                let _: () = msg_send![super(self), updateTrackingAreas];
            }
            if let Some(old) = self.ivars().tracking_area.borrow_mut().take() {
                self.removeTrackingArea(&old);
            }
            let options = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::MouseMoved
                | NSTrackingAreaOptions::CursorUpdate
                | NSTrackingAreaOptions::ActiveInActiveApp
                | NSTrackingAreaOptions::InVisibleRect;
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    self.bounds(),
                    options,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
            *self.ivars().tracking_area.borrow_mut() = Some(area);
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            let cursor = self.ivars().cursor.borrow();
            self.addCursorRect_cursor(self.bounds(), &cursor);
        }

        #[unsafe(method(cursorUpdate:))]
        fn cursor_update(&self, _event: &NSEvent) {
            self.ivars().cursor.borrow().set();
        }

        #[unsafe(method(onDisplayLink:))]
        fn on_display_link(&self, _sender: Option<&CADisplayLink>) {
            if let Some(link) = self.ivars().display_link.borrow().as_ref() {
                link.setPaused(true);
            }
            self.emit(OverlayEvent::RedrawRequested);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.emit(OverlayEvent::PointerLeft);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.emit_motion(event, false);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.emit_motion(event, true);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.emit_button(event, PointerButton::Primary, true);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.emit_button(event, PointerButton::Primary, false);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.emit_button(event, PointerButton::Secondary, true);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.emit_button(event, PointerButton::Secondary, false);
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let key = match event.keyCode() {
                KEYCODE_ESCAPE => Some(OverlayKey::Escape),
                KEYCODE_RETURN | KEYCODE_KP_ENTER => Some(OverlayKey::Enter),
                _ => None,
            };
            if let Some(key) = key {
                self.emit(OverlayEvent::KeyDown { key });
            }
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&AnyObject>) {
            self.emit(OverlayEvent::KeyDown {
                key: OverlayKey::Escape,
            });
        }
    }
);

impl OverlayView {
    fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        on_event: EventCallback,
        metal_layer: &CAMetalLayer,
    ) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(ViewIvars {
            on_event,
            cursor_icon: Cell::new(CursorIcon::Crosshair),
            cursor: RefCell::new(NSCursor::crosshairCursor()),
            tracking_area: RefCell::new(None),
            display_link: RefCell::new(None),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        // Assign layer before enabling `wantsLayer` to create a layer-hosting NSView.
        view.setLayer(Some(metal_layer));
        view.setWantsLayer(true);
        view
    }

    fn emit(&self, event: OverlayEvent) {
        (self.ivars().on_event)(event);
    }

    pub(super) fn request_redraw(&self) {
        if let Some(link) = self.ivars().display_link.borrow().as_ref() {
            link.setPaused(false);
        }
    }

    fn stop_display_link(&self) {
        if let Some(link) = self.ivars().display_link.borrow_mut().take() {
            link.invalidate();
        }
    }

    fn pointer_pos(&self, event: &NSEvent) -> NSPoint {
        self.convertPoint_fromView(event.locationInWindow(), None)
    }

    fn emit_motion(&self, event: &NSEvent, allow_outside: bool) {
        let pt = self.pointer_pos(event);
        if !allow_outside {
            let bounds = self.bounds();
            if pt.x < 0.0 || pt.y < 0.0 || pt.x > bounds.size.width || pt.y > bounds.size.height {
                return;
            }
        }
        self.emit(OverlayEvent::PointerMoved {
            x: pt.x as f32,
            y: pt.y as f32,
        });
    }

    fn emit_button(&self, event: &NSEvent, button: PointerButton, pressed: bool) {
        let pt = self.pointer_pos(event);
        self.emit(OverlayEvent::PointerButton {
            x: pt.x as f32,
            y: pt.y as f32,
            button,
            pressed,
        });
    }

    pub(super) fn set_cursor(&self, icon: CursorIcon) {
        if self.ivars().cursor_icon.get() == icon {
            return;
        }
        self.ivars().cursor_icon.set(icon);
        *self.ivars().cursor.borrow_mut() = cursor_for_icon(icon);
        self.apply_cursor_now();
    }

    pub(super) fn apply_cursor_now(&self) {
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self);
            if window.isKeyWindow() {
                self.ivars().cursor.borrow().set();
            }
        }
    }
}

pub(super) struct MacWindow {
    pub(super) window: Retained<OverlayWindow>,
    pub(super) view: Retained<OverlayView>,
    pub(super) layer: Retained<CAMetalLayer>,
}

impl MacWindow {
    pub(super) fn new(
        mtm: MainThreadMarker,
        geometry: MonitorGeometry,
        device: &ProtocolObject<dyn MTLDevice>,
        on_event: EventCallback,
    ) -> Result<Self> {
        let frame = cocoa_frame_for(mtm, geometry);

        let layer = CAMetalLayer::new();
        layer.setDevice(Some(device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        layer.setFramebufferOnly(true);
        layer.setOpaque(false);
        layer.setContentsScale(f64::from(geometry.scale_factor));
        layer.setDrawableSize(CGSize::new(
            f64::from(geometry.pixel_width),
            f64::from(geometry.pixel_height),
        ));

        let view_frame = NSRect::new(NSPoint::ZERO, frame.size);
        let view = OverlayView::new(mtm, view_frame, Arc::clone(&on_event), &layer);

        let alloc = mtm.alloc::<OverlayWindow>().set_ivars(WindowIvars {
            on_event,
            view: view.clone(),
        });
        let window: Option<Retained<OverlayWindow>> = unsafe {
            msg_send![
                super(alloc),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        let window = window.context("failed to allocate macOS overlay NSWindow")?;
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(false);
        window.setMovableByWindowBackground(false);
        window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        window.setLevel(NSScreenSaverWindowLevel);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary,
        );
        window.setContentView(Some(&view));
        window.setInitialFirstResponder(Some(&view));
        let _ = window.makeFirstResponder(Some(&view));
        // Re-apply frame after raising level so macOS does not clamp below the menu bar.
        window.setFrame_display(frame, false);
        view.updateTrackingAreas();
        // Attach the display link after placing the window on its target monitor.
        let display_link =
            unsafe { view.displayLinkWithTarget_selector(&view, sel!(onDisplayLink:)) };
        display_link.setPaused(true);
        unsafe {
            display_link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes);
        }
        *view.ivars().display_link.borrow_mut() = Some(display_link);
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &window,
                sel!(applicationDidBecomeActive:),
                Some(NSApplicationDidBecomeActiveNotification),
                None,
            );
        }

        Ok(Self {
            window,
            view,
            layer,
        })
    }

    pub(super) fn focus(&self) {
        self.window.makeKeyAndOrderFront(None);
        self.view.apply_cursor_now();
    }

    pub(super) fn close(&self) {
        self.view.stop_display_link();
        unsafe {
            NSNotificationCenter::defaultCenter().removeObserver(&self.window);
        }
        self.window.orderOut(None);
        self.window.close();
    }
}

impl Drop for MacWindow {
    fn drop(&mut self) {
        self.view.stop_display_link();
        unsafe {
            NSNotificationCenter::defaultCenter().removeObserver(&self.window);
        }
    }
}

fn cocoa_frame_for(mtm: MainThreadMarker, geom: MonitorGeometry) -> NSRect {
    let primary_height = NSScreen::screens(mtm)
        .firstObject()
        .map(|s| s.frame().size.height)
        .unwrap_or(0.0);
    let (width, height) = geom.logical_size();
    let cocoa_y = primary_height - (f64::from(geom.y) + f64::from(height));
    NSRect::new(
        NSPoint::new(f64::from(geom.x), cocoa_y),
        NSSize::new(f64::from(width), f64::from(height)),
    )
}

fn cursor_for_icon(icon: CursorIcon) -> Retained<NSCursor> {
    let resize = |pos| {
        NSCursor::frameResizeCursorFromPosition_inDirections(
            pos,
            NSCursorFrameResizeDirections::All,
        )
    };
    match icon {
        CursorIcon::Crosshair => NSCursor::crosshairCursor(),
        CursorIcon::PointingHand => NSCursor::pointingHandCursor(),
        CursorIcon::Grab => NSCursor::openHandCursor(),
        CursorIcon::Grabbing => NSCursor::closedHandCursor(),
        CursorIcon::ResizeHorizontal => resize(NSCursorFrameResizePosition::Left),
        CursorIcon::ResizeVertical => resize(NSCursorFrameResizePosition::Top),
        CursorIcon::ResizeNwSe => resize(NSCursorFrameResizePosition::TopLeft),
        CursorIcon::ResizeNeSw => resize(NSCursorFrameResizePosition::TopRight),
        _ => NSCursor::arrowCursor(),
    }
}
