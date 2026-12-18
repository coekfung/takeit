use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use dispatch2::DispatchQueue;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
    NSWorkspace,
};
use objc2_core_foundation::{
    CFOptionFlags, CFString, CFUserNotification, kCFUserNotificationStopAlertLevel,
};
use objc2_core_graphics::CGEvent;
use objc2_foundation::{MainThreadMarker, NSPoint, NSString, NSURL};
use rust_i18n::t;

use crate::platform::{AppHandler, LoopControl};

enum QueueItem<E> {
    Start,
    Event(E),
}

struct EventQueue<E> {
    items: VecDeque<QueueItem<E>>,
    scheduled: bool,
}

pub struct AppProxy<E: Send + 'static> {
    queue: Arc<Mutex<EventQueue<E>>>,
}

impl<E: Send + 'static> Clone for AppProxy<E> {
    fn clone(&self) -> Self {
        Self {
            queue: Arc::clone(&self.queue),
        }
    }
}

impl<E: Send + 'static> AppProxy<E> {
    pub fn send(&self, event: E) {
        self.push(QueueItem::Event(event));
    }

    fn push(&self, item: QueueItem<E>) {
        let should_schedule = {
            let mut queue = self.queue.lock().expect("event queue poisoned");
            queue.items.push_back(item);
            if queue.scheduled {
                false
            } else {
                queue.scheduled = true;
                true
            }
        };
        if should_schedule {
            DispatchQueue::main().exec_async(run_drain);
        }
    }
}

thread_local! {
    static DRAIN: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

fn run_drain() {
    DRAIN.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut()
            && let Some(drain) = guard.as_mut()
        {
            drain();
        }
    });
}

struct DrainGuard;

impl Drop for DrainGuard {
    fn drop(&mut self) {
        DRAIN.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

pub fn run_app<E: Send + 'static, H: AppHandler<E> + 'static>(handler: H) -> Result<H> {
    let mtm = MainThreadMarker::new().context("app event loop must run on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let queue = Arc::new(Mutex::new(EventQueue {
        items: VecDeque::new(),
        scheduled: false,
    }));
    let proxy = AppProxy {
        queue: Arc::clone(&queue),
    };
    let handler_slot = Rc::new(RefCell::new(Some(handler)));
    let drain_handler = Rc::clone(&handler_slot);
    let mut control = LoopControl::default();

    let drain_proxy = proxy.clone();
    let drain_queue = Arc::clone(&queue);
    DRAIN.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            let mut guard = drain_handler.borrow_mut();
            let Some(handler) = guard.as_mut() else {
                return;
            };
            let batch = {
                let mut queue = drain_queue.lock().expect("event queue poisoned");
                std::mem::take(&mut queue.items)
            };
            for item in batch {
                match item {
                    QueueItem::Start => handler.on_start(&drain_proxy, &mut control),
                    QueueItem::Event(event) => handler.on_event(&drain_proxy, &mut control, event),
                }
                if control.is_exiting() {
                    stop_app(mtm);
                    return;
                }
            }
            let reschedule = {
                let mut queue = drain_queue.lock().expect("event queue poisoned");
                if queue.items.is_empty() {
                    queue.scheduled = false;
                    false
                } else {
                    true
                }
            };
            if reschedule {
                DispatchQueue::main().exec_async(run_drain);
            }
        }));
    });
    let guard = DrainGuard;

    proxy.push(QueueItem::Start);
    app.run();
    drop(guard);
    Ok(handler_slot
        .borrow_mut()
        .take()
        .expect("app handler missing after event loop exit"))
}

fn stop_app(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    app.stop(None);
    // `NSApplication::stop` only takes effect after the run loop processes another event.
    if let Some(event) =
        NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
            NSEventType::ApplicationDefined,
            NSPoint::ZERO,
            NSEventModifierFlags::empty(),
            0.0,
            0,
            None,
            0,
            0,
            0,
        )
    {
        app.postEvent_atStart(&event, true);
    }
}

pub fn cursor_position() -> Option<(i32, i32)> {
    let event = CGEvent::new(None)?;
    let pt = CGEvent::location(Some(&event));
    Some((pt.x.floor() as i32, pt.y.floor() as i32))
}

pub fn log_dir() -> Result<PathBuf> {
    let home = dirs::home_dir().context("failed to determine home directory")?;
    Ok(home.join("Library").join("Logs").join("takeit"))
}

pub fn open_dir(path: &Path) -> Result<()> {
    let path_str = path
        .to_str()
        .with_context(|| format!("path is not valid UTF-8: {}", path.display()))?;
    let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path_str), true);
    if !NSWorkspace::sharedWorkspace().openURL(&url) {
        bail!("NSWorkspace failed to open {}", path.display());
    }
    Ok(())
}

pub fn show_error(title: &str, message: &str) {
    let header = CFString::from_str(title);
    let body = CFString::from_str(message);
    let ok = CFString::from_str(&t!("dialog.ok"));
    let mut response: CFOptionFlags = 0;

    unsafe {
        CFUserNotification::display_alert(
            0.0,
            kCFUserNotificationStopAlertLevel,
            None,
            None,
            None,
            Some(&header),
            Some(&body),
            Some(&ok),
            None,
            None,
            &mut response,
        );
    }
}
