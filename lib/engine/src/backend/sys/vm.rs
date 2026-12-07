//! The `vm` module re-exports wasmer-vm types.
use crate::entities::{Function, Global, Memory, Table, Tag};
use crate::store::AsStoreMut;
use std::{sync::Arc, time::Duration};
pub use wasmer_vm::*;
// Deliberately shadow the glob re-export: `VMExternRef` is an implementation
// detail of `ExternRef` and is not part of the public API.
#[allow(hidden_glob_reexports)]
pub(crate) use wasmer_vm::VMExternRef;

/// The type of extern tables in the `sys` VM.
pub type VMExternTable = InternalStoreHandle<VMTable>;
///
/// The type of extern memories in the `sys` VM.
pub type VMExternMemory = InternalStoreHandle<VMMemory>;

/// The type of extern globals in the `sys` VM.
pub type VMExternGlobal = InternalStoreHandle<VMGlobal>;

/// The type of extern functions in the `sys` VM.
pub type VMExternFunction = InternalStoreHandle<VMFunction>;

/// The type of extern tags in the `sys` VM.
pub(crate) type VMExternTag = InternalStoreHandle<VMTag>;

/// The type of function callbacks in the `sys` VM.
pub type VMFunctionCallback = *const VMFunctionBody;

/// What a [`crate::SharedMemory`] holds in the `sys` VM.
///
/// It keeps the [`VMMemory`] it was detached from, which may be an embedder's
/// `LinearMemory` wrapper from its `Tunables` (such as one that accounts for
/// memory), and attaches that rather than the [`VMSharedMemory`] it wraps,
/// so that the wrapper sees growth in every store.
#[derive(Debug, Clone)]
pub(crate) struct VMDetachedMemory {
    memory: Arc<VMMemory>,
    shared: VMSharedMemory,
}

impl VMDetachedMemory {
    /// Detaches `memory`, which must be shared.
    pub(crate) fn new(memory: VMMemory) -> Result<Self, MemoryError> {
        Ok(Self {
            shared: memory.as_shared()?,
            memory: Arc::new(memory),
        })
    }

    /// The memory to attach to a store: the last handle's own memory, or a
    /// clone of it while other handles remain.
    pub(crate) fn into_vm_memory(self) -> Result<VMMemory, MemoryError> {
        Arc::try_unwrap(self.memory).or_else(|memory| memory.try_clone())
    }

    /// See [`crate::SharedMemory::wait32`].
    pub(crate) fn wait(
        &self,
        address: u32,
        expected: ExpectedValue,
        timeout: Option<Duration>,
    ) -> Result<u32, WaiterError> {
        self.shared.wait(address, expected, timeout)
    }
}

impl crate::VMExternToExtern for VMExtern {
    fn to_extern(self, store: &mut impl AsStoreMut) -> crate::Extern {
        match self {
            Self::Function(f) => crate::Extern::Function(Function::from_vm_extern(
                store,
                crate::vm::VMExternFunction::Sys(f),
            )),
            Self::Memory(m) => crate::Extern::Memory(Memory::from_vm_extern(
                store,
                crate::vm::VMExternMemory::Sys(m),
            )),
            Self::Global(g) => crate::Extern::Global(Global::from_vm_extern(
                store,
                crate::vm::VMExternGlobal::Sys(g),
            )),
            Self::Table(t) => crate::Extern::Table(Table::from_vm_extern(
                store,
                crate::vm::VMExternTable::Sys(t),
            )),
            Self::Tag(t) => {
                crate::Extern::Tag(Tag::from_vm_extern(store, crate::vm::VMExternTag::Sys(t)))
            }
        }
    }
}
