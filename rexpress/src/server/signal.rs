use std::sync::atomic::{AtomicBool, Ordering};

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
mod sys {
    use std::ffi::c_int;

    pub const SIGINT: c_int = 2;
    pub const SIGTERM: c_int = 15;

    unsafe extern "C" {
        pub fn signal(signum: c_int, handler: extern "C" fn(c_int)) -> usize;
        pub fn _exit(status: c_int) -> !;
    }
}

#[cfg(unix)]
extern "C" fn on_signal(_signum: std::ffi::c_int) {
    if SHUTDOWN.swap(true, Ordering::SeqCst) {
        unsafe { sys::_exit(130) };
    }
}

pub(super) fn install() {
    #[cfg(unix)]
    unsafe {
        sys::signal(sys::SIGINT, on_signal);
        sys::signal(sys::SIGTERM, on_signal);
    }
}

pub(super) fn shutdown_requested() -> bool {
    SHUTDOWN.load(Ordering::SeqCst)
}
