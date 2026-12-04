use std::{sync::Arc, time::Duration};

use crate::{
    AsStoreMut, AsStoreRef, Memory, MemoryError,
    error::AtomicsError,
    location::{MemoryLocation, SharedMemoryOps},
    vm::VMSharedMemory,
};

/// A detached handle to shared linear memory, attachable to multiple stores and threads.
///
/// This type never represents non-shared linear memory or an owned byte snapshot.
pub struct SharedMemory {
    pub(crate) memory: VMSharedMemory,
    ops: Option<Arc<dyn SharedMemoryOps + Send + Sync>>,
    /// On `sys`, the `LinearMemory` this memory was shared from, which may be
    /// an embedder's wrapper from its `Tunables`. [`SharedMemory::try_attach`]
    /// attaches it, not `memory`, so the wrapper sees growth in every store.
    #[cfg(feature = "sys")]
    native: Option<Arc<wasmer_vm::VMMemory>>,
}

/// Shared memory operations that do not hold the underlying memory alive.
///
/// This handle is intended for operations, such as waking atomic waiters, that
/// may be attempted after the original memory owner has started shutting down.
#[derive(Clone)]
pub struct MemoryOps {
    ops: Option<Arc<dyn SharedMemoryOps + Send + Sync>>,
}

impl std::fmt::Debug for SharedMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedMemory").finish()
    }
}

impl std::fmt::Debug for MemoryOps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryOps").finish()
    }
}

impl Clone for SharedMemory {
    fn clone(&self) -> Self {
        Self {
            memory: self.memory.clone(),
            ops: self.ops.clone(),
            #[cfg(feature = "sys")]
            native: self.native.clone(),
        }
    }
}

impl SharedMemory {
    /// Create a new shared memory.
    #[cfg(any(feature = "v8", feature = "js"))]
    pub(crate) fn new(memory: VMSharedMemory) -> Self {
        Self {
            memory,
            ops: None,
            #[cfg(feature = "sys")]
            native: None,
        }
    }

    /// Share `native`, a shared `sys` memory, keeping it whole so that
    /// attaching keeps a custom `LinearMemory` rather than the plain shared
    /// allocation it wraps.
    #[cfg(feature = "sys")]
    pub(crate) fn from_sys(native: wasmer_vm::VMMemory) -> Result<Self, MemoryError> {
        use wasmer_vm::LinearMemory as _;
        Ok(Self {
            memory: VMSharedMemory::Sys(native.as_shared()?),
            ops: native.thread_conditions().map(|conditions| {
                Arc::new(conditions.downgrade()) as Arc<dyn SharedMemoryOps + Send + Sync>
            }),
            native: Some(Arc::new(native)),
        })
    }

    /// Whether [`SharedMemory::try_attach`] accepts `store`.
    ///
    /// A memory can be attached to any store of the backend that created
    /// it, on any thread, and outlives the store that created it, whether it
    /// was created by the host (with [`Memory::new`]) or defined by a
    /// WebAssembly module.
    pub fn can_attach(&self, store: &impl AsStoreRef) -> bool {
        self.memory.is_for_store(&store.as_store_ref())
    }

    /// Attach this shared memory to the provided store.
    ///
    /// # Panics
    /// Panics where [`SharedMemory::try_attach`] fails.
    pub fn attach(self, store: &mut impl AsStoreMut) -> Memory {
        self.try_attach(store)
            .unwrap_or_else(|err| panic!("failed to attach shared memory: {err}"))
    }

    /// Attach this shared memory to the provided store.
    ///
    /// On the `js` backend this fails if the memory has not been delivered to
    /// the current worker (see `wasmer_engine::js::receive_shared_object_message`).
    /// On the `sys` backend this fails if a custom `LinearMemory` cannot be
    /// cloned for another attachment. Other backends always succeed.
    pub fn try_attach(self, store: &mut impl AsStoreMut) -> Result<Memory, MemoryError> {
        if !self.can_attach(store) {
            return Err(MemoryError::InvalidMemory {
                reason: "this shared memory cannot be attached to this store: it belongs to \
                         another backend"
                    .into(),
            });
        }
        #[cfg(feature = "sys")]
        if let Some(native) = self.native {
            // The last handle attaches its own memory; others attach a clone.
            let native = Arc::try_unwrap(native).or_else(|native| native.try_clone())?;
            return Ok(Memory::new_from_existing(
                store,
                crate::vm::VMMemory::Sys(native),
            ));
        }
        let memory = self.memory.try_into_vm_memory(store)?;
        Ok(Memory::new_from_existing(store, memory))
    }

    /// Create an operations handle that does not keep the underlying memory alive.
    pub fn ops(&self) -> MemoryOps {
        MemoryOps {
            ops: self.ops.clone(),
        }
    }

