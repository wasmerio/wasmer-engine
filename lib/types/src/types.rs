use crate::error::MemoryError;
use crate::indexes::{FunctionIndex, GlobalIndex};
use crate::units::Pages;
use std::borrow::Cow;
use std::boxed::Box;
use std::fmt;
use std::format;
use std::string::{String, ToString};
use std::vec::Vec;

use rkyv::{Archive, Deserialize as RkyvDeserialize, Serialize as RkyvSerialize};
#[cfg(feature = "enable-serde")]
use serde::{Deserialize, Serialize};

// Type Representations

// Value Types

/// A list of all possible value types in WebAssembly.
#[derive(Copy, Debug, Clone, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[derive(RkyvSerialize, RkyvDeserialize, Archive)]
#[rkyv(derive(Debug), compare(PartialEq))]
#[repr(u8)]
pub enum Type {
    /// Signed 32 bit integer.
    I32,
    /// Signed 64 bit integer.
    I64,
    /// Floating point 32 bit integer.
    F32,
    /// Floating point 64 bit integer.
    F64,
    /// A 128 bit number.
    V128,
    /// A reference to opaque data in the Wasm instance.
    ExternRef, /* = 128 */
    /// A reference to a Wasm function.
    FuncRef,
    /// A reference to a Wasm exception.
    ExceptionRef,
}

impl Type {
    /// Returns true if `Type` matches any of the numeric types. (e.g. `I32`,
    /// `I64`, `F32`, `F64`, `V128`).
    pub fn is_num(self) -> bool {
        matches!(
            self,
            Self::I32 | Self::I64 | Self::F32 | Self::F64 | Self::V128
        )
    }

    /// Returns true if `Type` matches either of the reference types.
    pub fn is_ref(self) -> bool {
        matches!(self, Self::ExternRef | Self::FuncRef | Self::ExceptionRef)
    }

