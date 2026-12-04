use std::{sync::Arc, time::Duration};

use wasmer_types::StoreId;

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
    /// The only store this memory can be attached to, when it reads its size
    /// through the instance that defined it.
    origin: Option<StoreId>,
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
            origin: self.origin,
        }
    }
}

impl SharedMemory {
    /// Create a new shared memory.
    pub(crate) fn new(memory: VMSharedMemory) -> Self {
        Self {
            memory,
            ops: None,
            origin: None,
        }
    }

    /// Create a new shared memory with memory operations.
    pub(crate) fn new_with_ops(
        memory: VMSharedMemory,
        ops: Arc<dyn SharedMemoryOps + Send + Sync>,
    ) -> Self {
        Self {
            memory,
            ops: Some(ops),
            origin: None,
        }
    }

    /// Restricts attaching to `origin`, the store of the instance that
    /// defined the memory.
    pub(crate) fn with_origin(mut self, origin: Option<StoreId>) -> Self {
        self.origin = origin;
        self
    }

    /// Whether [`SharedMemory::try_attach`] accepts `store`.
    ///
    /// A memory can be attached to a store of the backend that created it.
    /// A memory that a WebAssembly module defines itself, rather than
    /// imports, keeps its size in the instance that defined it, so it can
    /// only be attached to that instance's store. A memory created by the
    /// host (with [`Memory::new`]) can be attached to any store of its
    /// backend, on any thread, and outlives the store that created it.
    pub fn can_attach(&self, store: &impl AsStoreRef) -> bool {
        let store = store.as_store_ref();
        self.memory.is_for_store(&store)
            && self
                .origin
                .is_none_or(|origin| origin == store.objects().id())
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
    /// Other backends always succeed.
    pub fn try_attach(self, store: &mut impl AsStoreMut) -> Result<Memory, MemoryError> {
        if !self.can_attach(store) {
            return Err(MemoryError::InvalidMemory {
                reason: "this shared memory cannot be attached to this store: it belongs to \
                         another backend, or it was defined by a WebAssembly instance of \
                         another store"
                    .into(),
            });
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
