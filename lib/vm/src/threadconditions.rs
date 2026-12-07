use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

use dashmap::DashMap;
use fnv::FnvBuildHasher;
use parking_lot::{Condvar, Mutex};
use thiserror::Error;

/// Error that can occur during wait/notify calls.
// Non-exhaustive to allow for future variants without breaking changes!
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum WaiterError {
    /// Wait/Notify is not implemented for this memory
    Unimplemented,
    /// To many waiter for an address
    TooManyWaiters,
    /// Atomic operations are disabled.
    AtomicsDisabled,
    /// The wait was interrupted through [`Waiter::interrupt`].
    Interrupted,
    /// The address is out of bounds, or not aligned to the size of the value.
    InvalidAddress,
}

impl std::fmt::Display for WaiterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "WaiterError")
    }
}

/// Expected value for atomic waits
pub enum ExpectedValue {
    /// No expected value; this is used for native waits only.
    None,

    /// 32-bit expected value
    U32(u32),

    /// 64-bit expected value
    U64(u64),
}

/// A location in memory for a Waiter
#[derive(Clone, Copy, Debug)]
pub struct NotifyLocation {
    /// The address of the Waiter location
    pub address: u32,
    /// The base of the memory this address is relative to
    pub memory_base: *mut u8,
}

/// Lifecycle of one `memory.atomic.wait`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaiterState {
    Sleeping,
    Woken,
    Interrupted,
    /// The waiter has read its result and its entry can be pruned.
    Finished,
}

/// One blocked `memory.atomic.wait` call.
///
/// A fresh waiter is created for every wait so that it can be published for
/// an interrupter before it is registered for an address.
#[derive(Debug)]
pub struct Waiter {
    state: Mutex<WaiterState>,
    condvar: Condvar,
}

impl Default for Waiter {
    fn default() -> Self {
        Self::new()
    }
}

impl Waiter {
    /// Create a waiter that has not been claimed yet.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(WaiterState::Sleeping),
            condvar: Condvar::new(),
        }
    }

    /// Move a sleeping waiter to `to` and wake it. Returns whether this call
    /// claimed the waiter.
    fn claim(&self, to: WaiterState) -> bool {
        let mut state = self.state.lock();
        if *state != WaiterState::Sleeping {
            return false;
        }
        *state = to;
        self.condvar.notify_one();
        true
    }

    /// Make the wait fail with [`WaiterError::Interrupted`], unless it was
    /// already notified or has timed out. Works before the wait starts, too.
    pub fn interrupt(&self) -> bool {
        self.claim(WaiterState::Interrupted)
    }

    fn is_finished(&self) -> bool {
        *self.state.lock() == WaiterState::Finished
    }
}

#[derive(Debug, Default)]
struct NotifyMap {
    /// If set to true, all waits will fail with an error.
    closed: AtomicBool,

    /// The waiters of each address, oldest first. Locking order is always the
    /// map key first, then a waiter's state. Waiters prune their own entry
    /// after they finish, and the last one removes the key.
    map: DashMap<u32, Vec<Arc<Waiter>>, FnvBuildHasher>,
}

/// HashMap of Waiters for the Thread/Notify opcodes
#[derive(Debug)]
pub struct ThreadConditions {
    inner: Arc<NotifyMap>, // The Hasmap with the Notify for the Notify/wait opcodes
}

impl Clone for ThreadConditions {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl ThreadConditions {
    /// Create a new ThreadConditions
    pub fn new() -> Self {
        Self {
            inner: Arc::new(NotifyMap::default()),
        }
    }

    // To implement Wait / Notify, a HashMap, behind a mutex, will be used
    // to track the address of waiter. The key of the hashmap is based on the memory.
    // The actual waiting is implemented with a Condvar + Mutex pair per waiter. The
    // waiters of an address are stored in a Vec in the hashmap, and finished waiters
    // are pruned, together with the map key once the Vec is empty.

    /// Add current thread to the waiter hash
    ///
    /// `waiter` must be fresh; it can be interrupted through
    /// [`Waiter::interrupt`] from another thread at any time.
    ///
    /// # Safety
    /// If `expected` is [`ExpectedValue::None`], no safety requirements.
    /// The notify location must have a valid base address that belongs to a memory,
    /// and the address must be a valid offset within that memory. The offset also
    /// must be properly aligned for the expected value type; either 4-byte aligned for
    /// [`ExpectedValue::U32`] or 8-byte aligned for [`ExpectedValue::U64`].
    pub unsafe fn do_wait(
        &mut self,
        dst: NotifyLocation,
        expected: ExpectedValue,
        timeout: Option<Duration>,
        waiter: &Arc<Waiter>,
    ) -> Result<u32, WaiterError> {
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(WaiterError::AtomicsDisabled);
        }