    /// Returns the size of this type in bits.
    ///
    /// `pointer_width` is the size of a native pointer in bits and determines
    /// the size of `ExternRef` and `FuncRef`.
    pub const fn bit_size(self, pointer_width: usize) -> usize {
        match self {
            Self::I32 | Self::F32 | Self::ExceptionRef => 32,
            Self::I64 | Self::F64 => 64,
            Self::ExternRef | Self::FuncRef => pointer_width,
            Self::V128 => 128,
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

/// The WebAssembly V128 type
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[derive(RkyvSerialize, RkyvDeserialize, Archive)]
#[rkyv(derive(Debug), compare(PartialEq))]
pub struct V128(pub(crate) [u8; 16]);

#[cfg(feature = "artifact-size")]
impl loupe::MemoryUsage for V128 {
    fn size_of_val(&self, _tracker: &mut dyn loupe::MemoryUsageTracker) -> usize {
        size_of_val(self)
    }
}

impl V128 {
    /// Get the bytes corresponding to the V128 value
    pub fn bytes(&self) -> &[u8; 16] {
        &self.0
    }
    /// Iterate over the bytes in the constant.
    pub fn iter(&self) -> impl Iterator<Item = &u8> {
        self.0.iter()
    }

    /// Convert the immediate into a vector.
    pub fn to_vec(self) -> Vec<u8> {
        self.0.to_vec()
    }

    /// Convert the immediate into a slice.
    pub fn as_slice(&self) -> &[u8] {
        &self.0[..]
    }
}

impl From<[u8; 16]> for V128 {
    fn from(array: [u8; 16]) -> Self {
        Self(array)
    }
}

impl From<&[u8]> for V128 {
    fn from(slice: &[u8]) -> Self {
        assert_eq!(slice.len(), 16);
        let mut buffer = [0; 16];
        buffer.copy_from_slice(slice);
        Self(buffer)
    }
}

// External Types

/// A list of all possible types which can be externally referenced from a
/// WebAssembly module.
///
/// This list can be found in [`ImportType`] or [`ExportType`], so these types
/// can either be imported or exported.
#[derive(Debug, Clone, PartialEq, Eq, Hash, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[rkyv(derive(Debug))]
pub enum ExternType {
    /// This external type is the type of a WebAssembly function.
    Function(FunctionType),
    /// This external type is the type of a WebAssembly global.
    Global(GlobalType),
    /// This external type is the type of a WebAssembly table.
    Table(TableType),
    /// This external type is the type of a WebAssembly memory.
    Memory(MemoryType),
    /// This external type is the type of a WebAssembly tag.
    Tag(TagType),
}

fn is_global_compatible(exported: GlobalType, imported: GlobalType) -> bool {
    let GlobalType {
        ty: exported_ty,
        mutability: exported_mutability,
    } = exported;
    let GlobalType {
        ty: imported_ty,
        mutability: imported_mutability,
    } = imported;

    exported_ty == imported_ty && imported_mutability == exported_mutability
}

fn is_table_compatible(
    exported: &TableType,
    imported: &TableType,
    imported_runtime_size: Option<u32>,
) -> bool {
    let TableType {
        ty: exported_ty,
        minimum: exported_minimum,
        maximum: exported_maximum,
        ..
    } = exported;
    let TableType {
        ty: imported_ty,
        minimum: imported_minimum,
        maximum: imported_maximum,
        ..
    } = imported;

    exported_ty == imported_ty
        && *imported_minimum <= imported_runtime_size.unwrap_or(*exported_minimum)
        && (imported_maximum.is_none()
            || (!exported_maximum.is_none()
                && imported_maximum.unwrap() >= exported_maximum.unwrap()))
}

fn is_memory_compatible(
    exported: &MemoryType,
    imported: &MemoryType,
    imported_runtime_size: Option<u32>,
) -> bool {
    let MemoryType {
        minimum: exported_minimum,
        maximum: exported_maximum,
        shared: exported_shared,
    } = exported;
    let MemoryType {
        minimum: imported_minimum,
        maximum: imported_maximum,
        shared: imported_shared,
    } = imported;

    imported_minimum.pages() <= imported_runtime_size.unwrap_or(exported_minimum.pages())
        && (imported_maximum.is_none()
            || (!exported_maximum.is_none()
                && imported_maximum.unwrap() >= exported_maximum.unwrap()))
        && exported_shared == imported_shared
}

macro_rules! accessors {
    ($(($variant:ident($ty:ty) $get:ident $unwrap:ident))*) => ($(
        /// Attempt to return the underlying type of this external type,
        /// returning `None` if it is a different type.
        pub fn $get(&self) -> Option<&$ty> {
            if let Self::$variant(e) = self {
                Some(e)
            } else {
                None
            }
        }

        /// Returns the underlying descriptor of this [`ExternType`], panicking
        /// if it is a different type.
        ///
        /// # Panics
        ///
        /// Panics if `self` is not of the right type.
        pub fn $unwrap(&self) -> &$ty {
            self.$get().expect(concat!("expected ", stringify!($ty)))
        }
    )*)
}

impl ExternType {
    accessors! {
        (Function(FunctionType) func unwrap_func)
        (Global(GlobalType) global unwrap_global)
        (Table(TableType) table unwrap_table)
        (Memory(MemoryType) memory unwrap_memory)
        (Tag(TagType) tag unwrap_tag)
    }
    /// Check if two externs are compatible
    pub fn is_compatible_with(&self, other: &Self, runtime_size: Option<u32>) -> bool {
        match (self, other) {
            (Self::Function(a), Self::Function(b)) => a == b,
            (Self::Global(a), Self::Global(b)) => is_global_compatible(*a, *b),
            (Self::Table(a), Self::Table(b)) => is_table_compatible(a, b, runtime_size),
            (Self::Memory(a), Self::Memory(b)) => is_memory_compatible(a, b, runtime_size),
            (Self::Tag(a), Self::Tag(b)) => a == b,
            // The rest of possibilities, are not compatible
            _ => false,
        }
    }
}

// TODO: `shrink_to_fit` these or change it to `Box<[Type]>` if not using
// Cow or something else
/// The signature of a function that is either implemented
/// in a Wasm module or exposed to Wasm by the host.
///
/// WebAssembly functions can have 0 or more parameters and results.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[derive(RkyvSerialize, RkyvDeserialize, Archive)]
#[rkyv(derive(Debug))]
pub struct FunctionType {
    /// The parameters of the function
    params: Box<[Type]>,
    /// The return values of the function
    results: Box<[Type]>,
}

impl FunctionType {
    /// Creates a new Function Type with the given parameter and return types.
    pub fn new<Params, Returns>(params: Params, returns: Returns) -> Self
    where
        Params: Into<Box<[Type]>>,
        Returns: Into<Box<[Type]>>,
    {
        Self {
            params: params.into(),
            results: returns.into(),
        }
    }

    /// Parameter types.
    pub fn params(&self) -> &[Type] {
        &self.params
    }

    /// Return types.
    pub fn results(&self) -> &[Type] {
        &self.results
    }

    /// Returns a stable 64-bit BLAKE3 signature hash derived from the Wasm value types.
    pub fn signature_hash(&self) -> u64 {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.results.len().to_le_bytes());
        hasher.update(&self.params.len().to_le_bytes());
        for ty in self.results.iter().chain(self.params.iter()) {
            hasher.update(&[*ty as u8]);
        }
        let mut hash = [0; 8];
        hasher.finalize_xof().fill(&mut hash);
        u64::from_le_bytes(hash)
    }
}

impl fmt::Display for FunctionType {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let params = self
            .params
            .iter()
            .map(|p| format!("{p:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        let results = self
            .results
            .iter()
            .map(|p| format!("{p:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        write!(f, "[{params}] -> [{results}]")
    }
}

// Macro needed until https://rust-lang.github.io/rfcs/2000-const-generics.html is stable.
// See https://users.rust-lang.org/t/how-to-implement-trait-for-fixed-size-array-of-any-size/31494
macro_rules! implement_from_pair_to_functiontype {
    ($($N:literal,$M:literal)+) => {
        $(
            impl From<([Type; $N], [Type; $M])> for FunctionType {
                fn from(pair: ([Type; $N], [Type; $M])) -> Self {
                    Self::new(pair.0, pair.1)
                }
            }
        )+
    }
}

implement_from_pair_to_functiontype! {
    0,0 0,1 0,2 0,3 0,4 0,5 0,6 0,7 0,8 0,9
    1,0 1,1 1,2 1,3 1,4 1,5 1,6 1,7 1,8 1,9
    2,0 2,1 2,2 2,3 2,4 2,5 2,6 2,7 2,8 2,9
    3,0 3,1 3,2 3,3 3,4 3,5 3,6 3,7 3,8 3,9
    4,0 4,1 4,2 4,3 4,4 4,5 4,6 4,7 4,8 4,9
    5,0 5,1 5,2 5,3 5,4 5,5 5,6 5,7 5,8 5,9
    6,0 6,1 6,2 6,3 6,4 6,5 6,6 6,7 6,8 6,9
    7,0 7,1 7,2 7,3 7,4 7,5 7,6 7,7 7,8 7,9
    8,0 8,1 8,2 8,3 8,4 8,5 8,6 8,7 8,8 8,9
    9,0 9,1 9,2 9,3 9,4 9,5 9,6 9,7 9,8 9,9
}

impl From<&Self> for FunctionType {
    fn from(as_ref: &Self) -> Self {
        as_ref.clone()
    }
}

/// Indicator of whether a global is mutable or not
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[rkyv(derive(Debug), compare(PartialOrd, PartialEq))]
#[repr(u8)]
pub enum Mutability {
    /// The global is constant and its value does not change
    Const,
    /// The value of the global can change over time
    Var,
}

impl Mutability {
    /// Returns a boolean indicating if the enum is set to mutable.
    pub fn is_mutable(self) -> bool {
        self.into()
    }
}

impl From<bool> for Mutability {
    fn from(value: bool) -> Self {
        if value { Self::Var } else { Self::Const }
    }
}

impl From<Mutability> for bool {
    fn from(value: Mutability) -> Self {
        match value {
            Mutability::Var => true,
            Mutability::Const => false,
        }
    }
}

/// WebAssembly global.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[rkyv(derive(Debug), compare(PartialEq))]
pub struct GlobalType {
    /// The type of the value stored in the global.
    pub ty: Type,
    /// A flag indicating whether the value may change at runtime.
    pub mutability: Mutability,
}

// Global Types

/// A WebAssembly global descriptor.
///
/// This type describes an instance of a global in a WebAssembly
/// module. Globals are local to an `Instance` and are either
/// immutable or mutable.
impl GlobalType {
    /// Create a new Global variable
    /// # Usage:
    /// ```
    /// use wasmer_types::{GlobalType, Type, Mutability};
    ///
    /// // An I32 constant global
    /// let global = GlobalType::new(Type::I32, Mutability::Const);
    /// // An I64 mutable global
    /// let global = GlobalType::new(Type::I64, Mutability::Var);
    /// ```
    pub fn new(ty: Type, mutability: Mutability) -> Self {
        Self { ty, mutability }
    }
}

impl fmt::Display for GlobalType {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mutability = match self.mutability {
            Mutability::Const => "constant",
            Mutability::Var => "mutable",
        };
        write!(f, "{} ({})", self.ty, mutability)
    }
}

/// An initializer expression for globals, element offsets and data offsets.
#[derive(Debug, Clone, PartialEq, Eq, Hash, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[rkyv(derive(Debug, PartialEq, Eq), compare(PartialEq))]
pub enum InitExpr {
    /// The common single i32.const offset, stored without an operator allocation.
    I32Const(i32),
    /// Operators in stack-machine order, excluding the terminating end.
    Ops(Box<[InitExprOp]>),
}

impl InitExpr {
    /// Creates an initializer from its operators.
    pub fn new(ops: impl Into<Box<[InitExprOp]>>) -> Self {
        let ops = ops.into();
        match &*ops {
            [InitExprOp::I32Const(value)] => Self::I32Const(*value),
            _ => Self::Ops(ops),
        }
    }
}

/// Supported operators in serialized init expressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[rkyv(derive(Debug, PartialEq, Eq), compare(PartialEq))]
#[repr(u8)]
pub enum InitExprOp {
    /// A `global.get` of an `i32` global.
    GlobalGetI32(GlobalIndex),
    /// A `global.get` of an `i64` global.
    GlobalGetI64(GlobalIndex),
    /// An `i32.const`.
    I32Const(i32),
    /// An `i32.add`.
    I32Add,
    /// An `i32.sub`.
    I32Sub,
    /// An `i32.mul`.
    I32Mul,
    /// An `i64.const`.
    I64Const(i64),
    /// An `i64.add`.
    I64Add,
    /// An `i64.sub`.
    I64Sub,
    /// An `i64.mul`.
    I64Mul,
}

impl InitExprOp {
    /// Return true if the expression is 32-bit
    pub fn is_32bit_expression(&self) -> bool {
        match self {
            Self::GlobalGetI32(..)
            | Self::I32Const(_)
            | Self::I32Add
            | Self::I32Sub
            | Self::I32Mul => true,
            Self::GlobalGetI64(_)
            | Self::I64Const(_)
            | Self::I64Add
            | Self::I64Sub
            | Self::I64Mul => false,
        }
    }
}

/// Globals are initialized via `const` operators, references, or a serialized
/// expression.
#[derive(Debug, Clone, PartialEq, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[rkyv(derive(Debug), compare(PartialEq))]
#[repr(u8)]
pub enum GlobalInit {
    /// An `i32.const`.
    I32Const(i32),
    /// An `i64.const`.
    I64Const(i64),
    /// An `f32.const`.
    F32Const(f32),
    /// An `f64.const`.
    F64Const(f64),
    /// A `v128.const`.
    V128Const(V128),
    /// A `global.get` of another global.
    GetGlobal(GlobalIndex),
    // TODO(reftypes): `ref.null func` and `ref.null extern` seem to be 2 different
    // things: we need to handle both. Perhaps this handled in context by the
    // global knowing its own type?
    /// A `ref.null`.
    RefNullConst,
    /// A `ref.func <index>`.
    RefFunc(FunctionIndex),
    /// A serialized init expression.
    Expr(InitExpr),
}

// Tag Types

/// The kind of a tag.
///
/// Currently, tags can only express exceptions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[derive(RkyvSerialize, RkyvDeserialize, Archive)]
#[rkyv(derive(Debug))]
pub enum TagKind {
    /// This tag's event is an exception.
    Exception,
}

/// The signature of a tag that is either implemented
/// in a Wasm module or exposed to Wasm by the host.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[derive(RkyvSerialize, RkyvDeserialize, Archive)]
#[rkyv(derive(Debug))]
pub struct TagType {
    /// The kind of the tag.
    pub kind: TagKind,
    /// The parameters of the tag
    pub params: Box<[Type]>,
}

impl TagType {
    /// Creates a new [`TagType`] with the given kind, parameter and return types.
    pub fn new<Params>(kind: TagKind, params: Params) -> Self
    where
        Params: Into<Box<[Type]>>,
    {
        Self {
            kind,
            params: params.into(),
        }
    }

    /// Parameter types.
    pub fn params(&self) -> &[Type] {
        &self.params
    }

    /// Create a new [`TagType`] with the given kind and the associated type.
    pub fn from_fn_type(kind: TagKind, ty: FunctionType) -> Self {
        Self {
            kind,
            params: ty.params().into(),
        }
    }
}

impl fmt::Display for TagType {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "({:?}) {:?}", self.kind, self.params(),)
    }
}

// Table Types

/// A descriptor for a table in a WebAssembly module.
///
/// Tables are contiguous chunks of a specific element, typically a `funcref` or
/// an `externref`. The most common use for tables is a function table through
/// which `call_indirect` can invoke other functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[derive(RkyvSerialize, RkyvDeserialize, Archive)]
#[rkyv(derive(Debug))]
pub struct TableType {
    ty: Type,
    minimum: u32,
    maximum: Option<u32>,
}

impl TableType {
    /// Creates a new table descriptor which will contain the specified
    /// `element` and have the `limits` applied to its length.
    pub fn new(ty: Type, minimum: u32, maximum: Option<u32>) -> Self {
        Self {
            ty,
            minimum,
            maximum,
        }
    }

    /// The type of data stored in elements of the table.
    #[inline]
    pub fn ty(&self) -> Type {
        self.ty
    }

    /// The minimum number of elements in the table.
    #[inline]
    pub fn minimum(&self) -> u32 {
        self.minimum
    }

    /// The maximum number of elements in the table, if it has one.
    #[inline]
    pub fn maximum(&self) -> Option<u32> {
        self.maximum
    }

    /// Return true if it's a function reference table with a fixed number of elements.
    pub fn is_fixed_funcref_table(&self) -> bool {
        matches!(self.ty, Type::FuncRef) && self.maximum == Some(self.minimum)
    }
}

impl fmt::Display for TableType {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if let Some(maximum) = self.maximum {
            write!(f, "{} ({}..{})", self.ty, self.minimum, maximum)
        } else {
            write!(f, "{} ({}..)", self.ty, self.minimum)
        }
    }
}

// Memory Types

/// A descriptor for a WebAssembly memory type.
///
/// Memories are described in units of pages (64KB) and represent contiguous
/// chunks of addressable memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[derive(RkyvSerialize, RkyvDeserialize, Archive)]
#[rkyv(derive(Debug))]
pub struct MemoryType {
    minimum: Pages,
    maximum: Option<Pages>,
    shared: bool,
}

impl MemoryType {
    /// Creates a new descriptor for a WebAssembly memory given the specified
    /// limits of the memory, in [`Pages`] or as a number of pages such as a `u32`.
    ///
    /// Limits in [`Pages`] cannot fail (the error is [`std::convert::Infallible`]),
    /// so `let Ok(ty) = MemoryType::new(Pages::ONE, None, false);` needs no unwrap.
    ///
    /// # Errors
    ///
    /// If a limit is a number above [`crate::WASM_MAX_PAGES`]
    /// ([`crate::PagesError::PageCountOutOfRange`]).
    pub fn new<IntoPages>(
        minimum: IntoPages,
        maximum: Option<IntoPages>,
        shared: bool,
    ) -> Result<Self, IntoPages::Error>
    where
        IntoPages: TryInto<Pages>,
    {
        Ok(Self {
            minimum: minimum.try_into()?,
            maximum: maximum.map(TryInto::try_into).transpose()?,
            shared,
        })
    }

