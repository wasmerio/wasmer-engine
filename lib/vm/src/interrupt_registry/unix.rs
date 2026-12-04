use std::sync::{
    Arc, LazyLock, OnceLock, Weak,
    atomic::{AtomicPtr, AtomicUsize, Ordering},
};

use memmap2::{MmapMut, MmapRaw};
use parking_lot::Mutex;
use region::Protection;

use super::*;
use crate::{StoreObjects, Waiter};

/// A stable poll address shared by all the instances in one store.
#[derive(Debug, Default)]
pub(crate) struct InterruptPage(OnceLock<Result<MmapRaw, String>>);

impl InterruptPage {
    fn mapping(&self) -> Result<&MmapRaw, &str> {
        self.0
            .get_or_init(|| {
                MmapMut::map_anon(region::page::size())
                    .and_then(MmapMut::make_read_only)
                    // Use the raw form so no slice is made while access is revoked.
                    .map(MmapRaw::from)
                    .map_err(|err| err.to_string())
            })
            .as_ref()
            .map_err(String::as_str)
    }

    pub(crate) fn as_ptr(&self) -> Result<*const u8, &str> {
        self.mapping().map(MmapRaw::as_ptr)
    }

    fn matches(&self, addr: usize) -> bool {
        matches!(self.0.get(), Some(Ok(page)) if page.as_ptr() as usize == addr)
    }

    fn protect(page: &MmapRaw, protection: Protection) -> Result<(), region::Error> {
        // The mapping is exclusively for generated polls. No Rust references
        // into it exist and the OS coordinates protection changes with readers.
        unsafe { region::protect(page.as_ptr(), page.len(), protection) }
    }

    fn set_readable(&self, readable: bool) -> Result<(), InterruptError> {
        // Only instantiation can allocate the page. Without one, we still
        // interrupt at host boundaries and wake suspended calls.
        let Some(Ok(page)) = self.0.get() else {
            return Ok(());
        };
        let protection = if readable {
            Protection::READ
        } else {
            Protection::NONE
        };
        Self::protect(page, protection)
            .map_err(|err| InterruptError::PageProtection(err.to_string()))
    }
}

/// The interrupt bit of [`InterruptState::entries`].
const INTERRUPTED: usize = 1;
/// One installed entry in [`InterruptState::entries`].
const ENTRY: usize = 2;

/// The interrupt state of one store.
///
/// Installations and uninstallations happen only on the thread that holds the
/// store, so the hot path is one atomic update of `entries`. An interrupt may
/// come from any thread: it and every other cold path take `slow`.
#[derive(Debug, Default)]
struct InterruptState {
    /// The installed entries, including those on suspended activations, times
    /// [`ENTRY`], or'ed with [`INTERRUPTED`].
    entries: AtomicUsize,
    /// The lifetime token of the thread that installed last, as a pointer to
    /// compare with. The `Weak` in `slow` keeps its allocation alive.
    owner: AtomicPtr<()>,
    slow: Mutex<SlowState>,
    page: InterruptPage,
    /// The `memory.atomic.wait` currently blocking the store, if any. A store
    /// runs on one thread and a wait cannot suspend, so there is at most one.
    waiter: Mutex<Option<Arc<Waiter>>>,
}

#[derive(Debug, Default)]
struct SlowState {
    /// A forgotten call can outlive its thread but cannot resume once it exits.
    thread: Weak<()>,
    /// The store is gone: no entry can be interrupted any more.
    released: bool,
    /// The page is in [`PROTECTED_PAGES`].
    registered: bool,
}

impl InterruptState {
    fn is_interrupted(&self) -> bool {
        let entries = self.entries.load(Ordering::SeqCst);
        entries & INTERRUPTED != 0 && entries >= ENTRY
    }

    /// Restore the page once no entry can observe the interrupt, and clear the
    /// interrupt. Called with `slow` held.
    fn clear_interrupt(self: &Arc<Self>, slow: &mut SlowState) -> Result<(), InterruptError> {
        self.page.set_readable(true)?;
        if slow.registered {
            unregister_page(self);
            slow.registered = false;
        }
        self.entries.fetch_and(!INTERRUPTED, Ordering::SeqCst);
        Ok(())
    }

