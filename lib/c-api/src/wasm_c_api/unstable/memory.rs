//! Unstable non-standard Wasmer-specific extensions to the Wasm C API for
//! shared memories, as in the WebAssembly threads proposal.
//!
//! `wasm_limits_t` has no room for the `shared` attribute, so a shared memory
//! type is made with [`wasm_shared_memorytype_new`]. A shared memory is
//! handed to another thread the way the standard API hands over a module:
//! [`wasm_memory_share`] makes a [`wasm_shared_memory_t`], which a store on
//! that thread turns back into a memory with [`wasm_memory_obtain`].
//!
//! # Lifetime of the data
//!
//! The data of a shared memory is never moved, also when the memory grows
//! (the C API reserves every memory's whole 32-bit range up front),
//! and it stays allocated for as long as a `wasm_memory_t` or a
//! `wasm_shared_memory_t` of the memory exists, even after the store that
//! created it is deleted. So the pointer [`wasm_memory_data`] returns for a
//! shared memory can be handed out (for instance as the backing store of a
//! JavaScript `SharedArrayBuffer`) together with a `wasm_shared_memory_t`
//! that keeps it alive. The data can be accessed concurrently by other
//! threads; the C11 atomics on it are compatible with WebAssembly's.
//!
//! To wait and notify alongside WebAssembly threads, use
//! [`wasm_memory_atomic_wait`] and [`wasm_memory_atomic_notify`]: they use
//! the same queue as `memory.atomic.wait32`, `memory.atomic.wait64` and
//! `memory.atomic.notify`. The V8 backend cannot wait from the host.
//!
//! [`wasm_memory_data`]: super::super::externals::wasm_memory_data
//!
//! # Example
//!
//! ```rust
//! # use inline_c::assert_c;
//! # fn main() {
//! #    (assert_c! {
//! # #include "tests/wasmer.h"
//! #
//! int main() {
//!     wasm_engine_t* engine = wasm_engine_new();
//!     wasm_store_t* store = wasm_store_new(engine);
//!
//!     // A shared memory needs a maximum.
//!     wasm_limits_t unbounded = {1, wasm_limits_max_default};
//!     assert(!wasm_shared_memorytype_new(&unbounded));
//!     wasm_limits_t limits = {1, 2};
//!     wasm_memorytype_t* type = wasm_shared_memorytype_new(&limits);
//!     assert(type && wasm_memorytype_is_shared(type));
//!     wasm_memory_t* memory = wasm_memory_new(store, type);
//!     assert(memory);
//!
//!     // Share it, and obtain it in another store (which could be on
//!     // another thread).
//!     wasm_shared_memory_t* shared = wasm_memory_share(memory);
//!     assert(shared);
//!     wasm_store_t* other_store = wasm_store_new(engine);
//!     wasm_memory_t* other = wasm_memory_obtain(other_store, shared);
//!     assert(other);
//!
//!     // Both are the same memory.
//!     uint8_t bytes[4] = {1, 2, 3, 4};
//!     assert(wasm_memory_write(memory, 8, bytes, 4));
//!     assert(memcmp(wasm_memory_data(other) + 8, bytes, 4) == 0);
//!     assert(!wasm_memory_write(memory, 65534, bytes, 4));
//!     uint64_t previous = 0;
//!     assert(wasm_memory_atomic(other, 8, WASM_MEMORY_ATOMIC_ADD, 4, 1, 0, &previous));
//!     assert(previous == 0x04030201);
//!     assert(wasm_memory_read(memory, 8, bytes, 4));
//!     assert(bytes[0] == 2);
//!
//!     // A wait compares the value before it sleeps, and nobody waits.
//!     // (The V8 backend has no host waits: there, a wait returns -1.)
//! #   const char* backend = getenv("WASMER_CAPI_CONFIG");
//! #   if (backend && strncmp(backend, "v8", 2) == 0) {
//! #       assert(wasm_memory_atomic_wait(memory, 8, 4, 0, -1) == -1);
//! #   } else {
//!     assert(wasm_memory_atomic_wait(memory, 8, 4, 0, -1) == 1);
//!     assert(wasm_memory_atomic_wait(memory, 8, 4, 0x04030202, 1000) == 2);
//!     assert(wasm_memory_atomic_notify(other, 8, 1) == 0);
//! #   }
//!
//!     // A memory that is not shared cannot be shared.
//!     wasm_memorytype_t* unshared_type = wasm_memorytype_new(&limits);
//!     assert(!wasm_memorytype_is_shared(unshared_type));
//!     wasm_memory_t* unshared = wasm_memory_new(store, unshared_type);
//!     assert(!wasm_memory_share(unshared));
//!
//!     // The shared memory outlives the store that created it.
//!     wasm_memory_delete(unshared);
//!     wasm_memorytype_delete(unshared_type);
//!     wasm_memory_delete(memory);
//!     wasm_memorytype_delete(type);
//!     wasm_store_delete(store);
//!     assert(wasm_memory_data_size(other) == 65536);
//!     assert(wasm_memory_data(other)[8] == 2);
//!
//!     wasm_memory_delete(other);
//!     wasm_shared_memory_delete(shared);
//!     wasm_store_delete(other_store);
//!     wasm_engine_delete(engine);
//!
//!     return 0;
//! }
//! #    })
//! #    .success();
//! # }
//! ```

