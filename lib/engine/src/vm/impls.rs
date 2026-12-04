use crate::{AsStoreMut, macros::backend::match_rt};

use super::*;

impl VMExternToExtern for VMExtern {
    fn to_extern(self, store: &mut impl crate::AsStoreMut) -> crate::Extern {
        match_rt!(on self => s {
            s.to_extern(store)
        })
    }
}

impl VMFuncRef {
    /// Converts the `VMFuncRef` into a `RawValue`.
    pub fn into_raw(self) -> RawValue {
        match_rt!(on self => s {
            s.into_raw()
        })
    }
}

impl VMExternRef {
    /// Converts the `VMExternRef` into a `RawValue`.
    pub fn into_raw(self) -> RawValue {
        match_rt!(on self => s {
            s.into_raw()
        })
    }
}

impl VMMemory {
    /// Attempts to share this memory and return a shared detached memory.
    pub(crate) fn as_shared(&self) -> Result<VMSharedMemory, wasmer_types::MemoryError> {
        match self {
            #[cfg(feature = "sys")]
            Self::Sys(s) => s.0.as_shared().map(VMSharedMemory::Sys),
            #[cfg(feature = "v8")]
            Self::V8(s) => s.as_shared().map(VMSharedMemory::V8),
            #[cfg(feature = "js")]
            Self::Js(s) => s.try_clone()?.try_into().map(VMSharedMemory::Js),
        }
    }
}

impl VMSharedMemory {
    /// Clones this shared memory handle.
    pub(crate) fn clone(&self) -> Self {
        match self {
            #[cfg(feature = "sys")]
            Self::Sys(s) => Self::Sys(s.clone()),
            #[cfg(feature = "v8")]
            Self::V8(s) => Self::V8(s.clone()),
            #[cfg(feature = "js")]
            Self::Js(s) => Self::Js(s.clone()),
        }
    }

    #[cfg_attr(not(feature = "v8"), allow(unused_variables))]
    pub(crate) fn try_into_vm_memory(
        self,
        store: &mut impl AsStoreMut,
    ) -> Result<VMMemory, wasmer_types::MemoryError> {
        Ok(match self {
            #[cfg(feature = "sys")]
            Self::Sys(s) => VMMemory::Sys(s.into()),
            #[cfg(feature = "v8")]
            Self::V8(s) => {
                let store = store.as_store_mut();
                VMMemory::V8(s.into_vm_memory(store.inner.store.as_v8_mut()))
            }
            #[cfg(feature = "js")]
            Self::Js(s) => VMMemory::Js(s.try_attach()?),
        })
    }

    /// Whether this memory belongs to the backend of `store`.
    pub(crate) fn is_for_store(&self, store: &crate::StoreRef<'_>) -> bool {
        #[allow(unreachable_patterns)]
        match (self, &store.inner.store) {
            #[cfg(feature = "sys")]
            (Self::Sys(_), crate::BackendStore::Sys(_)) => true,
            #[cfg(feature = "v8")]
            (Self::V8(_), crate::BackendStore::V8(_)) => true,
            #[cfg(feature = "js")]
            (Self::Js(_), crate::BackendStore::Js(_)) => true,
            _ => false,
        }
    }

    /// See [`crate::SharedMemory::wait32`].
    pub(crate) fn wait(
        &self,
        address: u32,
        expected: crate::entities::memory::shared::WaitValue,
        timeout: Option<std::time::Duration>,
    ) -> Result<u32, crate::AtomicsError> {
        #[cfg_attr(not(feature = "sys"), allow(unused_imports))]
        use crate::entities::memory::shared::WaitValue;
        match self {
            #[cfg(feature = "sys")]
            Self::Sys(s) => {
                let expected = match expected {
                    WaitValue::U32(value) => wasmer_vm::ExpectedValue::U32(value),
                    WaitValue::U64(value) => wasmer_vm::ExpectedValue::U64(value),
                };
                s.wait(address, expected, timeout)
                    .map_err(crate::backend::sys::entities::memory::atomics_error)
            }
            #[allow(unreachable_patterns)]
            _ => {
                let _ = (address, expected, timeout);
                Err(crate::AtomicsError::Unimplemented)
            }
        }
    }
}

impl VMExceptionRef {
    /// Converts the `VMExternRef` into a `RawValue`.
    pub fn into_raw(self) -> RawValue {
        match self {
            #[cfg(feature = "sys")]
            Self::Sys(s) => s.into_raw(),

            _ => unimplemented!("VMExceptionRef::into_raw is only implemented for the sys backend"),
        }
    }
}
