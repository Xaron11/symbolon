//! Where streamed updates go: a Tauri channel in the app, a collecting sink in tests.

use std::sync::{Mutex, MutexGuard, PoisonError};

use tauri::ipc::{Channel, IpcResponse};

/// Receives updates; `false` means the receiver is gone and the sender should drop it.
pub(crate) trait Sink<T>: Send + Sync {
    fn send(&self, value: T) -> bool;
}

impl<T: IpcResponse + Send + Sync> Sink<T> for Channel<T> {
    fn send(&self, value: T) -> bool {
        Channel::send(self, value).is_ok()
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The receivers of one running piece of work and the last update they were sent, so that a
/// window that returns can follow it.
pub(crate) struct Feed<T>(Mutex<Watchers<T>>);

struct Watchers<T> {
    sinks: Vec<Box<dyn Sink<T>>>,
    latest: Option<T>,
}

impl<T: Clone> Feed<T> {
    pub(crate) fn new(sink: Box<dyn Sink<T>>) -> Self {
        Self(Mutex::new(Watchers {
            sinks: vec![sink],
            latest: None,
        }))
    }

    /// Sends `update` to every receiver and drops those that are gone.
    pub(crate) fn publish(&self, update: T) {
        let mut watchers = lock(&self.0);
        watchers.sinks.retain(|sink| sink.send(update.clone()));
        watchers.latest = Some(update);
    }

    /// Adds a receiver and sends it the latest update at once.
    pub(crate) fn attach(&self, sink: Box<dyn Sink<T>>) {
        let mut watchers = lock(&self.0);
        if watchers
            .latest
            .clone()
            .is_none_or(|latest| sink.send(latest))
        {
            watchers.sinks.push(sink);
        }
    }

    pub(crate) fn latest(&self) -> Option<T> {
        lock(&self.0).latest.clone()
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::sync::{Arc, Mutex, PoisonError};

    use super::Sink;

    /// Keeps everything sent to it; clones share the list.
    #[derive(Clone)]
    pub(crate) struct Collect<T>(Arc<Mutex<Vec<T>>>);

    impl<T> Default for Collect<T> {
        fn default() -> Self {
            Self(Arc::new(Mutex::new(Vec::new())))
        }
    }

    impl<T: Clone> Collect<T> {
        pub(crate) fn all(&self) -> Vec<T> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    impl<T: Send> Sink<T> for Collect<T> {
        fn send(&self, value: T) -> bool {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(value);
            true
        }
    }

    /// A receiver that is already gone.
    pub(crate) struct Gone;

    impl<T> Sink<T> for Gone {
        fn send(&self, _: T) -> bool {
            false
        }
    }
}