use super::super::externals::{wasm_extern_t, wasm_memory_t};
use super::super::store::wasm_store_t;
use super::super::types::{wasm_limits_t, wasm_memorytype_t};
use crate::error::update_last_error;
use std::slice;
use wasmer_api::SharedMemory;
use wasmer_c_api_imports::host_memory::{self, AtomicOp};

/// A shared memory that is not tied to a store or a thread.
///
/// It can be sent to another thread, obtained in any number of stores with
/// [`wasm_memory_obtain`], and deleted on any thread. It keeps the data of
/// the memory alive.
#[allow(non_camel_case_types)]
pub struct wasm_shared_memory_t {
    memory: SharedMemory,
}

/// [`wasm_memory_atomic`] adds the value, wrapping.
pub const WASM_MEMORY_ATOMIC_ADD: i32 = 0;
/// [`wasm_memory_atomic`] does a bitwise and.
pub const WASM_MEMORY_ATOMIC_AND: i32 = 1;
/// [`wasm_memory_atomic`] does a bitwise or.
pub const WASM_MEMORY_ATOMIC_OR: i32 = 2;
/// [`wasm_memory_atomic`] subtracts the value, wrapping.
pub const WASM_MEMORY_ATOMIC_SUB: i32 = 3;
/// [`wasm_memory_atomic`] does a bitwise exclusive or.
pub const WASM_MEMORY_ATOMIC_XOR: i32 = 4;
/// [`wasm_memory_atomic`] replaces the value.
pub const WASM_MEMORY_ATOMIC_XCHG: i32 = 5;
/// [`wasm_memory_atomic`] replaces the value with the replacement if it
/// equals the value.
pub const WASM_MEMORY_ATOMIC_CMPXCHG: i32 = 6;
/// [`wasm_memory_atomic`] reads the value.
pub const WASM_MEMORY_ATOMIC_LOAD: i32 = 7;
/// [`wasm_memory_atomic`] writes the value.
pub const WASM_MEMORY_ATOMIC_STORE: i32 = 8;

// The constants are the raw operations of `AtomicOp`.
const _: () = {
    let ops = [
        (WASM_MEMORY_ATOMIC_ADD, AtomicOp::Add),
        (WASM_MEMORY_ATOMIC_AND, AtomicOp::And),
        (WASM_MEMORY_ATOMIC_OR, AtomicOp::Or),
        (WASM_MEMORY_ATOMIC_SUB, AtomicOp::Sub),
        (WASM_MEMORY_ATOMIC_XOR, AtomicOp::Xor),
        (WASM_MEMORY_ATOMIC_XCHG, AtomicOp::Exchange),
        (WASM_MEMORY_ATOMIC_CMPXCHG, AtomicOp::CompareExchange),
        (WASM_MEMORY_ATOMIC_LOAD, AtomicOp::Load),
        (WASM_MEMORY_ATOMIC_STORE, AtomicOp::Store),
    ];
    let mut i = 0;
    while i < ops.len() {
        assert!(ops[i].0 == ops[i].1 as i32);
        i += 1;
    }
};

