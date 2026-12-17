use rkyv::{Archive, Deserialize as RkyvDeserialize, Serialize as RkyvSerialize};
#[cfg(feature = "enable-serde")]
use serde::{Deserialize, Serialize};

/// Implementation style of a WebAssembly table.
///
/// Signatures are stored in the table and checked in the caller.
#[derive(
    Debug, Default, Clone, Copy, Hash, PartialEq, Eq, RkyvSerialize, RkyvDeserialize, Archive,
)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[rkyv(derive(Debug))]
pub struct TableStyle {
    /// Result of the mutability analysis, or `None` if the table was not analyzed.
    pub mutability: Option<TableMutabilityAnalysis>,
    /// Whether the compiler uses readonly codegen for this table: it is a fixed
    /// `funcref` table that nothing changes after instantiation.
    readonly_codegen: bool,
}

/// Result of the mutability analysis of a table.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[repr(u8)]
#[rkyv(derive(Debug))]
pub enum TableMutabilityAnalysis {
    /// A function body modifies the table (e.g. `table.set`, `table.fill`).
    ModifiedByBody,
    /// No function body modifies the table, but the table does not allow readonly codegen.
    NotModifiedByBody,
    /// No function body modifies the table and it is a local, fixed,
    /// non-exported funcref table, fully initialized with local functions:
    /// it can use readonly codegen.
    ReadonlyEligible,
}

impl TableStyle {
    /// Whether the compiler uses readonly codegen for this table.
    #[inline]
    pub fn readonly_codegen(&self) -> bool {
        self.readonly_codegen
    }

    /// Set whether the compiler uses readonly codegen for this table.
    pub fn set_readonly_codegen(&mut self, value: bool) {
        self.readonly_codegen = value;
    }
}