    #[inline]
    fn shared_ops(&self) -> Result<&(dyn SharedMemoryOps + Send + Sync), AtomicsError> {
        self.ops
            .as_ref()
            .map(|ops| ops.as_ref())
            .ok_or(AtomicsError::Unimplemented)
    }

    /// Notify up to `count` waiters waiting for the memory location.
    pub fn notify(&self, location: MemoryLocation, count: u32) -> Result<u32, AtomicsError> {
        self.shared_ops()?.notify(location, count)
    }

    /// Wait for the memory location to be notified.
    pub fn wait(
        &self,
        location: MemoryLocation,
        timeout: Option<std::time::Duration>,
    ) -> Result<u32, AtomicsError> {
        self.shared_ops()?.wait(location, timeout)
    }

    /// Wait for the memory location to be notified, if it holds `expected`,
    /// like `memory.atomic.wait32`.
    ///
    /// The value is compared atomically with registering the waiter, so a
    /// notify that follows a store of another value is never missed. Returns
    /// `0` when woken by a notify, `1` when the location does not hold
    /// `expected`, and `2` when the timeout elapsed.
    ///
    /// Fails with [`AtomicsError::InvalidAddress`] when the location is out
    /// of bounds or not 4-byte aligned.
    pub fn wait32(
        &self,
        location: MemoryLocation,
        expected: u32,
        timeout: Option<Duration>,
    ) -> Result<u32, AtomicsError> {
        self.memory
            .wait(location.address, WaitValue::U32(expected), timeout)
    }

    /// Like [`SharedMemory::wait32`], for a 64-bit value at an 8-byte
    /// aligned location, like `memory.atomic.wait64`.
    pub fn wait64(
        &self,
        location: MemoryLocation,
        expected: u64,
        timeout: Option<Duration>,
    ) -> Result<u32, AtomicsError> {
        self.memory
            .wait(location.address, WaitValue::U64(expected), timeout)
    }

    /// Disable atomics for this memory.
    ///
    /// All subsequent atomic wait calls will produce a trap.
    ///
    /// This can be used or forced shutdown of instances that continuously try
    /// to wait on atomics.
    ///
    /// NOTE: this operation might not be supported by all memory implementations.
    /// In that case, this function will return an error.
    pub fn disable_atomics(&self) -> Result<(), AtomicsError> {
        self.shared_ops()?.disable_atomics()
    }

    /// Wake up all atomic waiters.
    ///
    /// This can be used to force-resume waiting execution.
    ///
    /// NOTE: this operation might not be supported by all memory implementations.
    /// In that case, this function will return an error.
    pub fn wake_all_atomic_waiters(&self) -> Result<(), AtomicsError> {
        self.shared_ops()?.wake_all_atomic_waiters()
    }
}

/// The value [`SharedMemory::wait32`] and [`SharedMemory::wait64`] expect.
#[derive(Clone, Copy)]
pub(crate) enum WaitValue {
    U32(u32),
    U64(u64),
}

impl MemoryOps {
    #[inline]
    fn shared_ops(&self) -> Result<&(dyn SharedMemoryOps + Send + Sync), AtomicsError> {
        self.ops
            .as_ref()
            .map(|ops| ops.as_ref())
            .ok_or(AtomicsError::Unimplemented)
    }

    /// Notify up to `count` waiters waiting for the memory location.
    pub fn notify(&self, location: MemoryLocation, count: u32) -> Result<u32, AtomicsError> {
        self.shared_ops()?.notify(location, count)
    }

    /// Wait for the memory location to be notified.
    pub fn wait(
        &self,
        location: MemoryLocation,
        timeout: Option<std::time::Duration>,
    ) -> Result<u32, AtomicsError> {
        self.shared_ops()?.wait(location, timeout)
    }

    /// Disable atomics for this memory if it is still alive.
    ///
    /// All subsequent atomic wait calls will produce a trap.
    pub fn disable_atomics(&self) -> Result<(), AtomicsError> {
        self.shared_ops()?.disable_atomics()
    }

    /// Wake up all atomic waiters if the memory is still alive.
    pub fn wake_all_atomic_waiters(&self) -> Result<(), AtomicsError> {
        self.shared_ops()?.wake_all_atomic_waiters()
    }
}

impl From<SharedMemory> for MemoryOps {
    fn from(memory: SharedMemory) -> Self {
        memory.ops()
    }
}

#[cfg(test)]
mod tests {
    /// A custom memory, as an embedder's `Tunables` makes to account for
    /// memory, that counts the operations that must go through it.
    #[cfg(feature = "sys")]
    #[derive(Debug)]
    struct Counting {
        memory: wasmer_vm::VMSharedMemory,
        counts: std::sync::Arc<Counts>,
    }

