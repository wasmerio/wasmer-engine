use core::{fmt, marker::PhantomData, mem::MaybeUninit};

/// Raw representation of a WebAssembly value.
///
/// In most cases you will want to use the type-safe `Value` wrapper instead.
///
/// The fields are private so that a `RawValue` can only be constructed via
/// the provided constructors, which always initialize all 16 bytes. This
/// makes reading any of the fields (and comparing whole values) sound.
#[repr(C)]
#[derive(Copy, Clone)]
pub union RawValue {
    i32: i32,
    i64: i64,
    u32: u32,
    u64: u64,
    f32: f32,
    f64: f64,
    i128: i128,
    u128: u128,
    funcref: usize,
    externref: usize,
    exnref: u32,
    bytes: [u8; 16],
}

impl RawValue {
    #[inline]
    fn with_zeroed_bytes(f: impl FnOnce(&mut Self)) -> Self {
        let mut raw = Self::default();
        f(&mut raw);
        raw
    }

    /// Creates a `RawValue` holding a `funcref` pointer.
    #[inline]
    pub fn from_funcref(value: usize) -> Self {
        Self::with_zeroed_bytes(|raw| raw.funcref = value)
    }

    /// Creates a `RawValue` holding an `externref` handle.
    #[inline]
    pub fn from_externref(value: usize) -> Self {
        Self::with_zeroed_bytes(|raw| raw.externref = value)
    }

    /// Creates a `RawValue` holding an `exnref` handle.
    #[inline]
    pub fn from_exnref(value: u32) -> Self {
        Self::with_zeroed_bytes(|raw| raw.exnref = value)
    }
}

macro_rules! raw_value_conversions {
    ($($t:ty => $f:ident),* $(,)?) => ($(
        impl From<$t> for RawValue {
            #[inline]
            fn from(value: $t) -> Self {
                Self::with_zeroed_bytes(|raw| raw.$f = value)
            }
        }

        impl RawValue {
            #[doc = concat!("Returns the value interpreted as `", stringify!($t), "`.")]
            #[inline]
            pub fn $f(&self) -> $t {
                // SAFETY: all constructors initialize every byte and any bit
                // pattern is valid for this type.
                unsafe { self.$f }
            }
        }
    )*)
}

raw_value_conversions! {
    i32 => i32,
    i64 => i64,
    u32 => u32,
    u64 => u64,
    f32 => f32,
    f64 => f64,
    i128 => i128,
    u128 => u128,
    [u8; 16] => bytes,
}

impl RawValue {
    /// Returns the value interpreted as a `funcref` pointer.
    #[inline]
    pub fn funcref(&self) -> usize {
        // SAFETY: all constructors initialize every byte.
        unsafe { self.funcref }
    }

    /// Returns the value interpreted as an `externref` handle.
    #[inline]
    pub fn externref(&self) -> usize {
        // SAFETY: all constructors initialize every byte.
        unsafe { self.externref }
    }

    /// Returns the value interpreted as an `exnref` handle.
    #[inline]
    pub fn exnref(&self) -> u32 {
        // SAFETY: all constructors initialize every byte.
        unsafe { self.exnref }
    }
}

impl Default for RawValue {
    fn default() -> Self {
        Self { bytes: [0; 16] }
    }
}

impl fmt::Debug for RawValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawValue")
            .field("bytes", &self.bytes())
            .finish()
    }
}

macro_rules! partial_eq {
    ($($t:ty => $f:tt),*) => ($(
        impl PartialEq<$t> for RawValue {
            fn eq(&self, o: &$t) -> bool {
                self.$f() == *o
            }
        }
    )*)
}

partial_eq! {
    i32 => i32,
    u32 => u32,
    i64 => i64,
    u64 => u64,
    f32 => f32,
    f64 => f64,
    i128 => i128,
    u128 => u128
}

impl PartialEq for RawValue {
    fn eq(&self, o: &Self) -> bool {
        self.u128() == o.u128()
    }
}

/// Trait for a Value type. A Value type is a type that is always valid and may
/// be safely copied.
///
/// # Safety
///
/// To maintain safety, types which implement this trait must be valid for all
/// bit patterns. This means that it cannot contain enums, `bool`, references,
/// etc.
///
/// Concretely a `u32` is a Value type because every combination of 32 bits is
/// a valid `u32`. However a `bool` is _not_ a Value type because any bit patterns
/// other than `0` and `1` are invalid in Rust and may cause undefined behavior if
/// a `bool` is constructed from those bytes.
///
/// Additionally this trait has a method which zeros out any uninitializes bytes
/// prior to writing them to Wasm memory, which prevents information leaks into
/// the sandbox.
pub unsafe trait ValueType: Copy {
    /// This method is passed a byte slice which contains the byte
    /// representation of `self`. It must zero out any bytes which are
    /// uninitialized (e.g. padding bytes).
    fn zero_padding_bytes(&self, bytes: &mut [MaybeUninit<u8>]);
}

// Trivial implementations for primitive types and arrays of them.
macro_rules! primitives {
    ($($t:ident)*) => ($(
        unsafe impl ValueType for $t {
            #[inline]
            fn zero_padding_bytes(&self, _bytes: &mut [MaybeUninit<u8>]) {}
        }
        unsafe impl<const N: usize> ValueType for [$t; N] {
            #[inline]
            fn zero_padding_bytes(&self, _bytes: &mut [MaybeUninit<u8>]) {}
        }
    )*)
}
primitives! {
    bool
    i8 u8
    i16 u16
    i32 u32
    i64 u64
    i128 u128
    isize usize
    f32 f64
}

// This impl for PhantomData allows #[derive(ValueType)] to work with types
// that contain a PhantomData.
unsafe impl<T: ?Sized> ValueType for PhantomData<T> {
    #[inline]
    fn zero_padding_bytes(&self, _bytes: &mut [MaybeUninit<u8>]) {}
}

#[cfg(test)]
mod tests {
    use super::RawValue;

    #[test]
    fn raw_value_zero_initialized() {
        #[cfg(target_endian = "little")]
        {
            assert_eq!(RawValue::from(123i32), 123i64);
            assert_eq!(RawValue::from(0.0f32), 0i64);
            assert_eq!(RawValue::from(0.0f32), 0u128);

            const VAL: f64 = 123.456;
            assert_eq!(
                RawValue::from(VAL),
                u128::from(u64::from_ne_bytes(VAL.to_ne_bytes()))
            );
        }
    }
}
