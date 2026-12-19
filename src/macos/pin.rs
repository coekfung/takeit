use std::cell::{Cell, RefCell};
use std::sync::Arc;

use anyhow::{Context, Result};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSCursor, NSCursorFrameResizeDirections,
    NSCursorFrameResizePosition, NSEvent, NSEventModifierFlags, NSFloatingWindowLevel, NSMenu,
    NSMenuItem, NSResponder, NSScreen, NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CFData, CFRetained};
use objc2_core_graphics::{
    CGBitmapInfo, CGColor, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::{MainThreadMarker, NSInteger, NSObject, NSPoint, NSRect, NSSize, NSString};
use rust_i18n::t;

use crate::export::CroppedImage;
use crate::geometry::{MonitorGeometry, PixelRect};
use crate::pin::{
    FOCUS_BORDER_RGB, FOCUS_BORDER_WIDTH, MenuCommand, PinEvent, PinRect, RESIZE_MARGIN,
    ResizeEdge, hit_test_edge, reset_size_centered, resize_proportional,
};

type EventCallback = Arc<dyn Fn(PinEvent) + Send + Sync>;

const KEYCODE_ESCAPE: u16 = 53;

#[derive(Clone, Copy)]
struct ResizeDrag {
    edge: ResizeEdge,
    start_rect: PinRect,
    start_mouse: (f64, f64),
}

struct PinWindowIvars {
    on_event: EventCallback,
    view: Retained<PinView>,
}

define_class!(
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PinWindowIvars]
    struct NativePinWindow;

    impl NativePinWindow {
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
            self.ivars().view.set_focused(true);
        }

        #[unsafe(method(resignKeyWindow))]
        fn resign_key_window(&self) {
            unsafe {
                let _: () = msg_send![super(self), resignKeyWindow];
            }
            self.ivars().view.set_focused(false);
        }

        #[unsafe(method(performClose:))]
        fn perform_close(&self, _sender: Option<&AnyObject>) {
            (self.ivars().on_event)(PinEvent::Close);
        }
    }
);

