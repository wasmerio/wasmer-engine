//! Active data segments in an owned module or a validated native artifact.
use super::module::ArchivedCompileModuleInfo;
use bytes::Bytes;
use rkyv::{Archive, Deserialize, Place, Serialize, rancor::Fallible};
use std::{
    ops::{Deref, DerefMut},
    sync::{Arc, OnceLock},
};
use wasmer_types::{ArchivedOwnedDataInitializer, MappedDeserializer, OwnedDataInitializer};

type Owned = Box<[OwnedDataInitializer]>;
type ArchiveRef<'a> = &'a ArchivedCompileModuleInfo;

self_cell::self_cell! {
    pub(crate) struct MappedModule {
        owner: Bytes,
        #[covariant]
        dependent: ArchiveRef,
    }
}

/// Active segments. File loads can initialize memory directly from the archive.
/// Access as an owned slice materializes the descriptors once, sharing their bytes.
#[derive(Clone, Default)]
#[cfg_attr(
    feature = "enable-serde",
    derive(serde::Deserialize),
    serde(from = "Owned")
)]
pub struct DataInitializers {
    owned: OnceLock<Owned>,
    mapped: Option<Arc<MappedModule>>,
}

impl DataInitializers {
    pub(crate) fn from_mapping(module: Arc<MappedModule>) -> Self {
        Self {
            owned: OnceLock::new(),
            mapped: Some(module),
        }
    }

    pub(crate) fn archived(&self) -> Option<&[ArchivedOwnedDataInitializer]> {
        self.mapped
            .as_ref()
            .map(|m| m.borrow_dependent().data_initializers.get())
    }

    /// Number of active segments, without decoding descriptors.
    pub fn len(&self) -> usize {
        self.archived()
            .map_or_else(|| self.deref().len(), <[_]>::len)
    }

    /// Whether there are no active segments.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl From<Owned> for DataInitializers {
    fn from(owned: Owned) -> Self {
        Self {
            owned: owned.into(),
            mapped: None,
        }
    }
}

impl Deref for DataInitializers {
    type Target = Owned;

    fn deref(&self) -> &Self::Target {
        self.owned.get_or_init(|| {
            let Some(mapped) = &self.mapped else {
                return Box::default();
            };
            let mut deserializer = MappedDeserializer::new(mapped.borrow_owner().clone());
            rkyv::api::deserialize_using::<Owned, _, rkyv::rancor::Error>(
                &mapped.borrow_dependent().data_initializers,
                &mut deserializer,
            )
            .expect("validated data initializers")
        })
    }
}

impl DerefMut for DataInitializers {
    fn deref_mut(&mut self) -> &mut Self::Target {
        let _ = Self::deref(self);
        self.mapped = None;
        self.owned.get_mut().expect("initialized by Deref")
    }
}

impl PartialEq for DataInitializers {
    fn eq(&self, other: &Self) -> bool {
        self.deref() == other.deref()
    }
}

impl Eq for DataInitializers {}

impl std::fmt::Debug for DataInitializers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.deref().fmt(f)
    }
}

#[cfg(feature = "enable-serde")]
impl serde::Serialize for DataInitializers {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(self.deref(), serializer)
    }
}

#[cfg(feature = "artifact-size")]
impl loupe::MemoryUsage for DataInitializers {
    fn size_of_val(&self, tracker: &mut dyn loupe::MemoryUsageTracker) -> usize {
        std::mem::size_of_val(self)
            + self.owned.get().map_or(0, |data| {
                data.size_of_val(tracker) - std::mem::size_of_val(data)
            })
    }
}

// Preserve the native artifact's original boxed-slice layout.
impl Archive for DataInitializers {
    type Archived = <Owned as Archive>::Archived;
    type Resolver = <Owned as Archive>::Resolver;
    fn resolve(&self, resolver: Self::Resolver, out: Place<Self::Archived>) {
        self.deref().resolve(resolver, out);
    }
}

impl<S: Fallible + ?Sized> Serialize<S> for DataInitializers
where
    Owned: Serialize<S>,
{
    fn serialize(&self, serializer: &mut S) -> Result<Self::Resolver, S::Error> {
        self.deref().serialize(serializer)
    }
}

impl<D: Fallible + ?Sized> Deserialize<DataInitializers, D>
    for rkyv::boxed::ArchivedBox<[ArchivedOwnedDataInitializer]>
where
    Self: Deserialize<Owned, D>,
{
    fn deserialize(&self, deserializer: &mut D) -> Result<DataInitializers, D::Error> {
        Deserialize::<Owned, D>::deserialize(self, deserializer).map(Into::into)
    }
}
