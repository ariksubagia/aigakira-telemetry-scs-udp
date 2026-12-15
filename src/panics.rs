#![forbid(unsafe_code)]
//! Panic hook: remembers the last panic so the game thread can write it to
//! `game.log.txt`. Never exits or aborts. The plugin has its own copy of the
//! standard library, so other plugins' hooks are not touched.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once, PoisonError};

static INSTALL: Once = Once::new();
static PENDING: AtomicBool = AtomicBool::new(false);
static LAST: Mutex<String> = Mutex::new(String::new());

pub fn install() {
    INSTALL.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            // try_lock: a hook must never wait.
            if let Ok(mut last) = LAST.try_lock() {
                *last = info.to_string();
            }
            PENDING.store(true, Ordering::Release);
        }));
    });
}

/// The last panic not reported yet. One atomic load when there is none.
pub fn take() -> Option<String> {
    if !PENDING.load(Ordering::Acquire) || !PENDING.swap(false, Ordering::AcqRel) {
        return None;
    }
    Some(std::mem::take(&mut *LAST.lock().unwrap_or_else(PoisonError::into_inner)))
}
