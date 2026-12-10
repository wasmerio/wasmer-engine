//! What the WebAssembly C API extensions for shared memories do to a memory.
//!
//! The native C API and the `wasm_c_api_v0` imports both reach a memory
//! through these, so that a guest of the C API gets what a native embedder
//! gets.

use std::{
    sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering},
    time::Duration,
};

use wasmer_api::{AsStoreRef, Memory, MemoryLocation, MemoryType, Pages, SharedMemory};

/// What [`wait`] returns when it was woken by a notify.
pub const WAIT_OK: i32 = 0;
/// What [`wait`] returns when the location did not hold the expected value.
pub const WAIT_NOT_EQUAL: i32 = 1;
/// What [`wait`] returns when the timeout elapsed.
pub const WAIT_TIMED_OUT: i32 = 2;
/// What [`wait`] and [`notify`] return when they could not run.
pub const ATOMICS_ERROR: i32 = -1;

/// An operation of [`atomic`]. The values are the ABI of
/// `wasm_memory_atomic`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtomicOp {
    /// Adds the value, wrapping.
    Add = 0,
    /// Bitwise and.
    And = 1,
    /// Bitwise or.
    Or = 2,
    /// Subtracts the value, wrapping.
    Sub = 3,
    /// Bitwise exclusive or.
    Xor = 4,
    /// Replaces the value.
    Exchange = 5,
    /// Replaces the value with the replacement if it equals the value.
    CompareExchange = 6,
    /// Reads the value.
    Load = 7,
    /// Writes the value.
    Store = 8,
}

impl AtomicOp {
    /// The operation a raw `wasm_memory_atomic` operation stands for.
    pub fn from_raw(raw: i32) -> Option<Self> {
        Some(match raw {
            0 => Self::Add,
            1 => Self::And,
            2 => Self::Or,
            3 => Self::Sub,
            4 => Self::Xor,
            5 => Self::Exchange,
            6 => Self::CompareExchange,
            7 => Self::Load,
            8 => Self::Store,
            _ => return None,
        })
    }
}

/// The type of a shared memory with these limits, if they are valid for one:
/// a shared memory must have a maximum, which bounds its minimum and is
/// within the 32-bit address space.
pub fn shared_memory_type(minimum: u32, maximum: Option<u32>) -> Option<MemoryType> {
    let maximum = maximum?;
    if minimum > maximum {
        return None;
    }
    let minimum = Pages::try_from_pages(minimum).ok()?;
    let maximum = Pages::try_from_pages(maximum).ok()?;
    Some(MemoryType {
        minimum,
        maximum: Some(maximum),
        shared: true,
    })
}

/// Copies `destination.len()` bytes of `memory` from `offset`.
pub fn read(memory: &Memory, store: &impl AsStoreRef, offset: u64, destination: &mut [u8]) -> bool {
    memory.view(store).read(offset, destination).is_ok()
}

/// Copies `source` into `memory` at `offset`.
pub fn write(memory: &Memory, store: &impl AsStoreRef, offset: u64, source: &[u8]) -> bool {
    memory.view(store).write(offset, source).is_ok()
}

