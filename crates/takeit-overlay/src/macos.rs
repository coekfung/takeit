use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSColor, NSCursor, NSCursorFrameResizeDirections,
    NSCursorFrameResizePosition, NSEvent, NSEventModifierFlags, NSPanel, NSResponder, NSScreen,
    NSScreenSaverWindowLevel, NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{
    CFRetained, CFRunLoop, CFRunLoopSource, CFRunLoopSourceContext, CGSize, kCFRunLoopCommonModes,
};
use objc2_foundation::{
    MainThreadMarker, NSNumber, NSObject, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes,
    NSString, NSTimer,
};
use objc2_metal::{MTLDevice, MTLPixelFormat};
use objc2_quartz_core::{CADisplayLink, CAMetalLayer};
use takeit_gfx::MetalGpu;

use crate::{
    CursorIcon, Key, Modifiers, MouseButton, OverlayControl, OverlayEvent, OverlayHandler,
};

const KEYCODE_A: u16 = 0;
const KEYCODE_C: u16 = 8;
const KEYCODE_RETURN: u16 = 36;
const KEYCODE_ESCAPE: u16 = 53;
const KEYCODE_KP_ENTER: u16 = 76;

struct WakerSource {
    source: CFRetained<CFRunLoopSource>,
    main_loop: CFRetained<CFRunLoop>,
}

// SAFETY: `CFRunLoopSource::signal` and `CFRunLoop::wake_up` are thread-safe
// CoreFoundation operations; signaling and invalidation are serialized by the
// `Mutex` in `Waker`.
unsafe impl Send for WakerSource {}

#[derive(Clone)]
pub(crate) struct Waker {
    state: Arc<Mutex<Option<WakerSource>>>,
}

impl Waker {
    fn inactive() -> Self {
        Self {
            state: Arc::new(Mutex::new(None)),
        }
    }

    pub(crate) fn request_redraw(&self) {
        let guard = self.state.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(inner) = guard.as_ref() {
            inner.source.signal();
            inner.main_loop.wake_up();
        }
    }

    fn attach(&self, view: &OverlayView) {
        let Some(main_loop) = CFRunLoop::main() else {
            return;
        };
        let mut context = CFRunLoopSourceContext {
            version: 0,
            info: std::ptr::from_ref(view) as *mut c_void,
            retain: None,
            release: None,
            copyDescription: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: Some(on_wake_source),
        };
        let Some(source) = (unsafe { CFRunLoopSource::new(None, 0, &mut context) }) else {
            return;
        };
        main_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
        let mut guard = self.state.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(old) = guard.replace(WakerSource { source, main_loop }) {
            old.source.invalidate();
        }
    }

    fn invalidate(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(inner) = guard.take() {
            inner.source.invalidate();
        }
    }
}

unsafe extern "C-unwind" fn on_wake_source(info: *mut c_void) {
    // SAFETY: The source is only registered on the main run loop and is always
    // invalidated on the main thread before `OverlayView` can be deallocated.
    let view = unsafe { &*info.cast::<OverlayView>() };
    view.request_redraw();
}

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

    pub(crate) fn request_redraw_after(&self, delay: Duration) {
        self.view.request_redraw_after(delay);
    }

    pub(crate) fn close(&self) {
        if !self.view.ivars().closed.replace(true) {
            self.view.hide_and_stop();
        }
    }
}

pub(crate) struct Pending {
    panel: Option<Retained<OverlayPanel>>,
    scale_factor: f32,
    logical_size: (f32, f32),
}

impl Pending {
    pub(crate) fn new(display_id: u32, gpu: &MetalGpu) -> Result<Self> {
        let mtm = MainThreadMarker::new().context("overlay must open on the main thread")?;
        let (panel, scale_factor, logical_size) = OverlayPanel::new(mtm, display_id, gpu.device())?;
        Ok(Self {
            panel: Some(panel),
            scale_factor,
            logical_size,
        })
    }

    pub(crate) fn target(&self) -> &CAMetalLayer {
        self.panel
            .as_ref()
            .expect("pending overlay missing")
            .layer()
    }

    pub(crate) fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    pub(crate) fn logical_size(&self) -> (f32, f32) {
        self.logical_size
    }

    pub(crate) fn pointer_pos(&self) -> Option<(f32, f32)> {
        let frame = self.panel.as_ref()?.frame();
        let mouse = NSEvent::mouseLocation();
        let x = (mouse.x - frame.origin.x) as f32;
        let y = (frame.origin.y + frame.size.height - mouse.y) as f32;
        if x < 0.0 || y < 0.0 || x > frame.size.width as f32 || y > frame.size.height as f32 {
            return None;
        }
        Some((x, y))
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
        view.ivars().waker.attach(view);
        *view.ivars().handler.borrow_mut() = Some(handler);
        panel.makeKeyAndOrderFront(None);
        Window {
            panel,
            scale_factor: self.scale_factor,
            logical_size: self.logical_size,
        }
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
    scale_factor: f32,
    logical_size: (f32, f32),
}

impl Window {
    pub(crate) fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    pub(crate) fn logical_size(&self) -> (f32, f32) {
        self.logical_size
    }

