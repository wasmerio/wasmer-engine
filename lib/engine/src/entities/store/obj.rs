use wasmer_types::StoreId;

use crate::{BackendStore, macros::backend::match_rt};

/// Set of objects managed by a context.
#[derive(Debug)]
pub enum StoreObjects {
    #[cfg(feature = "sys")]
    /// Store objects for the `sys` runtime.
    Sys(crate::backend::sys::store::StoreObjects),

    #[cfg(feature = "v8")]
    /// Store objects for the `v8` runtime.
    V8(crate::backend::v8::store::StoreObjects),

    #[cfg(feature = "js")]
    /// Store objects for the `js` runtime.
    Js(crate::backend::js::store::StoreObjects),
}

impl StoreObjects {
    /// Checks whether two handles are of the same store. Stores of different
    /// backends are never the same.
    #[inline]
    pub fn same(a: &Self, b: &Self) -> bool {
        match (a, b) {
            #[cfg(feature = "sys")]
            (Self::Sys(a), Self::Sys(b)) => a.id() == b.id(),
            #[cfg(feature = "v8")]
            (Self::V8(a), Self::V8(b)) => a.id() == b.id(),
            #[cfg(feature = "js")]
            (Self::Js(a), Self::Js(b)) => a.id() == b.id(),
            _ => false,
        }
    }

    /// Returns the ID of this store
    #[inline]
    pub fn id(&self) -> StoreId {
        match_rt!(on self => s {
            s.id()
        })
    }

    #[inline]
    pub(crate) fn from_store_ref(store: &BackendStore) -> Self {
        match store {
            #[cfg(feature = "sys")]
            BackendStore::Sys(store) => {
                use crate::backend::sys::entities::engine::NativeEngineExt;
                let mut objects = crate::backend::sys::store::StoreObjects::default();
                // All the tables of the store, local, imported or of the host,
                // share one limit on how many elements they hold.
                objects.set_max_table_elements(store.engine().tunables().max_table_elements());
                Self::Sys(objects)
            }
            #[cfg(feature = "v8")]
            BackendStore::V8(_) => Self::V8(Default::default()),
            #[cfg(feature = "js")]
            BackendStore::Js(_) => Self::Js(Default::default()),
        }
    }

    /// Return a vector of all globals and converted to u128
    #[inline]
    pub fn as_u128_globals(&self) -> Vec<u128> {
        match_rt!(on self => s {
            s.as_u128_globals()
        })
    }

    /// Set a global, at index idx. Will panic if idx is out of range
    /// Safety: the caller should check that the raw value is compatible
    /// with destination VMGlobal type
    #[inline]
    pub fn set_global_unchecked(&self, idx: usize, val: u128) {
        match_rt!(on self => s {
            s.set_global_unchecked(idx, val)
        })
    }

    #[cfg(all(unix, feature = "sys", not(feature = "baremetal")))]
    /// Builds an [`Interrupter`] for this store
    pub fn interrupter(&self) -> Interrupter {
        #[allow(unreachable_patterns)]
        match self {
            Self::Sys(s) => Interrupter(InterrupterInner::Sys(
                crate::backend::sys::store::Interrupter::new(s),
            )),
            _ => panic!("Interrupters can only be built for stores from the sys backend"),
        }
    }
}

/// Allows embedders to interrupt a running WASM instance.
#[cfg(all(unix, feature = "sys", not(feature = "baremetal")))]
#[derive(Clone)]
pub struct Interrupter(InterrupterInner);

#[cfg(all(unix, feature = "sys", not(feature = "baremetal")))]
impl Interrupter {
    /// Interrupts running WASM instances from the owning [`Store`](crate::Store).
    pub fn interrupt(&self) {
        self.0.interrupt()
    }
}

/// Allows embedders to interrupt a running WASM instance.
#[cfg(all(unix, feature = "sys", not(feature = "baremetal")))]
#[derive(Clone)]
pub enum InterrupterInner {
    /// Interrupter for the `sys` runtime.
    Sys(crate::backend::sys::store::Interrupter),
}

#[cfg(all(unix, feature = "sys", not(feature = "baremetal")))]
impl InterrupterInner {
    /// Interrupts running WASM instances from the owning [`Store`](crate::Store).
    pub fn interrupt(&self) {
        match self {
            Self::Sys(i) => i.interrupt(),
        }
    }
}
