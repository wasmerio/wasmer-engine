//! Data types, functions and traits for `sys` runtime's `Memory` implementation.
use std::{
    convert::TryInto,
    marker::PhantomData,
    mem::MaybeUninit,
    slice,
    sync::Arc,
};

use tracing::warn;
use wasmer_types::{MemoryType, Pages};
use wasmer_vm::{
    LinearMemory, MemoryError, StoreHandle, ThreadConditionsHandle, VMMemory as SysVMMemory,
};

use crate::{
    BackendMemory, MemoryAccessError, SharedMemory,
    backend::sys::{
        entities::{engine::NativeEngineExt, memory::MemoryView},
        vm::VMDetachedMemory,
    },
    entities::store::{AsStoreMut, AsStoreRef},
    location::{MemoryLocation, SharedMemoryOps},
    vm::{VMExtern, VMExternMemory},
};

mod copy;
pub(crate) mod view;
pub use view::*;

use copy::{volatile_memcpy_read, volatile_memcpy_write};

#[derive(Debug, Clone)]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
/// A WebAssembly `memory` in the `sys` runtime.
pub struct Memory {
    pub(crate) handle: StoreHandle<SysVMMemory>,
}

impl Memory {
    pub(crate) fn new(store: &mut impl AsStoreMut, ty: MemoryType) -> Result<Self, MemoryError> {
        let mut store = store.as_store_mut();
        let tunables = store.engine().tunables();
        let style = tunables.memory_style(&ty);
        let memory = tunables.create_host_memory(&ty, &style)?;

        Ok(Self {
            handle: StoreHandle::new(store.as_store_mut().objects_mut().as_sys_mut(), memory),
        })
    }

    pub(crate) fn new_from_existing(new_store: &mut impl AsStoreMut, memory: SysVMMemory) -> Self {
        let handle = StoreHandle::new(new_store.objects_mut().as_sys_mut(), memory);
        Self::from_vm_extern(new_store, VMExternMemory::Sys(handle.internal_handle()))
    }

    pub(crate) fn ty(&self, store: &impl AsStoreRef) -> MemoryType {
        self.handle
            .get(store.as_store_ref().objects().as_sys())
            .ty()
    }

    pub(crate) fn size(&self, store: &impl AsStoreRef) -> Pages {
        self.handle
            .get(store.as_store_ref().objects().as_sys())
            .size()
    }

    pub(crate) fn grow<IntoPages>(
        &self,
        store: &mut impl AsStoreMut,
        delta: IntoPages,
    ) -> Result<Pages, MemoryError>
    where
        IntoPages: Into<Pages>,
    {
        self.handle
            .get_mut(store.objects_mut().as_sys_mut())
            .grow(delta.into())
    }

    pub(crate) fn grow_at_least(
        &self,
        store: &mut impl AsStoreMut,
        min_size: u64,
    ) -> Result<(), MemoryError> {
        self.handle
            .get_mut(store.objects_mut().as_sys_mut())
            .grow_at_least(min_size)
    }

    pub(crate) fn from_vm_extern(store: &impl AsStoreRef, vm_extern: VMExternMemory) -> Self {
        Self {
            handle: unsafe {
                StoreHandle::from_internal(
                    store.as_store_ref().objects().id(),
                    vm_extern.unwrap_sys(),
                )
            },
        }
    }

    /// Checks whether this `Memory` can be used with the given context.
    pub(crate) fn is_from_store(&self, store: &impl AsStoreRef) -> bool {
        self.handle.store_id() == store.as_store_ref().objects().id()
    }

    pub(crate) fn copy(&self, store: &impl AsStoreRef) -> Result<SharedMemory, MemoryError> {
        if self.ty(store).is_shared() {
            let mem = self.handle.get(store.as_store_ref().objects().as_sys());
            let copied = mem.copy()?;
            let ops: Option<Arc<dyn SharedMemoryOps + Send + Sync>> = copied
                .thread_conditions()
                .map(|conditions| Arc::new(conditions.downgrade()) as Arc<_>);
            let memory = crate::vm::VMSharedMemory::Sys(VMDetachedMemory::new(copied.into())?);

            Ok(match ops {
                Some(ops) => SharedMemory::new_with_ops(memory, ops),
                None => SharedMemory::new(memory),
            })
        } else {
            Err(MemoryError::MemoryNotShared)
        }
    }

    pub(crate) fn as_shared(&self, store: &impl AsStoreRef) -> Result<SharedMemory, MemoryError> {
        let mem = self.handle.get(store.as_store_ref().objects().as_sys());
        let conds = mem
            .thread_conditions()
            .ok_or(MemoryError::MemoryNotShared)?
            .downgrade();
        let cloned = mem.try_clone()?;
        let memory = crate::vm::VMSharedMemory::Sys(VMDetachedMemory::new(cloned)?);

        Ok(SharedMemory::new_with_ops(memory, Arc::new(conds)))
    }