/// Unstable non-standard Wasmer-specific API to create the type of a shared
/// memory.
///
/// A shared memory must have a maximum: returns `NULL` when `limits->max` is
/// `wasm_limits_max_default`, below `limits->min`, or above 65536 pages.
///
/// See the module's documentation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_shared_memorytype_new(
    limits: Option<&wasm_limits_t>,
) -> Option<Box<wasm_memorytype_t>> {
    let limits = limits?;
    let maximum = (limits.max != u32::MAX).then_some(limits.max);
    let Some(memory_type) = host_memory::shared_memory_type(limits.min, maximum) else {
        update_last_error(
            "a shared memory needs a maximum, of at least its minimum and at most 65536 pages",
        );
        return None;
    };
    Some(Box::new(wasm_memorytype_t::new(memory_type)))
}

/// Unstable non-standard Wasmer-specific API that tells whether a memory
/// type is the type of a shared memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_memorytype_is_shared(
    memory_type: Option<&wasm_memorytype_t>,
) -> bool {
    memory_type.is_some_and(|memory_type| memory_type.inner().memory_type.shared)
}

/// Unstable non-standard Wasmer-specific API to share a shared memory, so
/// that a store on another thread can obtain it with [`wasm_memory_obtain`].
///
/// The result keeps the data of the memory alive until it is deleted with
/// [`wasm_shared_memory_delete`].
///
/// Returns `NULL` when the memory is not shared.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_memory_share(
    memory: Option<&wasm_memory_t>,
) -> Option<Box<wasm_shared_memory_t>> {
    let memory = memory?;
    let wasm_memory = memory.extern_.memory();
    let shared = c_try!(
        memory
            .extern_
            .store
            .with(|store| wasm_memory.as_shared(&store))
    );
    let Some(shared) = shared else {
        update_last_error("the memory is not shared");
        return None;
    };
    Some(Box::new(wasm_shared_memory_t { memory: shared }))
}

/// Unstable non-standard Wasmer-specific API to obtain a shared memory in
/// `store`. `shared` stays valid, and can be obtained again.
///
/// Returns `NULL` when `store` uses another backend than the store the
/// memory comes from, and when the memory is one that a WebAssembly module
/// defines, rather than imports, and `store` is not the store of its
/// instance: such a memory depends on its instance. A memory created with
/// `wasm_memory_new` can be obtained in any store.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_memory_obtain(
    store: Option<&mut wasm_store_t>,
    shared: Option<&wasm_shared_memory_t>,
) -> Option<Box<wasm_memory_t>> {
    let store = store?;
    let shared = shared?.memory.clone();
    let attached = c_try!(
        store
            .inner
            .with_mut(|mut store_mut| shared.try_attach(&mut store_mut))
    );
    let memory = c_try!(attached);
    Some(Box::new(wasm_memory_t {
        extern_: wasm_extern_t::new(store.inner.clone(), memory.into()),
    }))
}

/// Unstable non-standard Wasmer-specific API to delete a shared memory. The
/// memories obtained from it are not affected.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_shared_memory_delete(_shared: Option<Box<wasm_shared_memory_t>>) {}

/// Unstable non-standard Wasmer-specific API to copy `length` bytes of
/// `memory`, from `offset`, to `destination`.
///
/// Returns `false`, and copies nothing, when the range is out of bounds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_memory_read(
    memory: Option<&wasm_memory_t>,
    offset: u64,
    destination: *mut u8,
    length: usize,
) -> bool {
    let Some(memory) = memory else {
        return false;
    };
    if length == 0 {
        return true;
    }
    if destination.is_null() {
        return false;
    }
    // SAFETY: the caller gives `length` writable bytes at `destination`.
    let destination = unsafe { slice::from_raw_parts_mut(destination, length) };
    let wasm_memory = memory.extern_.memory();
    c_try!(
        memory
            .extern_
            .store
            .with(|store| host_memory::read(&wasm_memory, &store, offset, destination));
        otherwise false
    )
}

/// Unstable non-standard Wasmer-specific API to copy `length` bytes from
/// `source` to `memory`, at `offset`.
///
/// Returns `false`, and copies nothing, when the range is out of bounds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_memory_write(
    memory: Option<&wasm_memory_t>,
    offset: u64,
    source: *const u8,
    length: usize,
) -> bool {
    let Some(memory) = memory else {
        return false;
    };
    if length == 0 {
        return true;
    }
    if source.is_null() {
        return false;
    }
    // SAFETY: the caller gives `length` readable bytes at `source`.
    let source = unsafe { slice::from_raw_parts(source, length) };
    let wasm_memory = memory.extern_.memory();
    c_try!(
        memory
            .extern_
            .store
            .with(|store| host_memory::write(&wasm_memory, &store, offset, source));
        otherwise false
    )
}

