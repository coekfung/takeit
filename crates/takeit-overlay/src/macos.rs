use std::cell::{Cell, RefCell};

use anyhow::{Context, Result};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSColor, NSCursor, NSCursorFrameResizeDirections,
    NSCursorFrameResizePosition, NSEvent, NSEventModifierFlags, NSPanel, NSResponder, NSScreen,
    NSScreenSaverWindowLevel, NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::CGSize;
use objc2_foundation::{
    MainThreadMarker, NSObject, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize,
};
use objc2_metal::{MTLDevice, MTLPixelFormat};
use objc2_quartz_core::{CADisplayLink, CAMetalLayer};
use takeit_gfx::MetalGpu;

use crate::{
    CursorIcon, Key, Modifiers, MouseButton, OverlayControl, OverlayDesc, OverlayEvent,
    OverlayHandler,
};

const KEYCODE_RETURN: u16 = 36;
const KEYCODE_ESCAPE: u16 = 53;
const KEYCODE_KP_ENTER: u16 = 76;

pub(crate) struct Control<'a> {
    view: &'a OverlayView,
}

impl Control<'_> {
    pub(crate) fn set_cursor(&self, icon: CursorIcon) {
        self.view.set_cursor(icon);
    }

    pub(crate) fn request_redraw(&self) {
        self.view.request_redraw();
    }

    pub(crate) fn close(&self) {
        self.view.ivars().closed.set(true);
    }
}

pub(crate) struct Pending {
    panel: Option<Retained<OverlayPanel>>,
}

impl Pending {
    pub(crate) fn new(desc: OverlayDesc, gpu: &MetalGpu) -> Result<Self> {
        let mtm = MainThreadMarker::new().context("overlay must open on the main thread")?;
        let panel = OverlayPanel::new(mtm, desc, gpu.device())?;
        Ok(Self { panel: Some(panel) })
    }

    pub(crate) fn target(&self) -> &CAMetalLayer {
        self.panel
            .as_ref()
            .expect("pending overlay missing")
            .layer()
    }

    pub(crate) fn set_cursor(&self, icon: CursorIcon) {
        self.panel
            .as_ref()
            .expect("pending overlay missing")
            .view()
            .set_cursor(icon);
    }

    pub(crate) fn show(mut self, handler: Box<dyn OverlayHandler>) -> Window {
        let panel = self.panel.take().expect("pending overlay already shown");
        let view = panel.view();
        // Closing a focused accessory window may have hidden the app.
        NSApplication::sharedApplication(panel.mtm()).unhideWithoutActivation();
        panel.orderFrontRegardless();
        view.attach_display_link();
        *view.ivars().handler.borrow_mut() = Some(handler);
        panel.makeKeyAndOrderFront(None);
        Window { panel }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(panel) = self.panel.take() {
            panel.close_overlay();
        }
    }
}

pub(crate) struct Window {
    panel: Retained<OverlayPanel>,
}

impl Window {
    pub(crate) fn set_cursor(&self, icon: CursorIcon) {
        self.panel.view().set_cursor(icon);
    }

    pub(crate) fn request_redraw(&self) {
        self.panel.view().request_redraw();
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.panel.close_overlay();
    }
}

struct PanelIvars {
    view: Retained<OverlayView>,
}

define_class!(
    /// Takes keyboard focus for the overlay without activating the host app.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PanelIvars]
    struct OverlayPanel;

    impl OverlayPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }

        #[unsafe(method(becomeKeyWindow))]
        fn become_key_window(&self) {
            unsafe {
                let _: () = msg_send![super(self), becomeKeyWindow];
            }
            let view = self.view();
            view.dispatch_event(OverlayEvent::Focused(true));
            view.apply_cursor();
        }

        #[unsafe(method(resignKeyWindow))]
        fn resign_key_window(&self) {
            unsafe {
                let _: () = msg_send![super(self), resignKeyWindow];
            }
            self.view().dispatch_event(OverlayEvent::Focused(false));
        }

        #[unsafe(method(performClose:))]
        fn perform_close(&self, _sender: Option<&AnyObject>) {
            self.view().dispatch_event(OverlayEvent::CloseRequested);
        }
    }
);

struct ViewIvars {
    layer: Retained<CAMetalLayer>,
    handler: RefCell<Option<Box<dyn OverlayHandler>>>,
    closed: Cell<bool>,
    cursor_icon: Cell<CursorIcon>,
    cursor: RefCell<Retained<NSCursor>>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    display_link: RefCell<Option<Retained<CADisplayLink>>>,
}

define_class!(
    /// Hosts the Metal layer, VSync display link, and direct AppKit input dispatch.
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
            self.dispatch_redraw();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.dispatch_event(OverlayEvent::PointerLeft);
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
            self.emit_button(event, MouseButton::Left, true);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.emit_button(event, MouseButton::Left, false);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.emit_button(event, MouseButton::Right, true);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.emit_button(event, MouseButton::Right, false);
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let key = match event.keyCode() {
                KEYCODE_ESCAPE => Key::Escape,
                KEYCODE_RETURN | KEYCODE_KP_ENTER => Key::Enter,
                _ => return,
            };
            self.dispatch_event(OverlayEvent::KeyDown {
                key,
                repeat: event.isARepeat(),
                modifiers: modifiers_from(event.modifierFlags()),
            });
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&AnyObject>) {
            self.dispatch_event(OverlayEvent::KeyDown {
                key: Key::Escape,
                repeat: false,
                modifiers: Modifiers::default(),
            });
        }
    }
);

