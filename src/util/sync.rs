//! Recover process-local cache and queue locks after a worker panics.

use std::sync::{LockResult, PoisonError};

/// Keeps the guarded value available after poisoning, as with a non-poisoning lock.
/// Callers must still enforce their own data invariants; this does not roll back
/// a partially completed operation.
pub(crate) trait RecoverLock<T> {
    /// Returns the guard, including the inner guard of a poisoned lock.
    fn recover(self) -> T;
}

impl<T> RecoverLock<T> for LockResult<T> {
    fn recover(self) -> T {
        self.unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, RwLock};

    #[test]
    fn poisoned_mutex_remains_usable() {
        let value = Mutex::new(Vec::new());
        let _panic = std::panic::catch_unwind(|| {
            value.lock().unwrap().push(1);
            let _guard = value.lock().unwrap();
            panic!("worker failed");
        });
        assert!(value.is_poisoned());
        value.lock().recover().push(2);
        assert_eq!(*value.lock().recover(), [1, 2]);
    }

    #[test]
    fn poisoned_rwlock_allows_reads_and_writes() {
        let value = RwLock::new(0);
        let _panic = std::panic::catch_unwind(|| {
            let mut guard = value.write().unwrap();
            *guard = 1;
            panic!("worker failed");
        });
        assert_eq!(*value.read().recover(), 1);
        *value.write().recover() = 2;
        assert_eq!(*value.read().recover(), 2);
    }
}
