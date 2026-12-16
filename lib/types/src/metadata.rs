//! Byte payloads embedded in the native artifact's compilation metadata.

use bytes::Bytes;
use rkyv::{
    Place,
    boxed::{ArchivedBox, BoxResolver},
    de::{Pool, Unpool},
    rancor::{Fallible, Strategy},
    ser::{Allocator, Writer},
    with::{ArchiveWith, DeserializeWith, SerializeWith},
};

/// Only a decoder with the backing bytes can retain slices of the archive.
pub(crate) trait PayloadSource {
    fn payload(&self, data: &[u8]) -> Bytes {
        Bytes::copy_from_slice(data)
    }
}

impl<E> PayloadSource for Strategy<&Bytes, E> {
    fn payload(&self, data: &[u8]) -> Bytes {
        self.slice_ref(data)
    }
}

impl<E> PayloadSource for Strategy<Pool, E> {}
impl<E> PayloadSource for Strategy<Unpool, E> {}

// Archive each slice independently, even when two slices share a starting address.
pub(crate) struct Payload;

impl ArchiveWith<Bytes> for Payload {
    type Archived = ArchivedBox<[u8]>;
    type Resolver = BoxResolver;

    fn resolve_with(field: &Bytes, resolver: BoxResolver, out: Place<Self::Archived>) {
        ArchivedBox::resolve_from_ref(field.as_ref(), resolver, out);
    }
}

impl<S: Fallible + Writer + Allocator + ?Sized> SerializeWith<Bytes, S> for Payload {
    fn serialize_with(field: &Bytes, serializer: &mut S) -> Result<BoxResolver, S::Error> {
        ArchivedBox::serialize_from_ref(field.as_ref(), serializer)
    }
}

impl<D: Fallible + PayloadSource + ?Sized> DeserializeWith<ArchivedBox<[u8]>, Bytes, D>
    for Payload
{
    fn deserialize_with(
        field: &ArchivedBox<[u8]>,
        deserializer: &mut D,
    ) -> Result<Bytes, D::Error> {
        Ok(deserializer.payload(field.get()))
    }
}