    pub(crate) fn set_cursor(&self, icon: CursorIcon) {
        self.panel.view().set_cursor(icon);
    }

    pub(crate) fn request_redraw(&self) {
        self.panel.view().request_redraw();
    }

    pub(crate) fn waker(&self) -> Waker {
        self.panel.view().ivars().waker.clone()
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
    redraw_timer: RefCell<Option<Retained<NSTimer>>>,
    waker: Waker,
}

impl Drop for ViewIvars {
    fn drop(&mut self) {
        self.waker.invalidate();
    }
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

        #[unsafe(method(onRedrawTimer:))]
        fn on_redraw_timer(&self, _sender: Option<&NSTimer>) {
            self.ivars().redraw_timer.borrow_mut().take();
            self.request_redraw();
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
            self.emit_key(event, true);
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            self.emit_key(event, false);
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            self.dispatch_event(OverlayEvent::ModifiersChanged(modifiers_from(
                event.modifierFlags(),
            )));
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            let modifiers = modifiers_from(event.modifierFlags());
            if let Some(key) = key_from_event(event)
                && should_intercept_key_equivalent(key, modifiers)
            {
                self.dispatch_event(OverlayEvent::Key {
                    key,
                    pressed: true,
                    modifiers,
                });
                true
            } else {
                unsafe { msg_send![super(self), performKeyEquivalent: event] }
            }
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&AnyObject>) {
            self.dispatch_event(OverlayEvent::Key {
                key: Key::Escape,
                pressed: true,
                modifiers: Modifiers::default(),
            });
        }
    }
);

impl OverlayView {
    fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        scale_factor: f32,
        device: &ProtocolObject<dyn MTLDevice>,
    ) -> Retained<Self> {
        let scale = f64::from(scale_factor);
        let layer = CAMetalLayer::new();
        layer.setDevice(Some(device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        layer.setFramebufferOnly(true);
        layer.setOpaque(false);
        layer.setContentsScale(scale);
        layer.setDrawableSize(CGSize::new(
            (frame.size.width * scale).round().max(1.0),
            (frame.size.height * scale).round().max(1.0),
        ));

        let this = mtm.alloc::<Self>().set_ivars(ViewIvars {
            layer,
            handler: RefCell::new(None),
            closed: Cell::new(false),
            cursor_icon: Cell::new(CursorIcon::Crosshair),
            cursor: RefCell::new(NSCursor::crosshairCursor()),
            tracking_area: RefCell::new(None),
            display_link: RefCell::new(None),
            redraw_timer: RefCell::new(None),
            waker: Waker::inactive(),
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
    }

    fn dispatch_redraw(&self) {
        self.cancel_redraw_timer();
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
        self.cancel_redraw_timer();
        if !self.ivars().closed.get()
            && let Some(link) = self.ivars().display_link.borrow().as_ref()
        {
            link.setPaused(false);
        }
    }

    fn request_redraw_after(&self, delay: Duration) {
        if delay.is_zero() {
            self.request_redraw();
            return;
        }
        self.cancel_redraw_timer();
        if self.ivars().closed.get() {
            return;
        }
        let timer = unsafe {
            NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                delay.as_secs_f64(),
                self,
                sel!(onRedrawTimer:),
                None,
                false,
            )
        };
        unsafe {
            NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
        }
        *self.ivars().redraw_timer.borrow_mut() = Some(timer);
    }

    fn cancel_redraw_timer(&self) {
        if let Some(timer) = self.ivars().redraw_timer.borrow_mut().take() {
            timer.invalidate();
        }
    }

    fn stop_display_link(&self) {
        self.cancel_redraw_timer();
        self.ivars().waker.invalidate();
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

    fn emit_key(&self, event: &NSEvent, pressed: bool) {
        let Some(key) = key_from_event(event) else {
            return;
        };
        self.dispatch_event(OverlayEvent::Key {
            key,
            pressed,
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
        display_id: u32,
        device: &ProtocolObject<dyn MTLDevice>,
    ) -> Result<(Retained<Self>, f32, (f32, f32))> {
        let screen = screen_for_display(mtm, display_id)?;
        let frame = screen.frame();
        let scale_factor = screen.backingScaleFactor() as f32;
        let local_frame = NSRect::new(NSPoint::ZERO, frame.size);
        let view = OverlayView::new(mtm, local_frame, scale_factor, device);

        let alloc = mtm.alloc::<Self>().set_ivars(PanelIvars { view });
        let panel: Option<Retained<Self>> = unsafe {
            msg_send![
                super(alloc),
                initWithContentRect: local_frame,
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: false,
                screen: Some(&*screen),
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

        Ok((
            panel,
            scale_factor,
            (frame.size.width as f32, frame.size.height as f32),
        ))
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

fn key_from_event(event: &NSEvent) -> Option<Key> {
    let code = event.keyCode();
    if matches!(code, KEYCODE_ESCAPE | KEYCODE_RETURN | KEYCODE_KP_ENTER) {
        return key_from_code_and_chars(code, None);
    }
    let chars = event.charactersIgnoringModifiers().map(|s| s.to_string());
    key_from_code_and_chars(code, chars.as_deref())
}

fn key_from_code_and_chars(code: u16, chars: Option<&str>) -> Option<Key> {
    match code {
        KEYCODE_ESCAPE => Some(Key::Escape),
        KEYCODE_RETURN | KEYCODE_KP_ENTER => Some(Key::Enter),
        _ => {
            if let Some(chars) = chars {
                if chars.eq_ignore_ascii_case("a") {
                    return Some(Key::A);
                }
                if chars.eq_ignore_ascii_case("c") {
                    return Some(Key::C);
                }
                if !chars.is_empty() && chars.is_ascii() {
                    return None;
                }
            }
            match code {
                KEYCODE_A => Some(Key::A),
                KEYCODE_C => Some(Key::C),
                _ => None,
            }
        }
    }
}

fn should_intercept_key_equivalent(key: Key, modifiers: Modifiers) -> bool {
    match key {
        Key::A | Key::C => {
            modifiers.command && !modifiers.shift && !modifiers.ctrl && !modifiers.alt
        }
        Key::Escape | Key::Enter => modifiers == Modifiers::default(),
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

fn screen_for_display(mtm: MainThreadMarker, display_id: u32) -> Result<Retained<NSScreen>> {
    let key = NSString::from_str("NSScreenNumber");
    let screens = NSScreen::screens(mtm);
    for i in 0..screens.count() {
        let screen = screens.objectAtIndex(i);
        if let Some(val) = screen.deviceDescription().objectForKey(&key)
            && let Ok(num) = val.downcast::<NSNumber>()
            && num.unsignedIntValue() == display_id
        {
            return Ok(screen);
        }
    }
    bail!("display {display_id} not found")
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
        CursorIcon::Text => NSCursor::IBeamCursor(),
        CursorIcon::Grab => NSCursor::openHandCursor(),
        CursorIcon::Grabbing => NSCursor::closedHandCursor(),
        CursorIcon::ResizeHorizontal => resize(NSCursorFrameResizePosition::Left),
        CursorIcon::ResizeVertical => resize(NSCursorFrameResizePosition::Top),
        CursorIcon::ResizeNwSe => resize(NSCursorFrameResizePosition::TopLeft),
        CursorIcon::ResizeNeSw => resize(NSCursorFrameResizePosition::TopRight),
        CursorIcon::Default => NSCursor::arrowCursor(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_mapping_preserves_latin_layouts_and_falls_back_for_non_ascii() {
        assert_eq!(
            key_from_code_and_chars(KEYCODE_ESCAPE, None),
            Some(Key::Escape)
        );
        assert_eq!(
            key_from_code_and_chars(KEYCODE_RETURN, None),
            Some(Key::Enter)
        );
        assert_eq!(
            key_from_code_and_chars(KEYCODE_KP_ENTER, None),
            Some(Key::Enter)
        );

        // QWERTY
        assert_eq!(key_from_code_and_chars(KEYCODE_A, Some("a")), Some(Key::A));
        assert_eq!(key_from_code_and_chars(KEYCODE_C, Some("c")), Some(Key::C));
        assert_eq!(key_from_code_and_chars(KEYCODE_C, Some("C")), Some(Key::C));

        // Dvorak: physical key 8 is 'j', physical key 34 is 'c'
        assert_eq!(key_from_code_and_chars(KEYCODE_C, Some("j")), None);
        assert_eq!(key_from_code_and_chars(34, Some("c")), Some(Key::C));

        // AZERTY: physical key 0 is 'q', physical key 12 is 'a'
        assert_eq!(key_from_code_and_chars(KEYCODE_A, Some("q")), None);
        assert_eq!(key_from_code_and_chars(12, Some("a")), Some(Key::A));

        // Non-Latin layouts (Cyrillic, Greek, Korean) fall back to ANSI keyCode
        assert_eq!(key_from_code_and_chars(KEYCODE_A, Some("ф")), Some(Key::A));
        assert_eq!(key_from_code_and_chars(KEYCODE_C, Some("с")), Some(Key::C));
        assert_eq!(key_from_code_and_chars(KEYCODE_C, Some("ψ")), Some(Key::C));
        assert_eq!(key_from_code_and_chars(KEYCODE_C, Some("ㅊ")), Some(Key::C));
        assert_eq!(key_from_code_and_chars(1, Some("ы")), None);
    }
}