        if self.inner.map.len() as u64 >= 1u64 << 32 {
            return Err(WaiterError::TooManyWaiters);
        }

        // Step 1: lock the map key, so we know no one else can notify the
        // waiters of this address while we check the value and register.
        let mut entry = self.inner.map.entry(dst.address).or_default();

        // Once we lock the map key, we can check the expected value. A notifying
        // thread will have written an updated value to the address *before*
        // doing the notify call, and the call has to acquire the same lock we're
        // holding. This means we can't miss an update to the expected value that
        // would prevent us from sleeping.
        // This logic mirrors how the linux kernel's futex syscall works, so see
        // the documentation on that if I made zero sense here.

        // Safety: the function's safety contract ensures that the memory location is valid
        // and can be dereferenced.
        let should_sleep = match expected {
            ExpectedValue::None => true,
            ExpectedValue::U32(expected_val) => unsafe {
                let src = dst.memory_base.offset(dst.address as isize) as *mut u32;
                let read_val = AtomicU32::from_ptr(src).load(Ordering::Acquire);
                read_val == expected_val
            },
            ExpectedValue::U64(expected_val) => unsafe {
                let src = dst.memory_base.offset(dst.address as isize) as *mut u64;
                let read_val = AtomicU64::from_ptr(src).load(Ordering::Acquire);
                read_val == expected_val
            },
        };

        // Step 2: lock the waiter's mutex while still holding the map lock, so
        // nobody can claim the waiter before it sleeps on the condvar.
        let mut state = waiter.state.lock();
        let outcome = if !should_sleep {
            drop(entry);
            None
        } else if *state != WaiterState::Sleeping {
            // Interrupted before it could be registered.
            drop(entry);
            Some(*state)
        } else {
            entry.push(Arc::clone(waiter));
            // Step 3: unlock the map key, we don't need it anymore. A notifier
            // must lock our mutex, so it cannot claim us before we wait on the
            // condvar, which releases the mutex while sleeping.
            drop(entry);
            while *state == WaiterState::Sleeping {
                match timeout {
                    Some(timeout) => {
                        if waiter.condvar.wait_for(&mut state, timeout).timed_out() {
                            break; // timeout
                        }
                    }
                    None => waiter.condvar.wait(&mut state),
                }
            }
            Some(*state)
        };
        *state = WaiterState::Finished;

        // Note we use two sets of locks; one for the map itself, and one per
        // waiter. Locking order must stay consistent at all times: map
        // first, then mutex. So we have to drop the mutex guard here and then
        // reacquire it after locking the map key to avoid deadlocks.
        drop(state);

        // No more waiters, remove the map entry. This also removes the key
        // created above for a value mismatch.
        self.prune(dst.address);

        match outcome {
            None => Ok(1), // value mismatch
            Some(WaiterState::Interrupted) => Err(WaiterError::Interrupted),
            Some(_) if self.inner.closed.load(Ordering::Acquire) => {
                Err(WaiterError::AtomicsDisabled)
            }
            Some(WaiterState::Woken) => Ok(0), // notified
            Some(_) => Ok(2),                  // timeout
        }
    }

    /// Remove finished waiters of `address`, and the key once it has none.
    fn prune(&self, address: u32) {
        if let dashmap::Entry::Occupied(mut entry) = self.inner.map.entry(address) {
            entry.get_mut().retain(|waiter| !waiter.is_finished());
            if entry.get().is_empty() {
                entry.remove();
            }
        }
    }

    /// Notify waiters from the wait list
    pub fn do_notify(&mut self, dst: u32, count: u32) -> u32 {
        let Some(waiters) = self.inner.map.get(&dst) else {
            return 0;
        };
        let mut count_token = 0u32;
        for waiter in waiters.iter() {
            if count_token == count {
                break;
            }
            if waiter.claim(WaiterState::Woken) {
                count_token += 1;
            }
        }
        count_token
    }

    /// Wake all the waiters.
    ///
    /// Useful on shutdown to resume execution in all waiters.
    pub fn wake_all_atomic_waiters(&self) {
        for waiters in self.inner.map.iter() {
            for waiter in waiters.iter() {
                waiter.claim(WaiterState::Woken);
            }
        }
    }

    /// Disable the use of atomics, leading to all atomic waits failing with
    /// an error, which leads to a Webassembly trap.
    ///
    /// NOTE: will also wake up all current waiters.
    ///
    /// Useful for force-closing instances that keep waiting on atomics.
    pub fn disable_atomics(&self) {
        self.inner.closed.store(true, Ordering::Release);
        self.wake_all_atomic_waiters();
    }

    /// Get a weak handle to this `ThreadConditions` instance.
    ///
    /// See [`ThreadConditionsHandle`] for more information.
    pub fn downgrade(&self) -> ThreadConditionsHandle {
        ThreadConditionsHandle {
            inner: Arc::downgrade(&self.inner),
        }
    }
}