impl OverlayView {
    fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        desc: OverlayDesc,
        device: &ProtocolObject<dyn MTLDevice>,
    ) -> Retained<Self> {
        let layer = CAMetalLayer::new();
        layer.setDevice(Some(device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        layer.setFramebufferOnly(true);
        layer.setOpaque(false);
        layer.setContentsScale(f64::from(desc.normalized_scale()));
        layer.setDrawableSize(CGSize::new(
            f64::from(desc.pixel_width),
            f64::from(desc.pixel_height),
        ));

        let this = mtm.alloc::<Self>().set_ivars(ViewIvars {
            layer,
            handler: RefCell::new(None),
            closed: Cell::new(false),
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

    fn dispatch_event(&self, event: OverlayEvent) {
        if self.ivars().closed.get() {
            return;
        }
        if let Ok(mut guard) = self.ivars().handler.try_borrow_mut()
            && let Some(handler) = guard.as_deref_mut()
        {
            let ctx = OverlayControl {
                inner: Control { view: self },
            };
            handler.on_event(&ctx, event);
        }
        if self.ivars().closed.get() {
            self.hide_and_stop();
        }
    }

    fn dispatch_redraw(&self) {
        if self.ivars().closed.get() {
            return;
        }
        if let Ok(mut guard) = self.ivars().handler.try_borrow_mut()
            && let Some(handler) = guard.as_deref_mut()
        {
            let ctx = OverlayControl {
                inner: Control { view: self },
            };
            handler.on_redraw(&ctx, &self.ivars().layer);
        }
        if self.ivars().closed.get() {
            self.hide_and_stop();
        }
    }

    fn hide_and_stop(&self) {
        self.stop_display_link();
        if let Some(window) = self.window() {
            window.orderOut(None);
        }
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
        if !self.ivars().closed.get()
            && let Some(link) = self.ivars().display_link.borrow().as_ref()
        {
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
        self.dispatch_event(OverlayEvent::PointerMoved {
            x: pt.x as f32,
            y: pt.y as f32,
        });
    }

    fn emit_button(&self, event: &NSEvent, button: MouseButton, pressed: bool) {
        let pt = self.pointer_pos(event);
        self.dispatch_event(OverlayEvent::MouseButton {
            button,
            pressed,
            x: pt.x as f32,
            y: pt.y as f32,
            modifiers: modifiers_from(event.modifierFlags()),
        });
    }

    fn set_cursor(&self, icon: CursorIcon) {
        if self.ivars().cursor_icon.replace(icon) != icon {
            *self.ivars().cursor.borrow_mut() = cursor_for_icon(icon);
        }
        self.apply_cursor();
    }

    fn apply_cursor(&self) {
        if self.ivars().closed.get() {
            return;
        }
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

impl OverlayPanel {
    fn new(
        mtm: MainThreadMarker,
        desc: OverlayDesc,
        device: &ProtocolObject<dyn MTLDevice>,
    ) -> Result<Retained<Self>> {
        let frame = cocoa_frame_for(mtm, desc);
        let view_frame = NSRect::new(NSPoint::ZERO, frame.size);
        let view = OverlayView::new(mtm, view_frame, desc, device);

        let alloc = mtm.alloc::<Self>().set_ivars(PanelIvars { view });
        let panel: Option<Retained<Self>> = unsafe {
            msg_send![
                super(alloc),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        let panel = panel.context("failed to allocate macOS overlay NSPanel")?;
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setHidesOnDeactivate(false);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(false);
        panel.setMovableByWindowBackground(false);
        panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
        panel.setLevel(NSScreenSaverWindowLevel);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary,
        );
        let view = panel.view();
        panel.setContentView(Some(view));
        panel.setInitialFirstResponder(Some(view));
        let _ = panel.makeFirstResponder(Some(view));
        // Re-apply frame after raising level so macOS does not clamp below the menu bar.
        panel.setFrame_display(frame, false);
        view.updateTrackingAreas();

        Ok(panel)
    }

    fn view(&self) -> &OverlayView {
        &self.ivars().view
    }

    fn layer(&self) -> &CAMetalLayer {
        &self.view().ivars().layer
    }

    /// Stop VSync, close the panel, and release the handler even if AppKit still retains the panel.
    fn close_overlay(&self) {
        let view = self.view();
        view.ivars().closed.set(true);
        view.stop_display_link();
        self.orderOut(None);
        self.close();
        view.ivars().handler.borrow_mut().take();
    }
}

fn modifiers_from(flags: NSEventModifierFlags) -> Modifiers {
    Modifiers {
        shift: flags.contains(NSEventModifierFlags::Shift),
        ctrl: flags.contains(NSEventModifierFlags::Control),
        alt: flags.contains(NSEventModifierFlags::Option),
        command: flags.contains(NSEventModifierFlags::Command),
    }
}

fn cocoa_frame_for(mtm: MainThreadMarker, desc: OverlayDesc) -> NSRect {
    let primary_height = NSScreen::screens(mtm)
        .firstObject()
        .map(|s| s.frame().size.height)
        .unwrap_or(0.0);
    let (width, height) = desc.logical_size();
    let cocoa_y = primary_height - (f64::from(desc.y) + f64::from(height));
    NSRect::new(
        NSPoint::new(f64::from(desc.x), cocoa_y),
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
        CursorIcon::Default => NSCursor::arrowCursor(),
    }
}
