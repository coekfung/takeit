#[cfg(target_os = "macos")]
use crate::macos::NativeLoop;
#[cfg(target_os = "macos")]
pub use crate::macos::{CaptureEvent, CaptureHost, PinWindow, log_dir, open_dir, show_error};
#[cfg(target_os = "windows")]
use crate::windows::NativeLoop;
#[cfg(target_os = "windows")]
pub use crate::windows::{CaptureEvent, CaptureHost, PinWindow, log_dir, open_dir, show_error};

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
compile_error!("takeit currently supports macOS and Windows");

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use anyhow::Result;

#[derive(Default)]
pub struct LoopControl {
    exiting: bool,
}

impl LoopControl {
    pub fn exit(&mut self) {
        self.exiting = true;
    }

    pub(crate) fn is_exiting(&self) -> bool {
        self.exiting
    }
}

pub trait AppHandler<E: Send + 'static> {
    fn on_start(&mut self, proxy: &AppProxy<E>, control: &mut LoopControl);
    fn on_event(&mut self, proxy: &AppProxy<E>, control: &mut LoopControl, event: E);
}

type WakeFn = Box<dyn Fn() -> bool + Send>;

enum QueueItem<E> {
    Start,
    Event(E),
}

struct EventQueue<E> {
    items: VecDeque<QueueItem<E>>,
    scheduled: bool,
    wake: Option<WakeFn>,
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
        let mut queue = self.queue.lock().expect("event queue poisoned");
        if queue.wake.is_none() {
            return;
        }
        queue.items.push_back(item);
        if !queue.scheduled
            && let Some(wake) = queue.wake.as_ref()
            && wake()
        {
            queue.scheduled = true;
        }
    }

    fn next_item(&self) -> Option<QueueItem<E>> {
        let mut queue = self.queue.lock().expect("event queue poisoned");
        let item = queue.items.pop_front();
        // Keep the wake active while the handler can enter a nested message loop.
        if item.is_none() {
            queue.scheduled = false;
        }
        item
    }
}

thread_local! {
    static DRAIN: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

fn drain_events() {
    DRAIN.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut()
            && let Some(drain) = guard.as_mut()
        {
            drain();
        }
    });
}

struct LoopGuard<E: Send + 'static> {
    queue: Arc<Mutex<EventQueue<E>>>,
}

impl<E: Send + 'static> Drop for LoopGuard<E> {
    fn drop(&mut self) {
        DRAIN.with(|slot| {
            slot.borrow_mut().take();
        });
        self.queue.lock().expect("event queue poisoned").wake = None;
    }
}

pub fn run_app<E: Send + 'static, H: AppHandler<E> + 'static>(handler: H) -> Result<H> {
    let native = Rc::new(NativeLoop::new(drain_events)?);
    let queue = Arc::new(Mutex::new(EventQueue {
        items: VecDeque::new(),
        scheduled: false,
        wake: Some(Box::new(native.waker())),
    }));
    let proxy = AppProxy {
        queue: Arc::clone(&queue),
    };
    let handler_slot = Rc::new(RefCell::new(Some(handler)));
    let drain_handler = Rc::clone(&handler_slot);
    let drain_native = Rc::clone(&native);
    let drain_proxy = proxy.clone();
    let mut control = LoopControl::default();

    DRAIN.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            let mut guard = drain_handler.borrow_mut();
            let Some(handler) = guard.as_mut() else {
                return;
            };
            while let Some(item) = drain_proxy.next_item() {
                match item {
                    QueueItem::Start => handler.on_start(&drain_proxy, &mut control),
                    QueueItem::Event(event) => handler.on_event(&drain_proxy, &mut control, event),
                }
                if control.is_exiting() {
                    drain_native.stop();
                    break;
                }
            }
        }));
    });
    let guard = LoopGuard { queue };

    proxy.push(QueueItem::Start);
    native.run();

    drop(guard);
    drop(native);
    Ok(handler_slot
        .borrow_mut()
        .take()
        .expect("app handler missing after event loop exit"))
}
