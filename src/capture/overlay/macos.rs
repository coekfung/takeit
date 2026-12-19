use std::cell::{Cell, RefCell};

use anyhow::{Context, Result};
use egui::{CursorIcon, Event, Key, Modifiers, PointerButton, pos2};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSColor, NSCursor, NSCursorFrameResizeDirections,
    NSCursorFrameResizePosition, NSEvent, NSPanel, NSResponder, NSScreen, NSScreenSaverWindowLevel,
    NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow, NSWindowAnimationBehavior,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::CGSize;
use objc2_foundation::{
    MainThreadMarker, NSObject, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize,
};
use objc2_metal::{MTLDevice, MTLPixelFormat};
use objc2_quartz_core::{CADisplayLink, CAMetalLayer};
use tracing::trace;

use super::{OverlayBackend, key_down};
use crate::AppEvent::{self, OverlayInput};
use crate::capture::render::{EguiFrame, MetalRenderer};
use crate::capture::{CapturedMonitor, MonitorGeometry};
use crate::platform::AppProxy;

const KEYCODE_RETURN: u16 = 36;
const KEYCODE_ESCAPE: u16 = 53;
const KEYCODE_KP_ENTER: u16 = 76;

pub struct MacOverlay {
    mtm: MainThreadMarker,
    renderer: MetalRenderer,
    proxy: AppProxy<AppEvent>,
    window: Option<Retained<OverlayWindow>>,
}

impl Drop for MacOverlay {
    fn drop(&mut self) {
        if let Some(window) = &self.window {
            window.close_overlay();
        }
    }
}

impl OverlayBackend for MacOverlay {
    type Resources = ();

    fn new(_: &mut Self::Resources, proxy: AppProxy<AppEvent>) -> Result<Self> {
        let mtm = MainThreadMarker::new().context("overlay must open on the main thread")?;
        let renderer = MetalRenderer::new()?;
        trace!("Metal renderer initialized");
        Ok(Self {
            mtm,
            renderer,
            proxy,
            window: None,
        })
    }

    fn attach(&mut self, monitor: &CapturedMonitor) -> Result<()> {
        let geom = monitor.geometry;
        self.renderer.upload_screenshot(monitor)?;
        trace!(id = geom.id, "screenshot uploaded");
        let window =
            OverlayWindow::new(self.mtm, geom, self.renderer.device(), self.proxy.clone())?;
        if let Some(previous) = self.window.replace(window) {
            previous.close_overlay();
        }
        trace!(id = geom.id, "macOS overlay surface attached");
        Ok(())
    }

    fn present(&self) {
        let Some(window) = &self.window else {
            return;
        };
        // Closing a focused pin may have hidden the app.
        NSApplication::sharedApplication(self.mtm).unhideWithoutActivation();
        window.orderFrontRegardless();
        window.makeKeyAndOrderFront(None);
    }

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.view().request_redraw();
        }
    }

    fn set_cursor(&mut self, cursor: CursorIcon) {
        if let Some(window) = &self.window {
            window.view().set_cursor(cursor);
        }
    }

    fn render(&mut self, mut frame: EguiFrame) -> Result<()> {
        let Some(window) = &self.window else {
            frame.textures_delta.clear();
            return Ok(());
        };
        self.renderer.render(window.layer(), frame)
    }
}

/// The event proxy and typed content view retained by each overlay window.
struct WindowIvars {
    proxy: AppProxy<AppEvent>,
    view: Retained<OverlayView>,
}

define_class!(
    /// Takes keyboard focus for the capture without activating TakeIt.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = WindowIvars]
    struct OverlayWindow;

    impl OverlayWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(becomeKeyWindow))]
        fn become_key_window(&self) {
            unsafe {
                let _: () = msg_send![super(self), becomeKeyWindow];
            }
            self.ivars().proxy.send(OverlayInput(Event::WindowFocused(true)));
        }

        #[unsafe(method(resignKeyWindow))]
        fn resign_key_window(&self) {
            unsafe {
                let _: () = msg_send![super(self), resignKeyWindow];
            }
            self.ivars().proxy.send(OverlayInput(Event::WindowFocused(false)));
        }

        #[unsafe(method(performClose:))]
        fn perform_close(&self, _sender: Option<&AnyObject>) {
            self.ivars().proxy.send(AppEvent::OverlayCloseRequested);
        }
    }
);

/// The view's Metal layer, input state, and display link.
struct ViewIvars {
    proxy: AppProxy<AppEvent>,
    layer: Retained<CAMetalLayer>,
    cursor_icon: Cell<CursorIcon>,
    cursor: RefCell<Retained<NSCursor>>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    display_link: RefCell<Option<Retained<CADisplayLink>>>,
}

