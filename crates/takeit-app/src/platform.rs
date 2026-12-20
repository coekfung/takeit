#[cfg(target_os = "macos")]
use crate::macos::NativeLoop;
#[cfg(target_os = "macos")]
pub use crate::macos::{launch_at_login, log_dir, open_dir, set_launch_at_login, show_error};
#[cfg(target_os = "windows")]
use crate::windows::NativeLoop;
#[cfg(target_os = "windows")]
pub use crate::windows::{launch_at_login, log_dir, open_dir, set_launch_at_login, show_error};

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

type WakeFn = Box<dyn Fn() -> bool + Send>;

struct EventQueue<E> {
    items: VecDeque<E>,
    scheduled: bool,
    wake: Option<WakeFn>,
}

pub struct EventProxy<E> {
    queue: Arc<Mutex<EventQueue<E>>>,
}

impl<E> Clone for EventProxy<E> {
    fn clone(&self) -> Self {
        Self {
            queue: Arc::clone(&self.queue),
        }
    }
}

impl<E> EventProxy<E> {
    pub fn send_event(&self, event: E) {
        let mut queue = self.queue.lock().expect("event queue poisoned");
        if queue.wake.is_none() {
            return;
        }
        queue.items.push_back(event);
        if !queue.scheduled
            && let Some(wake) = queue.wake.as_ref()
            && wake()
        {
            queue.scheduled = true;
        }
    }

    fn next_event(&self) -> Option<E> {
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

struct LoopGuard<E> {
    queue: Arc<Mutex<EventQueue<E>>>,
}

impl<E> Drop for LoopGuard<E> {
    fn drop(&mut self) {
        DRAIN.with(|slot| {
            slot.borrow_mut().take();
        });
        self.queue.lock().expect("event queue poisoned").wake = None;
    }
}

pub fn run_app<A: 'static, E: 'static>(
    app: A,
    initial: E,
    mut on_event: impl FnMut(&mut A, E, &EventProxy<E>, &mut LoopControl) + 'static,
) -> Result<A> {
    let native = Rc::new(NativeLoop::new(drain_events)?);
    let queue = Arc::new(Mutex::new(EventQueue::<E> {
        items: VecDeque::new(),
        scheduled: false,
        wake: Some(Box::new(native.waker())),
    }));
    let proxy = EventProxy {
        queue: Arc::clone(&queue),
    };
    let app_slot = Rc::new(RefCell::new(Some(app)));
    let drain_app = Rc::clone(&app_slot);
    let drain_native = Rc::clone(&native);
    let drain_proxy = proxy.clone();
    let mut control = LoopControl::default();

    DRAIN.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            let mut guard = drain_app.borrow_mut();
            let Some(app) = guard.as_mut() else {
                return;
            };
            while let Some(event) = drain_proxy.next_event() {
                on_event(app, event, &drain_proxy, &mut control);
                if control.is_exiting() {
                    drain_native.stop();
                    break;
                }
            }
        }));
    });
    let guard = LoopGuard { queue };

    proxy.send_event(initial);
    native.run();

    drop(guard);
    drop(native);
    Ok(app_slot
        .borrow_mut()
        .take()
        .expect("app missing after event loop exit"))
}