    /// The minimum number of pages in the memory.
    #[inline]
    pub fn minimum(&self) -> Pages {
        self.minimum
    }

    /// The maximum number of pages in the memory, if it has one.
    #[inline]
    pub fn maximum(&self) -> Option<Pages> {
        self.maximum
    }

    /// Whether the memory may be shared between multiple threads.
    #[inline]
    pub fn is_shared(&self) -> bool {
        self.shared
    }

    /// Creates a [`MemoryTypeBuilder`], which names each property of the
    /// memory type and checks them together.
    pub fn builder() -> MemoryTypeBuilder {
        MemoryTypeBuilder::new()
    }
}

/// A builder for [`MemoryType`]s.
///
/// The sizes are plain page counts. When you're done configuring, get the
/// [`MemoryType`] by calling the [`build`](Self::build) method, which checks
/// that a memory can have it.
///
/// # Example
///
/// ```
/// use wasmer_types::{MemoryType, MemoryTypeBuilder};
///
/// # fn main() -> Result<(), wasmer_types::MemoryError> {
/// let memory_type = MemoryTypeBuilder::new()
///     // Set the minimum size, in pages.
///     .min(1)
///     // Set the maximum size, in pages.
///     .max(Some(16))
///     // Let threads share the memory.
///     .shared(true)
///     // Get the memory type.
///     .build()?;
///
/// assert_eq!(memory_type.minimum().pages(), 1);
/// assert_eq!(memory_type.maximum().map(|max| max.pages()), Some(16));
/// assert!(memory_type.is_shared());
///
/// // A shared memory needs a maximum size.
/// assert!(MemoryType::builder().shared(true).build().is_err());
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Default)]
pub struct MemoryTypeBuilder {
    minimum: u32,
    maximum: Option<u32>,
    shared: bool,
}