    /// To `VMExtern`.
    pub(crate) fn to_vm_extern(&self) -> VMExtern {
        VMExtern::Sys(wasmer_vm::VMExtern::Memory(self.handle.internal_handle()))
    }
}

pub(crate) fn atomics_error(error: wasmer_vm::WaiterError) -> crate::AtomicsError {
    match error {
        wasmer_vm::WaiterError::TooManyWaiters => crate::AtomicsError::TooManyWaiters,
        wasmer_vm::WaiterError::AtomicsDisabled => crate::AtomicsError::AtomicsDisabled,
        wasmer_vm::WaiterError::InvalidAddress => crate::AtomicsError::InvalidAddress,
        _ => crate::AtomicsError::Unimplemented,
    }
}

impl SharedMemoryOps for ThreadConditionsHandle {
    fn notify(&self, dst: MemoryLocation, count: u32) -> Result<u32, crate::AtomicsError> {
        let count = self
            .upgrade()
            .ok_or(crate::AtomicsError::MemoryDropped)?
            .do_notify(dst.address, count);
        Ok(count)
    }

    fn wait(
        &self,
        dst: MemoryLocation,
        timeout: Option<std::time::Duration>,
    ) -> Result<u32, crate::AtomicsError> {
        // Safety: `ExpectedValue::None` has no safety requirements.
        unsafe {
            self.upgrade()
                .ok_or(crate::AtomicsError::MemoryDropped)?
                .do_wait(
                    wasmer_vm::NotifyLocation {
                        memory_base: std::ptr::null_mut(),
                        address: dst.address,
                    },
                    wasmer_vm::ExpectedValue::None,
                    timeout,
                    &Arc::new(wasmer_vm::Waiter::new()),
                )
                .map_err(atomics_error)
        }
    }

    fn disable_atomics(&self) -> Result<(), crate::AtomicsError> {
        self.upgrade()
            .ok_or(crate::AtomicsError::MemoryDropped)?
            .disable_atomics();
        Ok(())
    }

    fn wake_all_atomic_waiters(&self) -> Result<(), crate::AtomicsError> {
        self.upgrade()
            .ok_or(crate::AtomicsError::MemoryDropped)?
            .wake_all_atomic_waiters();
        Ok(())
    }
}

impl std::cmp::PartialEq for Memory {
    fn eq(&self, other: &Self) -> bool {
        self.handle == other.handle
    }
}

impl std::cmp::Eq for Memory {}

/// Underlying buffer for a memory.
#[derive(Debug, Copy, Clone)]
pub(crate) struct MemoryBuffer<'a> {
    pub(crate) base: *mut u8,
    pub(crate) len: usize,
    pub(crate) marker: PhantomData<&'a MemoryView<'a>>,
}

impl MemoryBuffer<'_> {
    pub(crate) fn read(&self, offset: u64, buf: &mut [u8]) -> Result<(), MemoryAccessError> {
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or(MemoryAccessError::Overflow)?;
        if end > self.len.try_into().unwrap() {
            warn!(
                "attempted to read ({} bytes) beyond the bounds of the memory view ({} > {})",
                buf.len(),
                end,
                self.len
            );
            return Err(MemoryAccessError::HeapOutOfBounds);
        }
        unsafe {
            volatile_memcpy_read(self.base.add(offset as usize), buf.as_mut_ptr(), buf.len());
        }
        Ok(())
    }

    pub(crate) fn read_uninit<'b>(
        &self,
        offset: u64,
        buf: &'b mut [MaybeUninit<u8>],
    ) -> Result<&'b mut [u8], MemoryAccessError> {
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or(MemoryAccessError::Overflow)?;
        if end > self.len.try_into().unwrap() {
            warn!(
                "attempted to read ({} bytes) beyond the bounds of the memory view ({} > {})",
                buf.len(),
                end,
                self.len
            );
            return Err(MemoryAccessError::HeapOutOfBounds);
        }
        let buf_ptr = buf.as_mut_ptr() as *mut u8;
        unsafe {
            volatile_memcpy_read(self.base.add(offset as usize), buf_ptr, buf.len());
        }

        Ok(unsafe { slice::from_raw_parts_mut(buf_ptr, buf.len()) })
    }

    pub(crate) fn write(&self, offset: u64, data: &[u8]) -> Result<(), MemoryAccessError> {
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(MemoryAccessError::Overflow)?;
        if end > self.len.try_into().unwrap() {
            warn!(
                "attempted to write ({} bytes) beyond the bounds of the memory view ({} > {})",
                data.len(),
                end,
                self.len
            );
            return Err(MemoryAccessError::HeapOutOfBounds);
        }
        unsafe {
            volatile_memcpy_write(data.as_ptr(), self.base.add(offset as usize), data.len());
        }
        Ok(())
    }
}