struct PinViewIvars {
    on_event: EventCallback,
    cg_image: CFRetained<CGImage>,
    border_color: CFRetained<CGColor>,
    base_size: (f64, f64),
    focused: Cell<bool>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    resize_drag: Cell<Option<ResizeDrag>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PinViewIvars]
    struct PinView;

    impl PinView {
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        #[unsafe(method(updateLayer))]
        fn update_layer(&self) {
            let Some(layer) = self.layer() else {
                return;
            };
            let ivars = self.ivars();
            let image_ptr = (&*ivars.cg_image as *const CGImage).cast::<AnyObject>();
            unsafe {
                layer.setContents(Some(&*image_ptr));
            }
            layer.setOpaque(true);
            if ivars.focused.get() {
                layer.setBorderWidth(FOCUS_BORDER_WIDTH);
                layer.setBorderColor(Some(&ivars.border_color));
            } else {
                layer.setBorderWidth(0.0);
                layer.setBorderColor(None);
            }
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
                | NSTrackingAreaOptions::ActiveAlways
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
            let edge = self
                .ivars()
                .resize_drag
                .get()
                .map(|d| d.edge)
                .or_else(|| self.edge_at_cursor());
            cursor_for_edge(edge).set();
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, _event: &NSEvent) {
            if self.ivars().resize_drag.get().is_some() {
                return;
            }
            cursor_for_edge(self.edge_at_cursor()).set();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            if self.ivars().resize_drag.get().is_none() {
                NSCursor::arrowCursor().set();
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if event.modifierFlags().contains(NSEventModifierFlags::Control) {
                self.show_context_menu(event);
                return;
            }
            let Some(window) = self.window() else {
                return;
            };
            if let Some(edge) = self.edge_at_cursor() {
                let mouse = NSEvent::mouseLocation();
                self.ivars().resize_drag.set(Some(ResizeDrag {
                    edge,
                    start_rect: cocoa_to_pin_rect(window.frame()),
                    start_mouse: (mouse.x, -mouse.y),
                }));
                cursor_for_edge(Some(edge)).set();
            } else {
                self.ivars().resize_drag.set(None);
                window.performWindowDragWithEvent(event);
            }
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, _event: &NSEvent) {
            let Some(drag) = self.ivars().resize_drag.get() else {
                return;
            };
            let Some(window) = self.window() else {
                return;
            };
            let mouse = NSEvent::mouseLocation();
            let dx = mouse.x - drag.start_mouse.0;
            let dy = -mouse.y - drag.start_mouse.1;
            let (cand_w, cand_h) = candidate_size_from_delta(drag.start_rect, drag.edge, dx, dy);
            let (base_w, base_h) = self.ivars().base_size;
            let next =
                resize_proportional(drag.start_rect, drag.edge, cand_w, cand_h, base_w, base_h);
            window.setFrame_display(pin_rect_to_cocoa(next), true);
            cursor_for_edge(Some(drag.edge)).set();
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            if self.ivars().resize_drag.take().is_some() {
                cursor_for_edge(self.edge_at_cursor()).set();
            }
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.show_context_menu(event);
        }

        #[unsafe(method(onMenuAction:))]
        fn on_menu_action(&self, sender: &NSMenuItem) {
            match MenuCommand::from_tag(sender.tag()) {
                Some(MenuCommand::Copy) => self.emit(PinEvent::Copy),
                Some(MenuCommand::Save) => self.emit(PinEvent::Save),
                Some(MenuCommand::ResetSize) => self.reset_size(),
                Some(MenuCommand::Close) => self.emit(PinEvent::Close),
                None => {}
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if event.keyCode() == KEYCODE_ESCAPE {
                self.emit(PinEvent::Close);
            }
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&AnyObject>) {
            self.emit(PinEvent::Close);
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            let flags = event
                .modifierFlags()
                .intersection(NSEventModifierFlags::DeviceIndependentFlagsMask);
            if flags == NSEventModifierFlags::Command
                && event
                    .charactersIgnoringModifiers()
                    .is_some_and(|s| s.to_string().eq_ignore_ascii_case("c"))
            {
                self.emit(PinEvent::Copy);
                true
            } else {
                unsafe { msg_send![super(self), performKeyEquivalent: event] }
            }
        }
    }
);

impl PinView {
    fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        cg_image: CFRetained<CGImage>,
        base_size: (f64, f64),
        on_event: EventCallback,
    ) -> Retained<Self> {
        let (r, g, b) = FOCUS_BORDER_RGB;
        let border_color = CGColor::new_srgb(
            f64::from(r) / 255.0,
            f64::from(g) / 255.0,
            f64::from(b) / 255.0,
            1.0,
        );
        let this = mtm.alloc::<Self>().set_ivars(PinViewIvars {
            on_event,
            cg_image,
            border_color,
            base_size,
            focused: Cell::new(false),
            tracking_area: RefCell::new(None),
            resize_drag: Cell::new(None),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setWantsLayer(true);
        view.setNeedsDisplay(true);
        view
    }

    fn emit(&self, event: PinEvent) {
        (self.ivars().on_event)(event);
    }

    fn set_focused(&self, focused: bool) {
        if self.ivars().focused.replace(focused) != focused {
            self.setNeedsDisplay(true);
        }
    }

    fn edge_at_cursor(&self) -> Option<ResizeEdge> {
        let window = self.window()?;
        let frame = window.frame();
        let mouse = NSEvent::mouseLocation();
        let x = mouse.x - frame.origin.x;
        let top_y = (frame.origin.y + frame.size.height) - mouse.y;
        if x < 0.0 || top_y < 0.0 || x > frame.size.width || top_y > frame.size.height {
            return None;
        }
        hit_test_edge(x, top_y, frame.size.width, frame.size.height, RESIZE_MARGIN)
    }

    fn show_context_menu(&self, event: &NSEvent) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let menu = self.build_context_menu(mtm);
        NSMenu::popUpContextMenu_withEvent_forView(&menu, event, self);
    }

    fn reset_size(&self) {
        let Some(window) = self.window() else {
            return;
        };
        let (base_w, base_h) = self.ivars().base_size;
        let next = reset_size_centered(cocoa_to_pin_rect(window.frame()), base_w, base_h);
        window.setFrame_display(pin_rect_to_cocoa(next), true);
    }

    fn build_context_menu(&self, mtm: MainThreadMarker) -> Retained<NSMenu> {
        let menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(""));
        let add_item = |title: &str, cmd: MenuCommand| {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str(title),
                    Some(sel!(onMenuAction:)),
                    &NSString::from_str(""),
                )
            };
            unsafe { item.setTarget(Some(self)) };
            item.setTag(cmd as NSInteger);
            menu.addItem(&item);
        };
        add_item(&t!("pin.copy"), MenuCommand::Copy);
        add_item(&t!("pin.save"), MenuCommand::Save);
        add_item(&t!("pin.reset_size"), MenuCommand::ResetSize);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add_item(&t!("pin.close"), MenuCommand::Close);
        menu
    }
}

pub struct PinWindow {
    mtm: MainThreadMarker,
    window: Retained<NativePinWindow>,
}