impl MemoryTypeBuilder {
    /// Creates a new builder for a [`MemoryType`] with the default settings.
    ///
    /// By default memory types have the following properties:
    ///
    /// * The minimum memory size is 0 pages.
    /// * The maximum memory size is unspecified.
    /// * The memory is not shared.
    ///
    /// Each option can be configured through the methods on the returned
    /// builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the minimum size, in units of pages, for the memory type being
    /// built.
    ///
    /// The default minimum is `0`.
    pub fn min(&mut self, minimum: u32) -> &mut Self {
        self.minimum = minimum;
        self
    }

    /// Sets the maximum size, in units of pages, for the memory type being
    /// built.
    ///
    /// The default maximum is `None`.
    pub fn max(&mut self, maximum: Option<u32>) -> &mut Self {
        self.maximum = maximum;
        self
    }

    /// Sets whether the memory type being built may be shared between
    /// threads.
    ///
    /// The default is `false`, aka unshared. A shared memory must have a
    /// maximum size.
    pub fn shared(&mut self, shared: bool) -> &mut Self {
        self.shared = shared;
        self
    }

    /// Returns the memory type that this builder has been building.
    ///
    /// # Errors
    ///
    /// Returns [`MemoryError::InvalidMemory`] if no memory can have the
    /// configured type: if the minimum or the maximum size is more than
    /// [`Pages::max_value`], if the maximum size is less than the minimum
    /// size, or if the memory is shared and has no maximum size.
    pub fn build(&self) -> Result<MemoryType, MemoryError> {
        let invalid = |reason: String| MemoryError::InvalidMemory { reason };
        let pages = |limit: &str, count: u32| {
            Pages::try_from_pages(count).map_err(|_| {
                invalid(format!(
                    "the {limit} ({count} pages) is more than a memory can have ({} pages)",
                    Pages::max_value().pages()
                ))
            })
        };

        let minimum = pages("minimum", self.minimum)?;
        let maximum = self
            .maximum
            .map(|maximum| pages("maximum", maximum))
            .transpose()?;
        match maximum {
            Some(maximum) if maximum < minimum => Err(invalid(format!(
                "the maximum ({} pages) is less than the minimum ({} pages)",
                maximum.pages(),
                minimum.pages()
            ))),
            None if self.shared => Err(invalid(
                "a shared memory must have a maximum size".to_string(),
            )),
            _ => Ok(MemoryType {
                minimum,
                maximum,
                shared: self.shared,
            }),
        }
    }
}

