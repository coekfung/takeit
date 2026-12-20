use anyhow::{Context, Result, bail};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSEvent, NSEventModifierFlags, NSFloatingWindowLevel,
    NSMenu, NSMenuItem, NSResponder, NSScreen, NSView, NSWindow, NSWindowAnimationBehavior,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CFData, CFRetained};
use objc2_core_graphics::{
    CGBitmapInfo, CGColor, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::{
    MainThreadMarker, NSInteger, NSNumber, NSObject, NSPoint, NSRect, NSSize, NSString,
};
use objc2_quartz_core::CALayer;

use crate::{
    EventCallback, FOCUS_BORDER_RGB, FOCUS_BORDER_WIDTH, MenuCommand, PinDesc, PinEvent, PinLabels,
    PinRegion, min_size_for,
};

const KEYCODE_ESCAPE: u16 = 53;

struct PinWindowIvars {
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
            self.ivars().view.emit(PinEvent::Close);
        }
    }
);

struct PinViewIvars {
    on_event: EventCallback,
    layer: Retained<CALayer>,
    border_color: CFRetained<CGColor>,
    base_size: (f64, f64),
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PinViewIvars]
    struct PinView;

    impl PinView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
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
        cg_image: &CGImage,
        base_size: (f64, f64),
        labels: &PinLabels,
        on_event: EventCallback,
    ) -> Retained<Self> {
        let layer = CALayer::new();
        let image_ptr = (cg_image as *const CGImage).cast::<AnyObject>();
        unsafe {
            layer.setContents(Some(&*image_ptr));
        }
        layer.setOpaque(true);

        let (r, g, b) = FOCUS_BORDER_RGB;
        let border_color = CGColor::new_srgb(
            f64::from(r) / 255.0,
            f64::from(g) / 255.0,
            f64::from(b) / 255.0,
            1.0,
        );
        let this = mtm.alloc::<Self>().set_ivars(PinViewIvars {
            on_event,
            layer,
            border_color,
            base_size,
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        // Assign layer before enabling `wantsLayer` to create a layer-hosting NSView.
        view.setLayer(Some(&view.ivars().layer));
        view.setWantsLayer(true);
        let menu = view.build_context_menu(labels);
        unsafe { view.setMenu(Some(&menu)) };
        view
    }

    fn emit(&self, event: PinEvent) {
        (self.ivars().on_event)(event);
    }

    fn set_focused(&self, focused: bool) {
        let ivars = self.ivars();
        if focused {
            ivars.layer.setBorderWidth(FOCUS_BORDER_WIDTH);
            ivars.layer.setBorderColor(Some(&ivars.border_color));
        } else {
            ivars.layer.setBorderWidth(0.0);
            ivars.layer.setBorderColor(None);
        }
    }

    fn reset_size(&self) {
        let Some(window) = self.window() else {
            return;
        };
        let frame = window.frame();
        let (base_w, base_h) = self.ivars().base_size;
        let next = NSRect::new(
            NSPoint::new(
                frame.origin.x + (frame.size.width - base_w) * 0.5,
                frame.origin.y + (frame.size.height - base_h) * 0.5,
            ),
            NSSize::new(base_w, base_h),
        );
        window.setFrame_display(next, true);
    }

    fn build_context_menu(&self, labels: &PinLabels) -> Retained<NSMenu> {
        let mtm = self.mtm();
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
        add_item(&labels.copy, MenuCommand::Copy);
        add_item(&labels.save, MenuCommand::Save);
        add_item(&labels.reset_size, MenuCommand::ResetSize);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add_item(&labels.close, MenuCommand::Close);
        menu
    }
}

pub(crate) struct PinWindow {
    window: Retained<NativePinWindow>,
}

impl PinWindow {
    pub(crate) fn open(desc: PinDesc<'_>, on_event: EventCallback) -> Result<Self> {
        let mtm = MainThreadMarker::new().context("pin window must open on the main thread")?;
        let cg_image = build_cg_image(desc.width, desc.height, desc.rgba)?;
        let frame = cocoa_frame_for_pin(mtm, desc.display_id, desc.source_size, desc.region)?;
        let base_size = (frame.size.width.max(1.0), frame.size.height.max(1.0));
        let (min_w, min_h) = min_size_for(base_size.0, base_size.1);

        let view_frame = NSRect::new(NSPoint::ZERO, frame.size);
        let view = PinView::new(
            mtm,
            view_frame,
            &cg_image,
            base_size,
            &desc.labels,
            on_event,
        );

        let alloc = mtm
            .alloc::<NativePinWindow>()
            .set_ivars(PinWindowIvars { view: view.clone() });
        let window: Option<Retained<NativePinWindow>> = unsafe {
            msg_send![
                super(alloc),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::Resizable,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        let window = window.context("failed to allocate macOS pin NSWindow")?;
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(true);
        window.setHasShadow(true);
        window.setMovableByWindowBackground(true);
        window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        window.setLevel(NSFloatingWindowLevel);
        window.setCanHide(false);
        window.setHidesOnDeactivate(false);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        window.setContentMinSize(NSSize::new(min_w, min_h));
        window.setContentAspectRatio(NSSize::new(base_size.0, base_size.1));
        window.setContentView(Some(&view));
        window.setInitialFirstResponder(Some(&view));
        let _ = window.makeFirstResponder(Some(&view));

        NSApplication::sharedApplication(mtm).unhideWithoutActivation();
        window.orderFrontRegardless();

        Ok(Self { window })
    }
}

impl Drop for PinWindow {
    fn drop(&mut self) {
        let was_key = self.window.isKeyWindow();
        self.window.orderOut(None);
        self.window.close();
        if was_key {
            NSApplication::sharedApplication(self.window.mtm()).hide(None);
        }
    }
}

fn build_cg_image(width: u32, height: u32, rgba: &[u8]) -> Result<CFRetained<CGImage>> {
    let data = CFData::from_bytes(rgba);
    let provider =
        CGDataProvider::with_cf_data(Some(&data)).context("failed to create CGDataProvider")?;
    let color_space =
        CGColorSpace::new_device_rgb().context("failed to create device RGB color space")?;
    let bitmap_info =
        CGBitmapInfo(CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::NoneSkipLast.0);
    let bytes_per_row = width as usize * 4;
    unsafe {
        CGImage::new(
            width as usize,
            height as usize,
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

fn cocoa_frame_for_pin(
    mtm: MainThreadMarker,
    display_id: u32,
    source_size: (u32, u32),
    region: PinRegion,
) -> Result<NSRect> {
    let screen = screen_for_display(mtm, display_id)?;
    let sf = screen.frame();
    let scale_x = sf.size.width / f64::from(source_size.0.max(1));
    let scale_y = sf.size.height / f64::from(source_size.1.max(1));
    let width = f64::from(region.width) * scale_x;
    let height = f64::from(region.height) * scale_y;
    let x = sf.origin.x + f64::from(region.x) * scale_x;
    let y = sf.origin.y + sf.size.height - f64::from(region.y + region.height) * scale_y;
    Ok(NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)))
}
