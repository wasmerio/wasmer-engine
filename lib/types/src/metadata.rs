//! Byte payloads embedded in the native artifact's compilation metadata.

use bytes::Bytes;
use rkyv::{
    Archive, Deserialize, Place, Serialize,
    boxed::{ArchivedBox, BoxResolver},
    de::{ErasedPtr, Pool, Pooling, PoolingState, Unpool},
    rancor::{Fallible, Source, Strategy},
    rc::{ArcFlavor, ArchivedRc, RcResolver},
    ser::{Allocator, Sharing, Writer},
    with::{ArchiveWith, DeserializeWith, SerializeWith},
};

/// Immutable bytes shared by modules and instances. A clone of file-backed
/// data keeps the read-only mapping alive, even after the module is dropped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "enable-serde",
    derive(serde::Deserialize),
    serde(from = "Vec<u8>")
)]
pub struct MetadataBytes(Bytes);

// Keep the same sequence encoding as the original boxed and shared slices.
#[cfg(feature = "enable-serde")]
impl serde::Serialize for MetadataBytes {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(self.as_ref(), serializer)
    }
}

impl From<Vec<u8>> for MetadataBytes {
    fn from(data: Vec<u8>) -> Self {
        Self(Bytes::from(data))
    }
}

impl From<&[u8]> for MetadataBytes {
    fn from(data: &[u8]) -> Self {
        Self(Bytes::copy_from_slice(data))
    }
}

impl AsRef<[u8]> for MetadataBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl std::ops::Deref for MetadataBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.as_ref()
    }
}

#[cfg(feature = "artifact-size")]
impl loupe::MemoryUsage for MetadataBytes {
    fn size_of_val(&self, _: &mut dyn loupe::MemoryUsageTracker) -> usize {
        std::mem::size_of_val(self) + self.len()
    }
}

/// A normal rkyv deserialization pool with an owner for the validated archive.
/// Each payload takes a checked subslice, so no borrowed pointer escapes.
#[doc(hidden)]
pub struct MetadataPool {
    pool: Pool,
    bytes: Bytes,
}

impl MetadataPool {
    /// The archive passed to the deserializer must be a subslice of `bytes`.
    pub fn new(bytes: Bytes) -> Self {
        Self {
            pool: Pool::new(),
            bytes,
        }
    }
}

impl<E: Source> Pooling<E> for MetadataPool {
    fn start_pooling(&mut self, address: usize) -> PoolingState {
        <Pool as Pooling<E>>::start_pooling(&mut self.pool, address)
    }

    unsafe fn finish_pooling(
        &mut self,
        address: usize,
        ptr: ErasedPtr,
        drop: unsafe fn(ErasedPtr),
    ) -> Result<(), E> {
        // SAFETY: the caller supplies a valid drop function for this pointer.
        unsafe { self.pool.finish_pooling(address, ptr, drop) }
    }
}

pub(crate) trait PayloadSource {
    fn archive(&self) -> Option<&Bytes> {
        None
    }

    fn payload(&self, data: &[u8]) -> MetadataBytes;
}

impl<E> PayloadSource for Strategy<MetadataPool, E> {
    fn archive(&self) -> Option<&Bytes> {
        Some(&self.bytes)
    }

    fn payload(&self, data: &[u8]) -> MetadataBytes {
        MetadataBytes(self.bytes.slice_ref(data))
    }
}

impl<E> PayloadSource for Strategy<Pool, E> {
    fn payload(&self, data: &[u8]) -> MetadataBytes {
        data.into()
    }
}

impl<E> PayloadSource for Strategy<Unpool, E> {
    fn payload(&self, data: &[u8]) -> MetadataBytes {
        data.into()
    }
}

// Preserve the Box<[u8]> archive layout of active data and custom sections.
impl Archive for MetadataBytes {
    type Archived = ArchivedBox<[u8]>;
    type Resolver = BoxResolver;

    fn resolve(&self, resolver: BoxResolver, out: Place<Self::Archived>) {
        ArchivedBox::resolve_from_ref(self.as_ref(), resolver, out);
    }
}

impl<S: Fallible + Writer + Allocator + ?Sized> Serialize<S> for MetadataBytes {
    fn serialize(&self, serializer: &mut S) -> Result<BoxResolver, S::Error> {
        ArchivedBox::serialize_from_ref(self.as_ref(), serializer)
    }
}

impl<D: Fallible + PayloadSource + ?Sized> Deserialize<MetadataBytes, D> for ArchivedBox<[u8]> {
    fn deserialize(&self, deserializer: &mut D) -> Result<MetadataBytes, D::Error> {
        Ok(deserializer.payload(self.get()))
    }
}

// Passive segments were archived as Arc<[u8]>, including shared references.
pub(crate) struct AsArc;

impl ArchiveWith<MetadataBytes> for AsArc {
    type Archived = ArchivedRc<[u8], ArcFlavor>;
    type Resolver = RcResolver;

    fn resolve_with(field: &MetadataBytes, resolver: RcResolver, out: Place<Self::Archived>) {
        ArchivedRc::resolve_from_ref(field.as_ref(), resolver, out)
    }
}

impl<S> SerializeWith<MetadataBytes, S> for AsArc
where
    S: Fallible + Allocator + Writer + Sharing + ?Sized,
    S::Error: Source,
{
    fn serialize_with(field: &MetadataBytes, serializer: &mut S) -> Result<RcResolver, S::Error> {
        ArchivedRc::<[u8], ArcFlavor>::serialize_from_ref(field.as_ref(), serializer)
    }
}

impl<D: Fallible + PayloadSource + ?Sized>
    DeserializeWith<ArchivedRc<[u8], ArcFlavor>, MetadataBytes, D> for AsArc
{
    fn deserialize_with(
        field: &ArchivedRc<[u8], ArcFlavor>,
        deserializer: &mut D,
    ) -> Result<MetadataBytes, D::Error> {
        Ok(deserializer.payload(field.get()))
    }
}