impl fmt::Display for MemoryType {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let shared = if self.shared { "shared" } else { "not shared" };
        if let Some(maximum) = self.maximum {
            write!(f, "{} ({:?}..{:?})", shared, self.minimum, maximum)
        } else {
            write!(f, "{} ({:?}..)", shared, self.minimum)
        }
    }
}

// Import Types

/// A descriptor for an imported value into a wasm module.
///
/// This type is primarily accessed from the `Module::imports`
/// API. Each `ImportType` describes an import into the wasm module
/// with the module/name that it's imported from as well as the type
/// of item that's being imported.
#[derive(Debug, Clone, PartialEq, Eq, Hash, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
pub struct ImportType<T = ExternType> {
    #[rkyv(with = rkyv::with::AsOwned)]
    module: Cow<'static, str>,
    #[rkyv(with = rkyv::with::AsOwned)]
    name: Cow<'static, str>,
    ty: T,
}

impl<T> ImportType<T> {
    /// Creates a new import descriptor which comes from `module` and `name` and
    /// is of type `ty`. Static strings are borrowed and owned strings are moved.
    pub fn new(
        module: impl Into<Cow<'static, str>>,
        name: impl Into<Cow<'static, str>>,
        ty: T,
    ) -> Self {
        Self {
            module: module.into(),
            name: name.into(),
            ty,
        }
    }