/// Runs `operation` atomically, and sequentially consistently, on the
/// `width`-byte little-endian integer of `memory` at `offset`, like the
/// `atomic.rmw` instructions do.
///
/// `value` and `replacement` are truncated to `width`. The result is the
/// value the location held before the operation, zero-extended, except for
/// [`AtomicOp::Store`], whose result is the value it stored.
///
/// Fails when `width` is not 1, 2, 4 or 8, or when the location is out of
/// bounds or not aligned to `width`.
pub fn atomic(
    memory: &Memory,
    store: &impl AsStoreRef,
    offset: u64,
    operation: AtomicOp,
    width: u32,
    value: u64,
    replacement: u64,
) -> Option<u64> {
    if !matches!(width, 1 | 2 | 4 | 8) || !offset.is_multiple_of(u64::from(width)) {
        return None;
    }
    let view = memory.view(store);
    if offset.checked_add(u64::from(width))? > view.data_size() {
        return None;
    }
    let address = view.data_ptr().wrapping_add(usize::try_from(offset).ok()?);

    macro_rules! run {
        ($atomic:ty, $int:ty) => {{
            // SAFETY: the location is in bounds and aligned, and a memory
            // never shrinks. Memory accesses of WebAssembly that race with it
            // are the guest's to order, as they are for its own atomics.
            let atomic = unsafe { <$atomic>::from_ptr(address.cast::<$int>()) };
            let value = value as $int;
            let ordering = Ordering::SeqCst;
            let result = match operation {
                AtomicOp::Add => atomic.fetch_add(value, ordering),
                AtomicOp::And => atomic.fetch_and(value, ordering),
                AtomicOp::Or => atomic.fetch_or(value, ordering),
                AtomicOp::Sub => atomic.fetch_sub(value, ordering),
                AtomicOp::Xor => atomic.fetch_xor(value, ordering),
                AtomicOp::Exchange => atomic.swap(value, ordering),
                AtomicOp::CompareExchange => atomic
                    .compare_exchange(value, replacement as $int, ordering, ordering)
                    .unwrap_or_else(|actual| actual),
                AtomicOp::Load => atomic.load(ordering),
                AtomicOp::Store => {
                    atomic.store(value, ordering);
                    value
                }
            };
            u64::from(result)
        }};
    }

    Some(match width {
        1 => run!(AtomicU8, u8),
        2 => run!(AtomicU16, u16),
        4 => run!(AtomicU32, u32),
        _ => run!(AtomicU64, u64),
    })
}

/// Waits on the `width`-byte integer at `offset` of a shared memory, from
/// [`Memory::as_shared`], while it holds `expected`,
/// like `memory.atomic.wait32` and `memory.atomic.wait64` do, through the
/// queue that WebAssembly's own waits and notifies use.
///
/// For a `width` of 4, only the low 32 bits of `expected` are compared. A
/// negative `timeout_nanos` waits without a timeout.
///
/// Returns [`WAIT_OK`], [`WAIT_NOT_EQUAL`], [`WAIT_TIMED_OUT`], or
/// [`ATOMICS_ERROR`] when the memory is not shared, `width` is not 4 or 8,
/// the location is out of bounds or misaligned, or atomics are disabled.
pub fn wait(
    memory: &SharedMemory,
    offset: u64,
    width: i32,
    expected: i64,
    timeout_nanos: i64,
) -> i32 {
    let Ok(address) = u32::try_from(offset) else {
        return ATOMICS_ERROR;
    };
    let location = MemoryLocation::new_32(address);
    let timeout = u64::try_from(timeout_nanos).ok().map(Duration::from_nanos);
    let result = match width {
        4 => memory.wait32(location, expected as u32, timeout),
        8 => memory.wait64(location, expected as u64, timeout),
        _ => return ATOMICS_ERROR,
    };
    match result {
        Ok(code) => i32::try_from(code).unwrap_or(ATOMICS_ERROR),
        Err(_) => ATOMICS_ERROR,
    }
}

/// Wakes up to `count` of the waiters on the 32-bit integer at `offset`,
/// like `memory.atomic.notify`, and returns how many it woke.
///
/// A memory that is not shared has no waiters, so this returns `0` for one.
/// Returns [`ATOMICS_ERROR`] when the location is out of bounds or not
/// 4-byte aligned.
pub fn notify(memory: &Memory, store: &impl AsStoreRef, offset: u64, count: u32) -> i32 {
    if !offset.is_multiple_of(4) || offset.saturating_add(4) > memory.view(store).data_size() {
        return ATOMICS_ERROR;
    }
    let Some(shared) = memory.as_shared(store) else {
        return 0;
    };
    let Ok(address) = u32::try_from(offset) else {
        return ATOMICS_ERROR;
    };
    match shared.notify(MemoryLocation::new_32(address), count) {
        Ok(woken) => i32::try_from(woken).unwrap_or(i32::MAX),
        Err(_) => ATOMICS_ERROR,
    }
}
