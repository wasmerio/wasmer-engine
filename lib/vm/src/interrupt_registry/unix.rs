use std::sync::{Arc, LazyLock, OnceLock, Weak};

use dashmap::{DashMap, Entry};
use memmap2::{MmapMut, MmapRaw};
use parking_lot::Mutex;
use region::Protection;
use wasmer_types::StoreId;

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

/// The `memory.atomic.wait` currently blocking a store, if any. A store runs
/// on one thread and a wait cannot suspend, so there is at most one.
#[derive(Debug, Default)]
pub(crate) struct WaiterSlot(Mutex<Option<Arc<Waiter>>>);

/// Clears the store's [`WaiterSlot`] when the wait ends.
pub struct WaitRegistration {
    slot: Arc<WaiterSlot>,
}

impl Drop for WaitRegistration {
    fn drop(&mut self) {
        self.slot.0.lock().take();
    }
}

/// Publish `waiter` so that [`interrupt`] can wake it.
///
/// If the store is already interrupted, the waiter is interrupted right away
/// and its wait ends without sleeping.
pub fn register_waiter(objects: &StoreObjects, waiter: &Arc<Waiter>) -> WaitRegistration {
    let slot = objects.interrupt_waiter.clone();
    *slot.0.lock() = Some(Arc::clone(waiter));
    // `interrupt` sets the flag before it reads the slot, and we read the flag
    // after we fill it. The store's state lock orders the flag accesses, so
    // either we see the flag here or `interrupt` sees our waiter. Don't hold
    // the slot lock here: `interrupt` takes it while holding the state lock.
    if is_interrupted(objects.id()) {
        waiter.interrupt();
    }
    WaitRegistration { slot }
}

struct StoreInterruptState {
    /// A forgotten call can outlive its thread but cannot resume once it exits.
    thread: Weak<()>,
    page: Arc<InterruptPage>,
    waiter: Arc<WaiterSlot>,
    interrupted: bool,
    /// Includes entries on suspended activations.
    installations: usize,
}

static STORE_INTERRUPT_STATE: LazyLock<DashMap<StoreId, StoreInterruptState>> =
    LazyLock::new(Default::default);

thread_local! {
    static THREAD_LIFETIME: Arc<()> = Arc::new(());
}

/// Register a store entry unless the store is already interrupted.
pub fn install(objects: &StoreObjects) -> Result<InterruptInstallGuard, InstallError> {
    let store_id = objects.id();
    let mut state = STORE_INTERRUPT_STATE
        .entry(store_id)
        .or_insert_with(|| StoreInterruptState {
            thread: THREAD_LIFETIME.with(Arc::downgrade),
            page: objects.interrupt_page.clone(),
            waiter: objects.interrupt_waiter.clone(),
            interrupted: false,
            installations: 0,
        });
    if state.interrupted {
        // A failed restore on exit leaves the store interrupted. Retry only
        // when there are no remaining entries to observe the interrupt.
        if state.installations != 0 || state.page.set_readable(true).is_err() {
            return Err(InstallError::AlreadyInterrupted);
        }
        state.thread = THREAD_LIFETIME.with(Arc::downgrade);
        state.interrupted = false;
    }
    state.installations += 1;
    Ok(InterruptInstallGuard { store_id })
}

pub(super) fn uninstall(store_id: StoreId) {
    if let Entry::Occupied(mut state) = STORE_INTERRUPT_STATE.entry(store_id) {
        let running = state.get_mut();
        running.installations -= 1;
        if running.installations == 0
            && (!running.interrupted || running.page.set_readable(true).is_ok())
        {
            state.remove();
        }
    }
}

/// Remove registrations left by forgotten calls when their store is dropped.
pub fn release_store(store_id: StoreId) {
    STORE_INTERRUPT_STATE.remove(&store_id);
}

/// Request an interrupt for all installed entries, and wake a blocking
/// `memory.atomic.wait`. New entries are also refused until the last installed
/// entry exits.
pub fn interrupt(store_id: StoreId) -> Result<(), InterruptError> {
    let mut state = STORE_INTERRUPT_STATE
        .get_mut(&store_id)
        .ok_or(InterruptError::StoreNotRunning)?;
    if state.installations == 0 || state.thread.strong_count() == 0 {
        return Err(InterruptError::StoreNotRunning);
    }
    if !state.interrupted {
        state.page.set_readable(false)?;
        state.interrupted = true;
    }
    // A blocking `memory.atomic.wait` never reaches a poll, so wake it here.
    if let Some(waiter) = state.waiter.0.lock().as_ref() {
        waiter.interrupt();
    }
    Ok(())
}

/// Whether the store is currently interrupted.
pub fn is_interrupted(store_id: StoreId) -> bool {
    STORE_INTERRUPT_STATE
        .get(&store_id)
        .is_some_and(|state| state.interrupted && state.installations != 0)
}

/// Match the byte read by a poll only after execution has left the signal
/// handler. The call's installation guard still keeps its page protected.
pub(crate) fn is_interrupt_fault(addr: usize) -> bool {
    THREAD_LIFETIME
        .try_with(|thread| {
            STORE_INTERRUPT_STATE.iter().any(|state| {
                state.interrupted
                    && state.installations != 0
                    && std::ptr::eq(state.thread.as_ptr(), Arc::as_ptr(thread))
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
        assert!(objects.interrupt_page_addr(false).unwrap().is_null());
        {
            let _guard = install(&objects).unwrap();
            interrupt(objects.id()).unwrap();
            assert!(is_interrupted(objects.id()));
        }
        assert!(objects.interrupt_page.0.get().is_none());
        assert!(!is_interrupted(objects.id()));

        let addr = objects.interrupt_page_addr(true).unwrap();
        assert!(!addr.is_null());
        assert_eq!(addr, objects.interrupt_page_addr(true).unwrap());
        assert!(objects.interrupt_page_addr(false).unwrap().is_null());
    }
}
