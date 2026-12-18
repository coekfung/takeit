#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "macos")]
pub use macos::{AppProxy, cursor_position, log_dir, open_dir, run_app, show_error};
#[cfg(target_os = "windows")]
pub use windows::{AppProxy, cursor_position, log_dir, open_dir, run_app, show_error};

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
compile_error!("takeit currently supports macOS and Windows");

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
