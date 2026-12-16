/*
 * ! Remove me once rkyv generates doc-comments for fields or generates an #[allow(missing_docs)]
 * on their own.
 */
#![allow(missing_docs)]

use crate::indexes::{FunctionIndex, MemoryIndex, TableIndex};
use crate::types::InitExpr;
use std::boxed::Box;

use bytes::Bytes;
use rkyv::{Archive, Deserialize as RkyvDeserialize, Serialize as RkyvSerialize};
#[cfg(feature = "enable-serde")]
use serde::{Deserialize, Serialize};

/// A WebAssembly table initializer.
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[derive(Clone, Debug, Hash, PartialEq, Eq, RkyvSerialize, RkyvDeserialize, Archive)]
#[rkyv(derive(Debug))]
pub struct TableInitializer {
    /// The index of a table to initialize.
    pub table_index: TableIndex,
    /// Serialized offset expression.
    pub offset_expr: InitExpr,
    /// The values to write into the table elements.
    pub elements: Box<[FunctionIndex]>,
}

/// Most active segments have a single i32.const. Keep it in the descriptor.
#[derive(Clone, Debug, PartialEq, Eq, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[rkyv(derive(Debug, PartialEq, Eq))]
pub enum DataOffset {
    /// A signed i32.const, checked against the target memory at instantiation.
    Constant(i32),
    /// An expression evaluated for each instance, possibly using imported globals.
    Expression(InitExpr),
}

/// One active write, in module order. Its bytes follow the previous write's bytes.
#[derive(Debug, Clone, PartialEq, Eq, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[rkyv(derive(Debug))]
pub struct DataInitializer {
    /// Target linear memory.
    pub memory_index: MemoryIndex,
    /// Destination within that memory.
    pub offset: DataOffset,
    /// Number of bytes consumed from the shared payload.
    pub length: u32,
}

/// Active memory writes and their concatenated payload.
#[derive(Clone, Debug, Default, PartialEq, Eq, Archive, RkyvSerialize)]
#[rkyv(derive(Debug))]
pub struct DataInitializers {
    segments: Box<[DataInitializer]>,
    #[rkyv(with = crate::metadata::AsBox)]
    data: Bytes,
}

impl DataInitializers {
    /// The segment lengths must partition the entire payload, including empty writes.
    pub fn new(
        segments: Box<[DataInitializer]>,
        data: Bytes,
    ) -> Result<Self, crate::DeserializeError> {
        let remaining = segments.iter().try_fold(data.len(), |n, segment| {
            n.checked_sub(segment.length as usize)
        });
        if remaining != Some(0) {
            return Err(crate::DeserializeError::CorruptedBinary(
                "active segment lengths do not match the data payload".into(),
            ));
        }
        Ok(Self { segments, data })
    }

    /// Number of active segments.
    pub fn len(&self) -> usize {
        self.segments.len()
    }

    /// Whether the module has no active writes.
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Visit each write with its source bytes, preserving overlapping write order.
    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&DataInitializer, &[u8])> {
        let mut rest = self.data.as_ref();
        self.segments.iter().map(move |segment| {
            let (data, tail) = rest.split_at(segment.length as usize);
            rest = tail;
            (segment, data)
        })
    }
}

impl<D: rkyv::rancor::Fallible + crate::PayloadSource + ?Sized> RkyvDeserialize<DataInitializers, D>
    for ArchivedDataInitializers
where
    D::Error: rkyv::rancor::Source,
    rkyv::Archived<Box<[DataInitializer]>>: RkyvDeserialize<Box<[DataInitializer]>, D>,
{
    fn deserialize(&self, deserializer: &mut D) -> Result<DataInitializers, D::Error> {
        use rkyv::rancor::Source;
        let segments = self.segments.deserialize(deserializer)?;
        DataInitializers::new(segments, deserializer.payload(self.data.get()))
            .map_err(D::Error::new)
    }
}

#[cfg(feature = "enable-serde")]
impl Serialize for DataInitializers {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (&self.segments, serde_bytes::Bytes::new(&self.data)).serialize(serializer)
    }
}

#[cfg(feature = "enable-serde")]
impl<'de> Deserialize<'de> for DataInitializers {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let (segments, bytes): (Box<[DataInitializer]>, serde_bytes::ByteBuf) =
            Deserialize::deserialize(de)?;
        Self::new(segments, bytes.into_vec().into()).map_err(serde::de::Error::custom)
    }
}

#[cfg(feature = "artifact-size")]
impl loupe::MemoryUsage for DataInitializers {
    fn size_of_val(&self, tracker: &mut dyn loupe::MemoryUsageTracker) -> usize {
        size_of::<Bytes>() + self.segments.size_of_val(tracker) + self.data.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_invalid_active_payload_lengths() {
        for length in [0, 2, u32::MAX] {
            // Build invalid metadata here to test the decoder as well as the constructor.
            let invalid = DataInitializers {
                segments: Box::new([DataInitializer {
                    memory_index: MemoryIndex::from_u32(0),
                    offset: DataOffset::Constant(0),
                    length,
                }]),
                data: Bytes::from_static(b"x"),
            };
            let bytes = rkyv::to_bytes::<rkyv::rancor::Error>(&invalid).unwrap();
            assert!(rkyv::from_bytes::<DataInitializers, rkyv::rancor::Error>(&bytes).is_err());
        }
    }
}