/// Unstable non-standard Wasmer-specific API to run an atomic operation, one
/// of the `WASM_MEMORY_ATOMIC_*` constants, on the `width`-byte little-endian integer of
/// `memory` at `offset`, like the `atomic.rmw` instructions do.
///
/// `value` and `replacement` (used by `WASM_MEMORY_ATOMIC_CMPXCHG` only) are
/// truncated to `width`. `*result` is set to the value the location held
/// before the operation, zero-extended, except for `WASM_MEMORY_ATOMIC_STORE`,
/// which sets it to the value it stored.
///
/// Returns `false` when `width` is not 1, 2, 4 or 8, `operation` is unknown,
/// or the location is out of bounds or not aligned to `width`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_memory_atomic(
    memory: Option<&wasm_memory_t>,
    offset: u64,
    operation: i32,
    width: i32,
    value: u64,
    replacement: u64,
    result: Option<&mut u64>,
) -> bool {
    let (Some(memory), Some(result)) = (memory, result) else {
        return false;
    };
    let (Some(operation), Ok(width)) = (AtomicOp::from_raw(operation), u32::try_from(width)) else {
        return false;
    };
    let wasm_memory = memory.extern_.memory();
    let outcome = c_try!(
        memory.extern_.store.with(|store| host_memory::atomic(
            &wasm_memory,
            &store,
            offset,
            operation,
            width,
            value,
            replacement
        ));
        otherwise false
    );
    match outcome {
        Some(value) => {
            *result = value;
            true
        }
        None => false,
    }
}

/// Unstable non-standard Wasmer-specific API to wait on the `width`-byte
/// integer of a shared `memory` at `offset` while it holds `expected`, like
/// `memory.atomic.wait32` (a `width` of 4, which compares the low 32 bits of
/// `expected`) and `memory.atomic.wait64` (a `width` of 8).
///
/// The value is compared atomically with starting to wait, so a notify that
/// follows a store of another value is never missed. A negative
/// `timeout_nanos` waits without a timeout. This blocks the calling thread.
///
/// Returns `0` when woken by a notify, `1` when the location does not hold
/// `expected`, `2` when the timeout elapsed, and `-1` when the memory is not
/// shared, `width` is not 4 or 8, the location is out of bounds or not
/// aligned to `width`, the store is in use, or the backend cannot wait from
/// the host (the V8 backend cannot).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_memory_atomic_wait(
    memory: Option<&wasm_memory_t>,
    offset: u64,
    width: i32,
    expected: i64,
    timeout_nanos: i64,
) -> i32 {
    let Some(memory) = memory else {
        return host_memory::ATOMICS_ERROR;
    };
    let wasm_memory = memory.extern_.memory();
    // The store is not borrowed while waiting.
    let shared = c_try!(
        memory.extern_.store.with(|store| wasm_memory.as_shared(&store));
        otherwise host_memory::ATOMICS_ERROR
    );
    match shared {
        Some(shared) => host_memory::wait(&shared, offset, width, expected, timeout_nanos),
        None => host_memory::ATOMICS_ERROR,
    }
}

/// Unstable non-standard Wasmer-specific API to wake up to `count` of the
/// threads waiting on the 32-bit integer of `memory` at `offset`, like
/// `memory.atomic.notify`, and return how many it woke.
///
/// A memory that is not shared has no waiters, so this returns `0` for one.
/// Returns `-1` when the location is out of bounds or not 4-byte aligned, or
/// the store is in use.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_memory_atomic_notify(
    memory: Option<&wasm_memory_t>,
    offset: u64,
    count: u32,
) -> i32 {
    let Some(memory) = memory else {
        return host_memory::ATOMICS_ERROR;
    };
    let wasm_memory = memory.extern_.memory();
    c_try!(
        memory
            .extern_
            .store
            .with(|store| host_memory::notify(&wasm_memory, &store, offset, count));
        otherwise host_memory::ATOMICS_ERROR
    )
}
