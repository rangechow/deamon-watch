//! Tests use the real machine/container lease and serialize, rather than introducing a
//! production environment variable that could bypass the single-manager guarantee.
#![allow(dead_code)]

use std::cell::RefCell;
use std::rc::{Rc, Weak};

thread_local! {
    static HELD: RefCell<Weak<dw::platform::FileLock>> = const { RefCell::new(Weak::new()) };
}

pub struct SerialGuard(Rc<dw::platform::FileLock>);

impl Drop for SerialGuard {
    fn drop(&mut self) {
        if Rc::strong_count(&self.0) != 1 {
            return;
        }
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while matches!(dw::platform::domain_owner(), Ok(dw::platform::DomainOwner::Busy(_))) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

pub fn serial() -> SerialGuard {
    HELD.with(|held| {
        if let Some(lock) = held.borrow().upgrade() {
            return SerialGuard(lock);
        }
        let path = std::path::Path::new("/tmp/deamon-watch-integration-tests.lock");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(600);
        loop {
            if let Some(lock) = dw::platform::FileLock::try_acquire(path).expect("test serialization lock") {
                let lock = Rc::new(lock);
                *held.borrow_mut() = Rc::downgrade(&lock);
                return SerialGuard(lock);
            }
            assert!(std::time::Instant::now() < until, "another integration test did not release its lock");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    })
}