    #[cfg(feature = "sys")]
    #[derive(Debug, Default)]
    struct Counts {
        clones: std::sync::atomic::AtomicUsize,
        copies: std::sync::atomic::AtomicUsize,
        grows: std::sync::atomic::AtomicUsize,
    }

    #[cfg(feature = "sys")]
    impl wasmer_vm::LinearMemory for Counting {
        fn ty(&self) -> wasmer_types::MemoryType {
            self.memory.ty()
        }
        fn size(&self) -> wasmer_types::Pages {
            self.memory.size()
        }
        fn style(&self) -> wasmer_types::MemoryStyle {
            self.memory.style()
        }
        fn grow(
            &mut self,
            delta: wasmer_types::Pages,
        ) -> Result<wasmer_types::Pages, wasmer_types::MemoryError> {
            self.counts
                .grows
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.memory.grow(delta)
        }
        fn vmmemory(&self) -> std::ptr::NonNull<wasmer_vm::VMMemoryDefinition> {
            self.memory.vmmemory()
        }
        fn try_clone(
            &self,
        ) -> Result<Box<dyn wasmer_vm::LinearMemory + Send + Sync>, wasmer_types::MemoryError>
        {
            self.counts
                .clones
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Box::new(Self {
                memory: self.memory.clone(),
                counts: self.counts.clone(),
            }))
        }
        fn copy(
            &self,
        ) -> Result<Box<dyn wasmer_vm::LinearMemory + Send + Sync>, wasmer_types::MemoryError>
        {
            self.counts
                .copies
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Box::new(Self {
                memory: self.memory.copy()?,
                counts: self.counts.clone(),
            }))
        }
        fn as_shared(&self) -> Result<wasmer_vm::VMSharedMemory, wasmer_types::MemoryError> {
            Ok(self.memory.clone())
        }
        fn thread_conditions(&self) -> Option<&wasmer_vm::ThreadConditions> {
            self.memory.thread_conditions()
        }
    }

    // `Memory::as_shared` and `Memory::copy` keep a custom memory, and
    // `SharedMemory::try_attach` reattaches it, instead of flattening it to the
    // plain shared allocation. Otherwise a memory shared with another store
    // (a thread) grows without the custom memory seeing it.
    #[cfg(feature = "sys")]
    #[test]
    fn shared_memory_keeps_a_custom_memory() {
        use crate::{Memory, Store};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use wasmer_types::{MemoryStyle, MemoryType};
        use wasmer_vm::LinearMemory as _;
        let count = |count: &AtomicUsize| count.load(Ordering::SeqCst);
        let raw = wasmer_vm::VMSharedMemory::new(
            &MemoryType::new(1, Some(4), true),
            &MemoryStyle::Static,
        )
        .unwrap();
        let counts = Arc::<Counts>::default();
        let custom = Counting {
            memory: raw.clone(),
            counts: counts.clone(),
        };
        let mut store = Store::default();
        let memory = Memory::new_from_existing(
            &mut store,
            crate::vm::VMMemory::Sys(wasmer_vm::VMMemory(Box::new(custom))),
        );

        let shared = memory.as_shared(&store).unwrap();
        assert_eq!(count(&counts.clones), 1);
        let mut other = Store::default();
        let attached = shared.clone().try_attach(&mut other).unwrap();
        assert_eq!(
            count(&counts.clones),
            2,
            "attaching a clone clones the custom memory"
        );
        let last = shared.try_attach(&mut other).unwrap();
        assert_eq!(
            count(&counts.clones),
            2,
            "the last handle reattaches its own"
        );
        attached.grow(&mut other, 1).unwrap();
        last.grow(&mut other, 1).unwrap();
        assert_eq!(
            count(&counts.grows),
            2,
            "growth goes through the custom memory"
        );
        assert_eq!(raw.size().0, 3);

        let copy = memory.copy(&store).unwrap();
        assert_eq!(count(&counts.copies), 1);
        let copy = copy.try_attach(&mut other).unwrap();
        copy.grow(&mut other, 1).unwrap();
        assert_eq!(count(&counts.grows), 3);
        assert_eq!(raw.size().0, 3, "the copy is a separate allocation");
    }

    #[test]
    pub fn ensure_shared_memory_handles_are_send_and_sync() {
        fn assert_send<T: Send>() {}
        fn assert_sync<T: Sync>() {}
        assert_send::<super::SharedMemory>();
        assert_sync::<super::SharedMemory>();
        assert_send::<super::MemoryOps>();
        assert_sync::<super::MemoryOps>();
    }
}
