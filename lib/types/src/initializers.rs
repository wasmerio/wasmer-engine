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

/// A memory index and offset within that memory where a data initialization
/// should be performed.
#[derive(Clone, Debug, PartialEq, Eq, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[rkyv(derive(Debug))]
pub struct DataInitializerLocation {
    /// The index of the memory to initialize.
    pub memory_index: MemoryIndex,

    /// Serialized offset expression.
    pub offset_expr: InitExpr,
}

/// Any struct that acts like a `DataInitializerLocation`.
#[allow(missing_docs)]
pub trait DataInitializerLocationLike {
    fn memory_index(&self) -> MemoryIndex;
    fn offset_expr(&self) -> InitExpr;
    /// Read a single i32.const without allocating an expression or evaluation stack.
    fn constant_offset(&self) -> Option<i32> {
        None
    }
}

impl DataInitializerLocationLike for &DataInitializerLocation {
    fn memory_index(&self) -> MemoryIndex {
        self.memory_index
    }

    fn offset_expr(&self) -> InitExpr {
        self.offset_expr.clone()
    }

    fn constant_offset(&self) -> Option<i32> {
        match self.offset_expr.ops() {
            [crate::InitExprOp::I32Const(value)] => Some(*value),
            _ => None,
        }
    }
}

impl DataInitializerLocationLike for &ArchivedDataInitializerLocation {
    #[inline]
    fn memory_index(&self) -> MemoryIndex {
        // The index is a scalar. Avoid creating a deserialization pool per segment.
        MemoryIndex::from_u32(self.memory_index.0.to_native())
    }

    fn offset_expr(&self) -> InitExpr {
        rkyv::deserialize::<_, rkyv::rancor::Error>(&self.offset_expr).unwrap()
    }

    #[inline]
    fn constant_offset(&self) -> Option<i32> {
        match self.offset_expr.ops.get() {
            [crate::types::ArchivedInitExprOp::I32Const(value)] => Some(value.to_native()),
            _ => None,
        }
    }
}

/// A data initializer for linear memory.
#[derive(Debug)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
pub struct DataInitializer<'data> {
    /// The location where the initialization is to be performed.
    pub location: DataInitializerLocation,

    /// The initialization data.
    pub data: &'data [u8],
}

/// A data initializer that owns a handle to its bytes.
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq, RkyvSerialize, RkyvDeserialize, Archive)]
#[rkyv(derive(Debug))]
pub struct OwnedDataInitializer {
    /// The location where the initialization is to be performed.
    pub location: DataInitializerLocation,

    /// Immutable data, possibly backed by the original artifact mapping.
    #[cfg_attr(feature = "enable-serde", serde(with = "serde_data"))]
    #[rkyv(with = crate::metadata::AsBox)]
    pub data: Bytes,
}

#[cfg(feature = "enable-serde")]
mod serde_data {
    use bytes::Bytes;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        data.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<Bytes, D::Error> {
        Vec::<u8>::deserialize(de).map(Bytes::from)
    }
}

#[cfg(feature = "artifact-size")]
impl loupe::MemoryUsage for OwnedDataInitializer {
    fn size_of_val(&self, tracker: &mut dyn loupe::MemoryUsageTracker) -> usize {
        std::mem::size_of_val(self)
            + self.data.len()
            + (self.location.size_of_val(tracker) - std::mem::size_of_val(&self.location))
    }
}

/// Any struct that acts like a `DataInitializer`.
#[allow(missing_docs)]
pub trait DataInitializerLike<'a> {
    type Location: DataInitializerLocationLike + Copy + 'a;

    fn location(&self) -> Self::Location;
    fn data(&self) -> &'a [u8];
}

impl OwnedDataInitializer {
    /// Creates a new `OwnedDataInitializer` from a `DataInitializer`.
    pub fn new(borrowed: &DataInitializer<'_>) -> Self {
        Self {
            location: borrowed.location.clone(),
            data: Bytes::copy_from_slice(borrowed.data),
        }
    }
}

impl<'a> DataInitializerLike<'a> for &'a DataInitializer<'_> {
    type Location = &'a DataInitializerLocation;

    fn location(&self) -> Self::Location {
        &self.location
    }

    fn data(&self) -> &'a [u8] {
        self.data
    }
}

impl<'a> DataInitializerLike<'a> for &'a OwnedDataInitializer {
    type Location = &'a DataInitializerLocation;

    fn location(&self) -> Self::Location {
        &self.location
    }

    fn data(&self) -> &'a [u8] {
        self.data.as_ref()
    }
}

impl<'a> DataInitializerLike<'a> for &'a ArchivedOwnedDataInitializer {
    type Location = &'a ArchivedDataInitializerLocation;

    fn location(&self) -> Self::Location {
        &self.location
    }

    #[inline]
    fn data(&self) -> &'a [u8] {
        self.data.as_ref()
    }
}
