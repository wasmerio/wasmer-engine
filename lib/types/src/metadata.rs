//! Byte payloads embedded in the native artifact's compilation metadata.

use crate::{ArchivedOwnedDataInitializer, FunctionNames, ModuleInfo};
use bytes::Bytes;
use rkyv::{
    Place,
    boxed::{ArchivedBox, BoxResolver},
    de::{ErasedPtr, Pool, Pooling, PoolingState, Unpool},
    rancor::{Fallible, Source, Strategy},
    rc::{ArcFlavor, ArchivedRc, RcResolver},
    ser::{Allocator, Serializer, Writer, allocator::SubAllocator, sharing::Unshare},
    with::{ArchiveWith, DeserializeWith, SerializeWith},
};
use std::sync::Arc;
use yoke::Yoke;

/// A validated active segment table that retains its source mapping.
#[doc(hidden)]
pub type MappedInitializers = Yoke<&'static [ArchivedOwnedDataInitializer], Arc<Bytes>>;

/// Typed views of the two lazy fields in a validated metadata archive.
#[doc(hidden)]
pub struct MappedDeserializer {
    pool: Pool,
    pub initializers: MappedInitializers,
    pub(crate) names: FunctionNames,
}

impl MappedDeserializer {
    pub fn new(
        module: Yoke<&'static rkyv::Archived<ModuleInfo>, Arc<Bytes>>,
        initializers: MappedInitializers,
    ) -> Self {
        debug_assert!(Arc::ptr_eq(
            module.backing_cart(),
            initializers.backing_cart()
        ));
        Self {
            pool: Pool::new(),
            initializers,
            names: FunctionNames::from_module(module),
        }
    }
}

impl<E: Source> Pooling<E> for MappedDeserializer {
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

#[doc(hidden)]
pub trait PayloadSource {
    fn mapping(&self) -> Option<&MappedDeserializer> {
        None
    }

    fn payload(&self, data: &[u8]) -> Bytes {
        match self.mapping() {
            Some(mapped) => mapped.initializers.backing_cart().slice_ref(data),
            None => Bytes::copy_from_slice(data),
        }
    }
}

impl<E> PayloadSource for Strategy<MappedDeserializer, E> {
    fn mapping(&self) -> Option<&MappedDeserializer> {
        Some(self)
    }
}

impl<E> PayloadSource for Strategy<Pool, E> {}
impl<E> PayloadSource for Strategy<Unpool, E> {}

// Preserve the Box<[u8]> archive layout of active data and custom sections.
pub(crate) struct AsBox;

impl ArchiveWith<Bytes> for AsBox {
    type Archived = ArchivedBox<[u8]>;
    type Resolver = BoxResolver;

    fn resolve_with(field: &Bytes, resolver: BoxResolver, out: Place<Self::Archived>) {
        ArchivedBox::resolve_from_ref(field.as_ref(), resolver, out);
    }
}

impl<S: Fallible + Writer + Allocator + ?Sized> SerializeWith<Bytes, S> for AsBox {
    fn serialize_with(field: &Bytes, serializer: &mut S) -> Result<BoxResolver, S::Error> {
        ArchivedBox::serialize_from_ref(field.as_ref(), serializer)
    }
}

impl<D: Fallible + PayloadSource + ?Sized> DeserializeWith<ArchivedBox<[u8]>, Bytes, D> for AsBox {
    fn deserialize_with(
        field: &ArchivedBox<[u8]>,
        deserializer: &mut D,
    ) -> Result<Bytes, D::Error> {
        Ok(deserializer.payload(field.get()))
    }
}

// Passive segments were archived as Arc<[u8]>, including shared references.
pub(crate) struct AsArc;

impl ArchiveWith<Bytes> for AsArc {
    type Archived = ArchivedRc<[u8], ArcFlavor>;
    type Resolver = RcResolver;

    fn resolve_with(field: &Bytes, resolver: RcResolver, out: Place<Self::Archived>) {
        ArchivedRc::resolve_from_ref(field.as_ref(), resolver, out)
    }
}

impl<S> SerializeWith<Bytes, S> for AsArc
where
    S: Fallible + Writer + ?Sized,
    S::Error: Source,
{
    fn serialize_with(field: &Bytes, serializer: &mut S) -> Result<RcResolver, S::Error> {
        // Bytes slices can share an address but differ in length. rkyv's
        // shared-pointer cache keys on the address alone, so write each
        // segment separately. Serializing a u8 slice needs no scratch space.
        let mut writer = Serializer::new(serializer, SubAllocator::empty(), Unshare);
        ArchivedRc::<[u8], ArcFlavor>::serialize_from_ref(
            field.as_ref(),
            Strategy::<_, S::Error>::wrap(&mut writer),
        )
    }
}

impl<D: Fallible + PayloadSource + ?Sized> DeserializeWith<ArchivedRc<[u8], ArcFlavor>, Bytes, D>
    for AsArc
{
    fn deserialize_with(
        field: &ArchivedRc<[u8], ArcFlavor>,
        deserializer: &mut D,
    ) -> Result<Bytes, D::Error> {
        Ok(deserializer.payload(field.get()))
    }
}