/// A weak handle to a `ThreadConditions` instance, which does not prolong its
/// lifetime.
///
/// Internally holds a [`std::sync::Weak`] pointer.
pub struct ThreadConditionsHandle {
    inner: std::sync::Weak<NotifyMap>,
}

impl ThreadConditionsHandle {
    /// Attempt to upgrade this handle to a strong reference.
    ///
    /// Returns `None` if the original `ThreadConditions` instance has been dropped.
    pub fn upgrade(&self) -> Option<ThreadConditions> {
        self.inner.upgrade().map(|inner| ThreadConditions { inner })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn threadconditions_notify_nowaiters() {
        let mut conditions = ThreadConditions::new();
        let ret = conditions.do_notify(0, 1);
        assert_eq!(ret, 0);
    }

    #[test]
    fn threadconditions_notify_1waiter() {
        let mut conditions = ThreadConditions::new();
        let mut threadcond = conditions.clone();

        thread::spawn(move || {
            let dst = NotifyLocation {
                address: 0,
                memory_base: std::ptr::null_mut(),
            };
            let ret = unsafe {
                threadcond.do_wait(dst, ExpectedValue::None, None, &Arc::new(Waiter::new()))
            }
            .unwrap();
            assert_eq!(ret, 0);
        });
        thread::sleep(Duration::from_millis(10));
        let ret = conditions.do_notify(0, 1);
        assert_eq!(ret, 1);
    }

    #[test]
    fn threadconditions_notify_waiter_timeout() {
        let mut conditions = ThreadConditions::new();
        let mut threadcond = conditions.clone();

        thread::spawn(move || {
            let dst = NotifyLocation {
                address: 0,
                memory_base: std::ptr::null_mut(),
            };
            let ret = unsafe {
                threadcond
                    .do_wait(
                        dst,
                        ExpectedValue::None,
                        Some(Duration::from_millis(1)),
                        &Arc::new(Waiter::new()),
                    )
                    .unwrap()
            };
            assert_eq!(ret, 2);
        });
        thread::sleep(Duration::from_millis(50));
        let ret = conditions.do_notify(0, 1);
        assert_eq!(ret, 0);
    }

    #[test]
    fn threadconditions_notify_waiter_mismatch() {
        let mut conditions = ThreadConditions::new();
        let mut threadcond = conditions.clone();

        thread::spawn(move || {
            let dst = NotifyLocation {
                address: 8,
                memory_base: std::ptr::null_mut(),
            };
            let ret = unsafe {
                threadcond
                    .do_wait(
                        dst,
                        ExpectedValue::None,
                        Some(Duration::from_millis(10)),
                        &Arc::new(Waiter::new()),
                    )
                    .unwrap()
            };
            assert_eq!(ret, 2);
        });
        thread::sleep(Duration::from_millis(1));
        let ret = conditions.do_notify(0, 1);
        assert_eq!(ret, 0);
        thread::sleep(Duration::from_millis(100));
    }

    #[test]
    fn threadconditions_notify_2waiters() {
        let mut conditions = ThreadConditions::new();
        let mut threadcond = conditions.clone();
        let mut threadcond2 = conditions.clone();

        thread::spawn(move || {
            let dst = NotifyLocation {
                address: 0,
                memory_base: std::ptr::null_mut(),
            };
            let ret = unsafe {
                threadcond
                    .do_wait(dst, ExpectedValue::None, None, &Arc::new(Waiter::new()))
                    .unwrap()
            };
            assert_eq!(ret, 0);
        });
        thread::spawn(move || {
            let dst = NotifyLocation {
                address: 0,
                memory_base: std::ptr::null_mut(),
            };
            let ret = unsafe {
                threadcond2
                    .do_wait(dst, ExpectedValue::None, None, &Arc::new(Waiter::new()))
                    .unwrap()
            };
            assert_eq!(ret, 0);
        });
        thread::sleep(Duration::from_millis(20));
        let ret = conditions.do_notify(0, 5);
        assert_eq!(ret, 2);
    }

    #[test]
    fn threadconditions_value_mismatch() {
        let mut conditions = ThreadConditions::new();
        let mut data: u32 = 42;
        let dst = NotifyLocation {
            address: 0,
            memory_base: (&mut data as *mut u32) as *mut u8,
        };
        let ret = unsafe {
            conditions
                .do_wait(
                    dst,
                    ExpectedValue::U32(85),
                    Some(Duration::from_millis(10)),
                    &Arc::new(Waiter::new()),
                )
                .unwrap()
        };
        assert_eq!(ret, 1);
        assert!(conditions.inner.map.is_empty());
    }
}