define_class!(
    /// Hosts the Metal layer and translates AppKit input into egui events.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    struct OverlayView;

    impl OverlayView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(needsPanelToBecomeKey))]
        fn needs_panel_to_become_key(&self) -> bool {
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
                | NSTrackingAreaOptions::ActiveInKeyWindow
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

        #[unsafe(method(cursorUpdate:))]
        fn cursor_update(&self, _event: &NSEvent) {
            self.apply_cursor();
        }

        #[unsafe(method(onDisplayLink:))]
        fn on_display_link(&self, _sender: Option<&CADisplayLink>) {
            if let Some(link) = self.ivars().display_link.borrow().as_ref() {
                link.setPaused(true);
            }
            self.ivars().proxy.send(AppEvent::OverlayRedrawRequested);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.emit(Event::PointerGone);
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
                KEYCODE_ESCAPE => Key::Escape,
                KEYCODE_RETURN | KEYCODE_KP_ENTER => Key::Enter,
                _ => return,
            };
            self.emit(key_down(key));
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&AnyObject>) {
            self.emit(key_down(Key::Escape));
        }
    }
);

impl OverlayView {
    fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        geometry: MonitorGeometry,
        device: &ProtocolObject<dyn MTLDevice>,
        proxy: AppProxy<AppEvent>,
    ) -> Retained<Self> {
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

        let this = mtm.alloc::<Self>().set_ivars(ViewIvars {
            proxy,
            layer,
            cursor_icon: Cell::new(CursorIcon::Crosshair),
            cursor: RefCell::new(NSCursor::crosshairCursor()),
            tracking_area: RefCell::new(None),
            display_link: RefCell::new(None),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        // Assign layer before enabling `wantsLayer` to create a layer-hosting NSView.
        view.setLayer(Some(&view.ivars().layer));
        view.setWantsLayer(true);
        view
    }

    fn emit(&self, event: Event) {
        self.ivars().proxy.send(OverlayInput(event));
    }

    /// Attach after window placement so the link tracks the target monitor.
    fn attach_display_link(&self) {
        let link = unsafe { self.displayLinkWithTarget_selector(self, sel!(onDisplayLink:)) };
        link.setPaused(true);
        unsafe {
            link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes);
        }
        *self.ivars().display_link.borrow_mut() = Some(link);
    }

    fn request_redraw(&self) {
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
        self.emit(Event::PointerMoved(pos2(pt.x as f32, pt.y as f32)));
    }

    fn emit_button(&self, event: &NSEvent, button: PointerButton, pressed: bool) {
        let pt = self.pointer_pos(event);
        self.emit(Event::PointerButton {
            pos: pos2(pt.x as f32, pt.y as f32),
            button,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }

    fn set_cursor(&self, icon: CursorIcon) {
        if self.ivars().cursor_icon.replace(icon) != icon {
            *self.ivars().cursor.borrow_mut() = cursor_for_icon(icon);
        }
        self.apply_cursor();
    }

    fn apply_cursor(&self) {
        let Some(window) = self.window() else {
            return;
        };
        if !window.isKeyWindow() {
            return;
        }

        // A nonactivating panel can become key before it is the mouse target.
        // Setting the cursor too early can leave AppKit and the visible cursor out of sync.
        let target = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(
            NSEvent::mouseLocation(),
            0,
            self.mtm(),
        );
        if target == window.windowNumber() {
            self.ivars().cursor.borrow().set();
        }
    }
}

impl OverlayWindow {
    fn new(
        mtm: MainThreadMarker,
        geometry: MonitorGeometry,
        device: &ProtocolObject<dyn MTLDevice>,
        proxy: AppProxy<AppEvent>,
    ) -> Result<Retained<Self>> {
        let frame = cocoa_frame_for(mtm, geometry);
        let view_frame = NSRect::new(NSPoint::ZERO, frame.size);
        let view = OverlayView::new(mtm, view_frame, geometry, device, proxy.clone());

        let alloc = mtm.alloc::<Self>().set_ivars(WindowIvars { proxy, view });
        let window: Option<Retained<Self>> = unsafe {
            msg_send![
                super(alloc),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        let window = window.context("failed to allocate macOS overlay NSPanel")?;
        unsafe { window.setReleasedWhenClosed(false) };
        window.setHidesOnDeactivate(false);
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
        let view = window.view();
        window.setContentView(Some(view));
        window.setInitialFirstResponder(Some(view));
        let _ = window.makeFirstResponder(Some(view));
        // Re-apply frame after raising level so macOS does not clamp below the menu bar.
        window.setFrame_display(frame, false);
        view.updateTrackingAreas();
        view.attach_display_link();

        Ok(window)
    }

    /// Borrow the typed view without downcasting AppKit's contentView.
    fn view(&self) -> &OverlayView {
        &self.ivars().view
    }

    /// Borrow the Metal layer without calling NSView's layer getter on every frame.
    fn layer(&self) -> &CAMetalLayer {
        &self.view().ivars().layer
    }

    /// Stop the display link even if AppKit still retains the panel.
    fn close_overlay(&self) {
        self.view().stop_display_link();
        self.orderOut(None);
        self.close();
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
