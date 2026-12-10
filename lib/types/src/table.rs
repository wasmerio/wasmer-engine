use rkyv::{Archive, Deserialize as RkyvDeserialize, Serialize as RkyvSerialize};
#[cfg(feature = "enable-serde")]
use serde::{Deserialize, Serialize};

/// Implementation styles for WebAssembly tables.
#[derive(Debug, Clone, Hash, PartialEq, Eq, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[repr(u8)]
#[rkyv(derive(Debug))]
pub enum TableStyle {
    /// Signatures are stored in the table and checked in the caller.
    CallerChecksSignature,
    /// As [`TableStyle::CallerChecksSignature`], for a fixed `funcref` table
    /// that nothing changes after instantiation and whose elements past the
    /// first are all functions of its own module: a call through it needs no
    /// null check, and runs with the caller's instance.
    ReadonlyCallerChecksSignature,
}

impl TableStyle {
    /// Whether the table is known to be immutable at runtime.
    #[inline]
    pub fn is_readonly(&self) -> bool {
        matches!(self, Self::ReadonlyCallerChecksSignature)
    }
}