impl crate::Memory {
    /// Consume [`self`] into a [`crate::backend::sys::memory::Memory`].
    pub fn into_sys(self) -> crate::backend::sys::memory::Memory {
        match self.0 {
            BackendMemory::Sys(s) => s,
            _ => panic!("Not a `sys` memory!"),
        }
    }

    /// Convert a reference to [`self`] into a reference to [`crate::backend::sys::memory::Memory`].
    pub fn as_sys(&self) -> &crate::backend::sys::memory::Memory {
        match self.0 {
            BackendMemory::Sys(ref s) => s,
            _ => panic!("Not a `sys` memory!"),
        }
    }

    /// Convert a mutable reference to [`self`] into a mutable reference to [`crate::backend::sys::memory::Memory`].
    pub fn as_sys_mut(&mut self) -> &mut crate::backend::sys::memory::Memory {
        match self.0 {
            BackendMemory::Sys(ref mut s) => s,
            _ => panic!("Not a `sys` memory!"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use wasmer_types::{MemoryStyle, MemoryType, Pages};
    use wasmer_vm::{
        LinearMemory, MemoryError, ThreadConditions, VMMemory, VMMemoryDefinition, VMSharedMemory,
    };

    use crate::{Memory, Store, backend::sys::entities::engine::default_engine};

    /// A store of this backend, whichever backend `Store::default` picks: the
    /// Windows test lane makes V8 the default.
    fn sys_store() -> Store {
        Store::new(default_engine())
    }

    /// A custom memory, as an embedder's `Tunables` makes to account for
    /// memory, that counts the operations that must go through it.
    #[derive(Debug)]
    struct Counting {
        memory: VMSharedMemory,
        counts: Arc<Counts>,
    }

    #[derive(Debug, Default)]
    struct Counts {
        clones: AtomicUsize,
        copies: AtomicUsize,
        grows: AtomicUsize,
    }

    impl LinearMemory for Counting {
        fn ty(&self) -> MemoryType {
            self.memory.ty()
        }
        fn size(&self) -> Pages {
            self.memory.size()
        }
        fn style(&self) -> MemoryStyle {
            self.memory.style()
        }
        fn grow(&mut self, delta: Pages) -> Result<Pages, MemoryError> {
            self.counts.grows.fetch_add(1, Ordering::SeqCst);
            self.memory.grow(delta)
        }
        fn vmmemory(&self) -> std::ptr::NonNull<VMMemoryDefinition> {
            self.memory.vmmemory()
        }
        fn try_clone(&self) -> Result<Box<dyn LinearMemory + Send + Sync>, MemoryError> {
            self.counts.clones.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(Self {
                memory: self.memory.clone(),
                counts: self.counts.clone(),
            }))
        }
        fn copy(&self) -> Result<Box<dyn LinearMemory + Send + Sync>, MemoryError> {
            self.counts.copies.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(Self {
                memory: self.memory.copy()?,
                counts: self.counts.clone(),
            }))
        }
        fn as_shared(&self) -> Result<VMSharedMemory, MemoryError> {
            Ok(self.memory.clone())
        }
        fn thread_conditions(&self) -> Option<&ThreadConditions> {
            self.memory.thread_conditions()
        }
    }

    // `Memory::as_shared` and `Memory::copy` keep a custom memory, and
    // `SharedMemory::try_attach` reattaches it, instead of flattening it to the
    // plain shared allocation. Otherwise a memory shared with another store
    // (a thread) grows without the custom memory seeing it.
    #[test]
    fn shared_memory_keeps_a_custom_memory() {
        let count = |count: &AtomicUsize| count.load(Ordering::SeqCst);
        let raw =
            VMSharedMemory::new(&MemoryType::new(Pages::ONE, Some(Pages::try_from_pages(4).unwrap()), true).unwrap(), &MemoryStyle::Static).unwrap();
        let counts = Arc::<Counts>::default();
        let custom = Counting {
            memory: raw.clone(),
            counts: counts.clone(),
        };
        let mut store = sys_store();
        let memory = Memory::new_from_existing(
            &mut store,
            crate::vm::VMMemory::Sys(VMMemory(Box::new(custom))),
        );

        let shared = memory.as_shared(&store).unwrap();
        assert_eq!(count(&counts.clones), 1);
        let mut other = sys_store();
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
        attached.grow(&mut other, Pages::ONE).unwrap();
        last.grow(&mut other, Pages::ONE).unwrap();
        assert_eq!(
            count(&counts.grows),
            2,
            "growth goes through the custom memory"
        );
        assert_eq!(raw.size().pages(), 3);

        let copy = memory.copy(&store).unwrap();
        assert_eq!(count(&counts.copies), 1);
        let copy = copy.try_attach(&mut other).unwrap();
        copy.grow(&mut other, Pages::ONE).unwrap();
        assert_eq!(count(&counts.grows), 3);
        assert_eq!(raw.size().pages(), 3, "the copy is a separate allocation");
    }
}