    /// Record the thread that runs the store's entries. `None` for a thread
    /// that is exiting, whose entries cannot be interrupted.
    #[cold]
    fn set_owner(&self, thread: Option<&Arc<()>>) {
        let mut slow = self.slow.lock();
        slow.thread = thread.map_or_else(Weak::new, Arc::downgrade);
        self.owner.store(
            thread.map_or(std::ptr::null_mut(), |t| Arc::as_ptr(t).cast_mut()),
            Ordering::Relaxed,
        );
    }

    /// An entry found the store interrupted: it may enter only if no other
    /// entry remains to observe the interrupt.
    #[cold]
    fn install_interrupted(self: &Arc<Self>) -> Result<(), InstallError> {
        let mut slow = self.slow.lock();
        // A failed restore on exit leaves the store interrupted. Retry only
        // when there are no remaining entries to observe the interrupt.
        let entries = self.entries.load(Ordering::SeqCst);
        if entries & INTERRUPTED == 0
            || (entries < 2 * ENTRY && self.clear_interrupt(&mut slow).is_ok())
        {
            return Ok(());
        }
        drop(slow);
        // Not an installation. If this was the last one counted, the next
        // entry restores the page.
        self.entries.fetch_sub(ENTRY, Ordering::SeqCst);
        Err(InstallError::AlreadyInterrupted)
    }

    #[cold]
    fn uninstall_interrupted(self: &Arc<Self>) {
        let mut slow = self.slow.lock();
        if self.entries.load(Ordering::SeqCst) == INTERRUPTED {
            // On failure the store stays interrupted, and the next entry
            // retries.
            let _ = self.clear_interrupt(&mut slow);
        }
    }
}

/// Pages that an interrupt has protected, to tell their faults from others.
/// Only interrupts and their restoration change it.
static PROTECTED_PAGES: LazyLock<Mutex<Vec<Weak<InterruptState>>>> =
    LazyLock::new(Default::default);

fn register_page(state: &Arc<InterruptState>) {
    let mut pages = PROTECTED_PAGES.lock();
    pages.retain(|page| page.strong_count() != 0);
    pages.push(Arc::downgrade(state));
}

fn unregister_page(state: &Arc<InterruptState>) {
    PROTECTED_PAGES.lock().retain(|page| {
        page.strong_count() != 0 && !std::ptr::eq(page.as_ptr(), Arc::as_ptr(state))
    });
}

thread_local! {
    static THREAD_LIFETIME: Arc<()> = Arc::new(());
}

/// The interrupt state that a [`StoreObjects`] owns. Dropping it with the
/// store releases what forgotten calls left installed.
#[derive(Debug, Default)]
pub struct StoreInterrupts(Arc<InterruptState>);

impl StoreInterrupts {
    pub(crate) fn page(&self) -> &InterruptPage {
        &self.0.page
    }

    /// A handle that can interrupt the store from any thread.
    pub fn handle(&self) -> InterruptHandle {
        InterruptHandle(self.0.clone())
    }
}

impl Drop for StoreInterrupts {
    fn drop(&mut self) {
        let mut slow = self.0.slow.lock();
        slow.released = true;
        if slow.registered {
            unregister_page(&self.0);
            slow.registered = false;
        }
    }
}

/// Interrupts a store from any thread. See [`StoreObjects::interrupt_handle`].
#[derive(Debug, Clone)]
pub struct InterruptHandle(Arc<InterruptState>);

impl InterruptHandle {
    /// Request an interrupt for all installed entries, and wake a blocking
    /// `memory.atomic.wait`. New entries are also refused until the last
    /// installed entry exits.
    pub fn interrupt(&self) -> Result<(), InterruptError> {
        let state = &self.0;
        let mut slow = state.slow.lock();
        let entries = state.entries.load(Ordering::SeqCst);
        if slow.released || entries < ENTRY || slow.thread.strong_count() == 0 {
            return Err(InterruptError::StoreNotRunning);
        }
        if entries & INTERRUPTED == 0 {
            state.page.set_readable(false)?;
            if !slow.registered && state.page.0.get().is_some() {
                register_page(state);
                slow.registered = true;
            }
            // If the last entry exits in the meantime, it does not restore
            // the page; the next entry does.
            state.entries.fetch_or(INTERRUPTED, Ordering::SeqCst);
        }
        drop(slow);
        // A blocking `memory.atomic.wait` never reaches a poll, so wake it
        // here, after the flag is set (see `register_waiter`).
        if let Some(waiter) = state.waiter.lock().as_ref() {
            waiter.interrupt();
        }
        Ok(())
    }

