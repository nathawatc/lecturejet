use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use lecturejet_core::CancelToken;

pub(crate) fn cancel_token() -> CancelToken {
    let cancel = CancelToken::new();
    let requested = Arc::new(AtomicBool::new(false));
    let _ = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&requested));
    let _ = signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&requested));
    let watcher = cancel.clone();
    std::thread::spawn(move || {
        while !requested.load(Ordering::Acquire) && !watcher.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        if requested.load(Ordering::Acquire) {
            watcher.cancel();
        }
    });
    cancel
}