    /// Consumes the descriptor and returns its module, name, and type.
    pub fn into_parts(self) -> (Cow<'static, str>, Cow<'static, str>, T) {
        (self.module, self.name, self.ty)
    }

    /// Returns the module name that this import is expected to come from.
    pub fn module(&self) -> &str {
        &self.module
    }

    /// Returns the field name of the module that this import is expected to
    /// come from.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the expected type of this import.
    pub fn ty(&self) -> &T {
        &self.ty
    }
}

// Export Types

/// A descriptor for an exported WebAssembly value.
///
/// This type is primarily accessed from the `Module::exports`
/// accessor and describes what names are exported from a wasm module
/// and the type of the item that is exported.
///
/// The `<T>` refefers to `ExternType`, however it can also refer to use
/// `MemoryType`, `TableType`, `FunctionType` and `GlobalType` for ease of
/// use.
#[derive(Debug, Clone, PartialEq, Eq, Hash, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
pub struct ExportType<T = ExternType> {
    name: String,
    ty: T,
}

impl<T> ExportType<T> {
    /// Creates a new export which is exported with the given `name` and has the
    /// given `ty`.
    pub fn new(name: &str, ty: T) -> Self {
        Self {
            name: name.to_string(),
            ty,
        }
    }

    /// Returns the name by which this export is known by.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the type of this export.
    pub fn ty(&self) -> &T {
        &self.ty
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_type_borrows_static_names_and_moves_owned_names() {
        let name = String::from("function");
        let name_ptr = name.as_ptr();
        let import = ImportType::new("env", name, Type::I32);
        assert_eq!(import.module(), "env");
        assert_eq!(import.name(), "function");
        assert_eq!(import.ty(), &Type::I32);

        let (module, name, _) = import.into_parts();
        assert!(matches!(module, Cow::Borrowed("env")));
        assert!(matches!(name, Cow::Owned(ref name) if name.as_ptr() == name_ptr));
    }

    #[test]
    fn a_table_type_is_read_through_its_accessors() {
        let ty = TableType::new(Type::FuncRef, 2, Some(8));
        assert_eq!(ty.ty(), Type::FuncRef);
        assert_eq!(ty.minimum(), 2);
        assert_eq!(ty.maximum(), Some(8));
    }

    #[test]
    fn a_memory_type_takes_pages_without_failing_and_checks_numbers() {
        let four = Pages::try_from(4u32).unwrap();
        let Ok(ty) = MemoryType::new(Pages::ONE, Some(four), true);
        assert_eq!(ty.minimum(), Pages::ONE);
        assert_eq!(ty.maximum(), Some(four));
        assert!(ty.is_shared());
        assert_eq!(MemoryType::new(1u32, Some(4), true), Ok(ty));
        assert_eq!(
            MemoryType::new(1u32, Some(crate::WASM_MAX_PAGES + 1), false),
            Err(crate::PagesError::PageCountOutOfRange)
        );
    }

    const VOID_TO_VOID: ([Type; 0], [Type; 0]) = ([], []);
    const I32_I32_TO_VOID: ([Type; 2], [Type; 0]) = ([Type::I32, Type::I32], []);
    const V128_I64_TO_I32: ([Type; 2], [Type; 1]) = ([Type::V128, Type::I64], [Type::I32]);
    const NINE_V128_TO_NINE_I32: ([Type; 9], [Type; 9]) = ([Type::V128; 9], [Type::I32; 9]);

    #[test]
    fn convert_tuple_to_functiontype() {
        let ty: FunctionType = VOID_TO_VOID.into();
        assert_eq!(ty.params().len(), 0);
        assert_eq!(ty.results().len(), 0);

        let ty: FunctionType = I32_I32_TO_VOID.into();
        assert_eq!(ty.params().len(), 2);
        assert_eq!(ty.params()[0], Type::I32);
        assert_eq!(ty.params()[1], Type::I32);
        assert_eq!(ty.results().len(), 0);

        let ty: FunctionType = V128_I64_TO_I32.into();
        assert_eq!(ty.params().len(), 2);
        assert_eq!(ty.params()[0], Type::V128);
        assert_eq!(ty.params()[1], Type::I64);
        assert_eq!(ty.results().len(), 1);
        assert_eq!(ty.results()[0], Type::I32);

        let ty: FunctionType = NINE_V128_TO_NINE_I32.into();
        assert_eq!(ty.params().len(), 9);
        assert_eq!(ty.results().len(), 9);
    }

    #[test]
    fn memory_type_builder_checks_what_it_builds() {
        // What `MemoryType::new` makes of the same numbers of pages.
        let ty = |minimum: u32, maximum: Option<u32>, shared| {
            MemoryType::new(minimum, maximum, shared).map_err(|_| MemoryError::MemoryNotShared)
        };
        let reason = |builder: &MemoryTypeBuilder| match builder.build() {
            Err(MemoryError::InvalidMemory { reason }) => reason,
            other => panic!("expected an invalid memory, got {other:?}"),
        };

        // The defaults: no page, no maximum, not shared.
        assert_eq!(MemoryTypeBuilder::new().build(), ty(0, None, false));
        assert_eq!(
            MemoryType::builder()
                .min(1)
                .max(Some(16))
                .shared(true)
                .build(),
            ty(1, Some(16), true)
        );
        // A setting can be set again, and the builder used more than once.
        let mut builder = MemoryType::builder();
        builder.min(2).max(Some(4)).max(None);
        assert_eq!(builder.build(), ty(2, None, false));
        assert_eq!(builder.min(3).build(), ty(3, None, false));

        // As large as a memory gets, and one page more.
        let max = Pages::max_value();
        assert_eq!(
            MemoryType::builder()
                .min(max.pages())
                .max(Some(max.pages()))
                .build(),
            ty(max.pages(), Some(max.pages()), false)
        );
        assert_eq!(
            reason(MemoryType::builder().min(max.pages() + 1)),
            "the minimum (65537 pages) is more than a memory can have (65536 pages)"
        );
        assert_eq!(
            reason(MemoryType::builder().max(Some(u32::MAX))),
            "the maximum (4294967295 pages) is more than a memory can have (65536 pages)"
        );

        // A maximum under the minimum, and a shared memory without one.
        assert_eq!(
            reason(MemoryType::builder().min(2).max(Some(1))),
            "the maximum (1 pages) is less than the minimum (2 pages)"
        );
        assert_eq!(
            reason(MemoryType::builder().min(1).shared(true)),
            "a shared memory must have a maximum size"
        );
    }

    #[test]
    fn extern_type_gives_its_tag() {
        let tag = TagType::new(TagKind::Exception, [Type::I32]);
        let ty = ExternType::Tag(tag.clone());
        assert_eq!(ty.tag(), Some(&tag));
        assert_eq!(ty.unwrap_tag(), &tag);
        assert_eq!(ty.func(), None);

        let ty = ExternType::Global(GlobalType::new(Type::I32, Mutability::Const));
        assert_eq!(ty.tag(), None);
    }

    #[test]
    fn signature_hash_is_stable() {
        let ty: FunctionType = ([Type::I32, Type::F64], [Type::ExternRef]).into();
        assert_eq!(ty.signature_hash(), ty.signature_hash());
    }

    #[test]
    fn signature_hash_distinguishes() {
        let left: FunctionType = ([Type::I32], [Type::I64]).into();
        let right: FunctionType = ([Type::I64], [Type::I32]).into();
        assert_ne!(left.signature_hash(), right.signature_hash());

        let left: FunctionType = ([], [Type::I32, Type::I64]).into();
        let right: FunctionType = ([Type::I32], [Type::I64]).into();
        assert_ne!(left.signature_hash(), right.signature_hash());
    }
}