    /// Whether the store is currently interrupted.
    pub fn is_interrupted(&self) -> bool {
        self.0.is_interrupted()
    }
}

/// Clears the store's waiter when the wait ends.
pub struct WaitRegistration {
    state: Arc<InterruptState>,
}

impl Drop for WaitRegistration {
    fn drop(&mut self) {
        self.state.waiter.lock().take();
    }
}

/// Publish `waiter` so that an interrupt can wake it.
///
/// If the store is already interrupted, the waiter is interrupted right away
/// and its wait ends without sleeping.
pub fn register_waiter(objects: &StoreObjects, waiter: &Arc<Waiter>) -> WaitRegistration {
    let state = objects.interrupts().0.clone();
    *state.waiter.lock() = Some(Arc::clone(waiter));
    // An interrupt sets the flag before it locks the slot, and we read the
    // flag after we unlock it: either we see the flag here or the interrupt
    // sees our waiter.
    if state.is_interrupted() {
        waiter.interrupt();
    }
    WaitRegistration { state }
}

/// Uninstalls interrupt state when dropped
pub struct InterruptInstallGuard {
    state: Arc<InterruptState>,
}

impl InterruptInstallGuard {
    /// Whether the store of this entry is currently interrupted.
    pub fn is_interrupted(&self) -> bool {
        self.state.is_interrupted()
    }
}

impl Drop for InterruptInstallGuard {
    #[inline]
    fn drop(&mut self) {
        let previous = self.state.entries.fetch_sub(ENTRY, Ordering::SeqCst);
        if previous == ENTRY | INTERRUPTED {
            self.state.uninstall_interrupted();
        }
    }
}

/// Register a store entry unless the store is already interrupted.
#[inline]
pub fn install(objects: &StoreObjects) -> Result<InterruptInstallGuard, InstallError> {
    let state = &objects.interrupts().0;
    // The `Weak` in the state keeps the owner's token allocated, so its
    // address is not reused by another thread while it is recorded.
    let owner = state.owner.load(Ordering::Relaxed);
    let same = THREAD_LIFETIME.try_with(|thread| {
        let same = std::ptr::eq(owner, Arc::as_ptr(thread));
        if !same {
            state.set_owner(Some(thread));
        }
    });
    // A thread that is exiting has no token: its entries are not
    // interruptible, as if it were gone.
    if same.is_err() && !owner.is_null() {
        state.set_owner(None);
    }
    let previous = state.entries.fetch_add(ENTRY, Ordering::SeqCst);
    if previous & INTERRUPTED != 0 {
        state.install_interrupted()?;
    }
    Ok(InterruptInstallGuard {
        state: state.clone(),
    })
}

/// Whether the store is currently interrupted.
#[inline]
pub fn is_interrupted(objects: &StoreObjects) -> bool {
    objects.interrupts().0.is_interrupted()
}

/// Match the byte read by a poll only after execution has left the signal
/// handler. The call's installation guard still keeps its page protected.
pub(crate) fn is_interrupt_fault(addr: usize) -> bool {
    THREAD_LIFETIME
        .try_with(|thread| {
            // The faulting call's guard keeps its state alive. Others are
            // only compared, and dropped once the lock is released.
            let states: Vec<_> = PROTECTED_PAGES
                .lock()
                .iter()
                .filter_map(Weak::upgrade)
                .collect();
            states.iter().any(|state| {
                state.is_interrupted()
                    && std::ptr::eq(state.owner.load(Ordering::Relaxed), Arc::as_ptr(thread))
                    && state.page.matches(addr)
            })
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupt_without_polls_does_not_map_a_page() {
        let objects = StoreObjects::default();
        let handle = objects.interrupt_handle();
        assert!(objects.interrupt_page_addr(false).unwrap().is_null());
        {
            let _guard = install(&objects).unwrap();
            handle.interrupt().unwrap();
            assert!(is_interrupted(&objects));
        }
        assert!(objects.interrupts().page().0.get().is_none());
        assert!(!is_interrupted(&objects));

        let addr = objects.interrupt_page_addr(true).unwrap();
        assert!(!addr.is_null());
        assert_eq!(addr, objects.interrupt_page_addr(true).unwrap());
        assert!(objects.interrupt_page_addr(false).unwrap().is_null());
    }
}