impl PinWindow {
    pub fn open(
        image: &CroppedImage,
        monitor: MonitorGeometry,
        region: PixelRect,
        on_event: EventCallback,
    ) -> Result<Self> {
        let mtm = MainThreadMarker::new().context("pin window must open on the main thread")?;
        let cg_image = build_cg_image(image)?;
        let frame = cocoa_frame_for_pin(mtm, monitor, region);
        let base_size = (frame.size.width.max(1.0), frame.size.height.max(1.0));

        let view_frame = NSRect::new(NSPoint::ZERO, frame.size);
        let view = PinView::new(mtm, view_frame, cg_image, base_size, Arc::clone(&on_event));

        let alloc = mtm.alloc::<NativePinWindow>().set_ivars(PinWindowIvars {
            on_event,
            view: view.clone(),
        });
        let window: Option<Retained<NativePinWindow>> = unsafe {
            msg_send![
                super(alloc),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        let window = window.context("failed to allocate macOS pin NSWindow")?;
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(true);
        window.setHasShadow(true);
        window.setMovableByWindowBackground(false);
        window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        window.setLevel(NSFloatingWindowLevel);
        window.setCanHide(false);
        window.setHidesOnDeactivate(false);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        window.setContentView(Some(&view));
        window.setInitialFirstResponder(Some(&view));
        let _ = window.makeFirstResponder(Some(&view));
        window.setFrame_display(frame, true);
        view.updateTrackingAreas();

        let app = NSApplication::sharedApplication(mtm);
        app.unhideWithoutActivation();
        window.orderFrontRegardless();

        Ok(Self { mtm, window })
    }
}

impl Drop for PinWindow {
    fn drop(&mut self) {
        let was_key = self.window.isKeyWindow();
        self.window.orderOut(None);
        self.window.close();
        if was_key {
            NSApplication::sharedApplication(self.mtm).hide(None);
        }
    }
}

fn candidate_size_from_delta(start: PinRect, edge: ResizeEdge, dx: f64, dy: f64) -> (f64, f64) {
    let w = start.width();
    let h = start.height();
    match edge {
        ResizeEdge::Left => (w - dx, h),
        ResizeEdge::Right => (w + dx, h),
        ResizeEdge::Top => (w, h - dy),
        ResizeEdge::Bottom => (w, h + dy),
        ResizeEdge::TopLeft => (w - dx, h - dy),
        ResizeEdge::TopRight => (w + dx, h - dy),
        ResizeEdge::BottomLeft => (w - dx, h + dy),
        ResizeEdge::BottomRight => (w + dx, h + dy),
    }
}

fn build_cg_image(image: &CroppedImage) -> Result<CFRetained<CGImage>> {
    let data = CFData::from_bytes(&image.rgba);
    let provider =
        CGDataProvider::with_cf_data(Some(&data)).context("failed to create CGDataProvider")?;
    let color_space =
        CGColorSpace::new_device_rgb().context("failed to create device RGB color space")?;
    let bitmap_info =
        CGBitmapInfo(CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::NoneSkipLast.0);
    let bytes_per_row = image.width as usize * 4;
    unsafe {
        CGImage::new(
            image.width as usize,
            image.height as usize,
            8,
            32,
            bytes_per_row,
            Some(&color_space),
            bitmap_info,
            Some(&provider),
            std::ptr::null(),
            true,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
    .context("failed to create CGImage for pin")
}

fn cocoa_frame_for_pin(
    mtm: MainThreadMarker,
    monitor: MonitorGeometry,
    region: PixelRect,
) -> NSRect {
    let scale = if monitor.scale_factor > 0.0 {
        f64::from(monitor.scale_factor)
    } else {
        1.0
    };
    let width = f64::from(region.width) / scale;
    let height = f64::from(region.height) / scale;
    let global_x = f64::from(monitor.x) + f64::from(region.x) / scale;
    let global_y = f64::from(monitor.y) + f64::from(region.y) / scale;
    let primary_height = NSScreen::screens(mtm)
        .firstObject()
        .map(|s| s.frame().size.height)
        .unwrap_or(0.0);
    let cocoa_y = primary_height - (global_y + height);
    NSRect::new(NSPoint::new(global_x, cocoa_y), NSSize::new(width, height))
}

fn cocoa_to_pin_rect(frame: NSRect) -> PinRect {
    PinRect {
        left: frame.origin.x,
        top: -(frame.origin.y + frame.size.height),
        right: frame.origin.x + frame.size.width,
        bottom: -frame.origin.y,
    }
}

fn pin_rect_to_cocoa(rect: PinRect) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.left, -rect.bottom),
        NSSize::new(rect.width(), rect.height()),
    )
}

fn cursor_for_edge(edge: Option<ResizeEdge>) -> Retained<NSCursor> {
    let Some(edge) = edge else {
        return NSCursor::arrowCursor();
    };
    let pos = match edge {
        ResizeEdge::Top => NSCursorFrameResizePosition::Top,
        ResizeEdge::Bottom => NSCursorFrameResizePosition::Bottom,
        ResizeEdge::Left => NSCursorFrameResizePosition::Left,
        ResizeEdge::Right => NSCursorFrameResizePosition::Right,
        ResizeEdge::TopLeft => NSCursorFrameResizePosition::TopLeft,
        ResizeEdge::TopRight => NSCursorFrameResizePosition::TopRight,
        ResizeEdge::BottomLeft => NSCursorFrameResizePosition::BottomLeft,
        ResizeEdge::BottomRight => NSCursorFrameResizePosition::BottomRight,
    };
    NSCursor::frameResizeCursorFromPosition_inDirections(pos, NSCursorFrameResizeDirections::All)
}
