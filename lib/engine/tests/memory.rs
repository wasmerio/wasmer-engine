use macro_wasmer_engine_test::engine_test;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
#[cfg(feature = "js")]
use wasm_bindgen::JsCast;
#[cfg(feature = "js")]
use wasm_bindgen_test::*;
use wasmer_engine::{Instance, Memory, MemoryLocation, MemoryType, Module, Pages, Store, imports};
#[cfg(feature = "js")]
use wasmer_engine::{
    MemoryAccessError, Value,
    js::{AsJs, JsSharedMemoryExt},
};

fn memory_type(minimum: u32, maximum: u32, shared: bool) -> MemoryType {
    MemoryType::new(
        Pages::try_from_pages(minimum).unwrap(),
        Some(Pages::try_from_pages(maximum).unwrap()),
        shared,
    )
    .unwrap()
}

#[test]
#[allow(unused_attributes)]
#[cfg_attr(
    feature = "v8",
    ignore = "v8 does not currently support shared memory through wasm_c_api"
)]
fn test_shared_memory_atomics_notify_send() {
    let mut store = Store::default();
    let wat = r#"(module
(import "host" "memory" (memory 10 65536 shared))
)"#;
    let module = Module::new(&store, wat)
        .map_err(|e| format!("{e:?}"))
        .unwrap();

    let mem = Memory::new(&mut store, memory_type(10, 65536, true)).unwrap();

    let imports = imports! {
        "host" => {
            "memory" => mem.clone(),
        },
    };

    let _inst = Instance::new(&mut store, &module, &imports).unwrap();

    let mem = if let Some(m) = mem.as_shared(&store) {
        m
    } else {
        #[cfg(feature = "sys")]
        panic!("Memory is not shared");
        #[cfg(not(feature = "sys"))]
        return;
    };

    // Test basic notify.
    let mem2 = mem.clone();
    std::thread::spawn(move || {
        loop {
            if mem2.notify(MemoryLocation::new_32(10), 1).unwrap() > 0 {
                break;
            }
        }
    });

    mem.wait(MemoryLocation::new_32(10), None).unwrap();

    // Test wake_all

    let done = Arc::new(AtomicBool::new(false));

    std::thread::spawn({
        let mem = mem.clone();
        let done = done.clone();
        move || {
            while !done.load(Ordering::SeqCst) {
                mem.wake_all_atomic_waiters().ok();
            }
        }
    });

    mem.wait(MemoryLocation::new_32(10), None).unwrap();
    done.store(true, Ordering::SeqCst);
}

#[cfg(feature = "sys")]
#[test]
#[cfg_attr(
    feature = "v8-default",
    ignore = "shared memory atomics are not supported by the default v8 backend"
)]
fn test_shared_memory_disable_atomics() {
    use wasmer_engine::AtomicsError;

    let mut store = Store::default();
    let mem = Memory::new(&mut store, memory_type(10, 65536, true)).unwrap();

    let mem = mem.as_shared(&store).unwrap();
    mem.disable_atomics().unwrap();

    let err = mem.wait(MemoryLocation::new_32(1), None).unwrap_err();
    assert_eq!(err, AtomicsError::AtomicsDisabled);
}

#[cfg(feature = "sys")]
#[test]
fn test_shared_memory_copy_is_independent() {
    let mut store = Store::default();
    let memory = Memory::new(&mut store, memory_type(1, 2, true)).unwrap();

    memory.view(&store).write(0, b"before").unwrap();

    let mut copy_store = Store::default();
    let copied = memory.copy(&store).unwrap().attach(&mut copy_store);

    memory.view(&store).write(0, b"after!").unwrap();

    let mut buf = [0; 6];
    copied.view(&copy_store).read(0, &mut buf).unwrap();
    assert_eq!(&buf, b"before");
}

#[cfg(feature = "sys")]
#[test]
fn test_shared_memory_created_by_the_host_outlives_its_store() {
    let mut store = Store::default();
    let memory = Memory::new(&mut store, memory_type(1, 2, true)).unwrap();
    memory.view(&store).write(8, b"kept").unwrap();
    let shared = memory.as_shared(&store).unwrap();
    let engine = store.engine().clone();
    drop(store);

    let mut other_store = Store::new(engine);
    assert!(shared.can_attach(&other_store));
    let attached = shared.attach(&mut other_store);
    assert_eq!(attached.view(&other_store).data_size(), 65536);
    let mut buf = [0; 4];
    attached.view(&other_store).read(8, &mut buf).unwrap();
    assert_eq!(&buf, b"kept");
}

// A shared memory that a module defines owns its definition, like one that
// the host creates, so it can be attached to another store and outlives the
// store of the instance that defined it.
#[cfg(feature = "sys")]
#[test]
#[cfg_attr(
    feature = "v8-default",
    ignore = "the default v8 backend cannot wait from the host"
)]
fn test_shared_memory_defined_by_an_instance_outlives_its_store() {
    use wasmer_engine::AtomicsError;

    let mut store = Store::default();
    let module = Module::new(
        &store,
        r#"(module
            (memory (export "memory") 1 3 shared)
            (func (export "size") (result i32) (memory.size))
            (func (export "store") (param i32 i32) (i32.store (local.get 0) (local.get 1))))"#,
    )
    .unwrap();
    let instance = Instance::new(&mut store, &module, &imports! {}).unwrap();
    let size = instance
        .exports
        .get_typed_function::<(), i32>(&store, "size")
        .unwrap();
    let store_i32 = instance
        .exports
        .get_typed_function::<(i32, i32), ()>(&store, "store")
        .unwrap();
    store_i32.call(&mut store, 8, 0x6b657074).unwrap();
    let memory = instance.exports.get_memory("memory").unwrap().clone();
    let shared = memory.as_shared(&store).unwrap();

    let mut other_store = Store::new(store.engine().clone());
    assert!(shared.can_attach(&other_store));
    let attached = shared.clone().try_attach(&mut other_store).unwrap();
    #[allow(deprecated)]
    let shared_in_store = memory.share_in_store(&store, &mut other_store);
    assert!(shared_in_store.is_ok());

    // Growing it in the other store is seen by the instance's code.
    attached.grow(&mut other_store, Pages::ONE).unwrap();
    assert_eq!(size.call(&mut store).unwrap(), 2);
    assert_eq!(memory.view(&store).data_size(), 2 * 65536);

    drop((instance, size, store_i32, memory, shared_in_store, store));

    // The memory no longer depends on the instance that defined it.
    let view = attached.view(&other_store);
    assert_eq!(view.data_size(), 2 * 65536);
    let mut buf = [0; 4];
    view.read(8, &mut buf).unwrap();
    assert_eq!(u32::from_le_bytes(buf), 0x6b657074);
    attached.grow(&mut other_store, Pages::ONE).unwrap();
    assert_eq!(attached.view(&other_store).data_size(), 3 * 65536);
    attached
        .view(&other_store)
        .write(2 * 65536, b"grown")
        .unwrap();

    let mut third_store = Store::new(other_store.engine().clone());
    let again = shared.clone().attach(&mut third_store);
    assert_eq!(again.view(&third_store).data_size(), 3 * 65536);
    let mut buf = [0; 5];
    again.view(&third_store).read(2 * 65536, &mut buf).unwrap();
    assert_eq!(&buf, b"grown");

    drop((attached, other_store, again, third_store));
    assert_eq!(
        shared.wait32(MemoryLocation::new_32(8), 0, None).unwrap(),
        1
    );
    assert_eq!(
        shared.wait32(MemoryLocation::new_32(3 * 65536), 0, None),
        Err(AtomicsError::InvalidAddress)
    );
}

#[cfg(feature = "sys")]
#[test]
#[cfg_attr(
    feature = "v8-default",
    ignore = "the default v8 backend cannot wait from the host"
)]
fn test_shared_memory_wait_compares_the_value() {
    use std::time::Duration;
    use wasmer_engine::AtomicsError;

    let mut store = Store::default();
    let memory = Memory::new(&mut store, memory_type(1, 1, true)).unwrap();
    memory.view(&store).write(16, &7u64.to_le_bytes()).unwrap();
    let shared = memory.as_shared(&store).unwrap();

    // Not equal, and timed out.
    assert_eq!(shared.wait32(MemoryLocation::new_32(16), 6, None), Ok(1));
    assert_eq!(shared.wait64(MemoryLocation::new_32(16), 6, None), Ok(1));
    assert_eq!(
        shared.wait32(
            MemoryLocation::new_32(16),
            7,
            Some(Duration::from_millis(1))
        ),
        Ok(2)
    );
    // Misaligned, and out of bounds.
    assert_eq!(
        shared.wait32(MemoryLocation::new_32(18), 7, None),
        Err(AtomicsError::InvalidAddress)
    );
    assert_eq!(
        shared.wait64(MemoryLocation::new_32(20), 7, None),
        Err(AtomicsError::InvalidAddress)
    );
    assert_eq!(
        shared.wait64(MemoryLocation::new_32(65536 - 4), 7, None),
        Err(AtomicsError::InvalidAddress)
    );

    // Woken by a notify.
    let waiter = {
        let shared = shared.clone();
        std::thread::spawn(move || shared.wait32(MemoryLocation::new_32(16), 7, None))
    };
    while shared.notify(MemoryLocation::new_32(16), 1).unwrap() == 0 {
        std::thread::yield_now();
    }
    assert_eq!(waiter.join().unwrap(), Ok(0));
}

#[engine_test]
fn test_non_shared_memory_copy_is_rejected() -> Result<(), String> {
    let mut store = Store::default();
    let memory = Memory::new(&mut store, memory_type(1, 2, false)).unwrap();
    assert!(matches!(
        memory.copy(&store),
        Err(wasmer_engine::MemoryError::MemoryNotShared)
    ));
    assert!(memory.as_shared(&store).is_none());
    let mut other_store = Store::default();
    assert!(matches!(
        memory.copy_to_store(&store, &mut other_store),
        Err(wasmer_engine::MemoryError::MemoryNotShared)
    ));
    Ok(())
}

#[test]
fn test_wasm_slice_issue_5444() {
    let mut store = Store::default();
    let mem = Memory::new(&mut store, memory_type(10, 65536, false)).unwrap();
    let view = mem.view(&store);

    // Unaligned slices are now supported.
    let data: Vec<u64> = (0..10)
        .map(|i| 0x0102_0304_0506_0708u64 * (i + 1))
        .collect();
    let slice = wasmer_engine::WasmSlice::<u64>::new(&view, 1, 10).unwrap();
    slice.write_slice(&data).unwrap();
    assert_eq!(slice.read_to_vec().unwrap(), data);

    let mut raw = [0u8; 80];
    view.read(1, &mut raw).unwrap();
    let expected: Vec<u8> = data.iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(&raw[..], &expected[..]);

    // Unaligned pointers are supported as well.
    let ptr = wasmer_engine::WasmPtr::<u64>::new(1);
    ptr.write(&view, 0xdead_beef_cafe_babe).unwrap();
    assert_eq!(ptr.read(&view).unwrap(), 0xdead_beef_cafe_babe);
}

#[test]
fn test_wasm_slice_new_rejects_out_of_bounds_ranges() {
    let mut store = Store::default();
    let memory = Memory::new(&mut store, memory_type(1, 1, false)).unwrap();
    let view = memory.view(&store);

    let slice = wasmer_engine::WasmSlice::<u64>::new(&view, 0, 8193);
    assert!(matches!(
        slice.err(),
        Some(wasmer_engine::MemoryAccessError::HeapOutOfBounds)
    ));
}

#[test]
fn test_wasm_slice_read_to_bytes_copies_every_element() {
    let mut store = Store::default();
    let mem = Memory::new(
        &mut store,
        MemoryType::new(Pages::try_from_pages(2).unwrap(), None, false).unwrap(),
    )
    .unwrap();
    let view = mem.view(&store);
    let pattern: Vec<u8> = (0..2000 * 8).map(|i| (i % 251) as u8).collect();
    view.write(0, &pattern).unwrap();

    let s = wasmer_engine::WasmPtr::<u64>::new(0)
        .slice(&view, 2000)
        .unwrap();
    let b = s.read_to_bytes().unwrap();

    assert_eq!(b.len(), 2000 * std::mem::size_of::<u64>());
    assert_eq!(&b[..], &pattern[..]);
}

#[test]
fn test_wasm_slice_read_to_slice_returns_bytes_copied() {
    let mut store = Store::default();
    let mem = Memory::new(
        &mut store,
        MemoryType::new(Pages::try_from_pages(1).unwrap(), None, false).unwrap(),
    )
    .unwrap();
    let view = mem.view(&store);
    let pattern: Vec<u8> = (0..64).map(|i| i as u8).collect();
    view.write(0, &pattern).unwrap();

    let s = wasmer_engine::WasmPtr::<u64>::new(0)
        .slice(&view, 4)
        .unwrap();
    let mut buf = [std::mem::MaybeUninit::<u8>::new(0xff); 64];
    let n = s.read_to_slice(&mut buf).unwrap();

    assert_eq!(n, 4 * std::mem::size_of::<u64>());
    let got: Vec<u8> = buf.iter().map(|b| unsafe { b.assume_init() }).collect();
    assert_eq!(&got[..n], &pattern[..n]);
    assert!(got[n..].iter().all(|&b| b == 0xff));

    let mut small = [std::mem::MaybeUninit::<u8>::uninit(); 31];
    assert!(matches!(
        s.read_to_slice(&mut small),
        Err(wasmer_engine::MemoryAccessError::BufferTooSmall)
    ));
}

#[test]
fn test_wasm_memory_size() {
    let mut store = Store::default();

    // Test once with not-shared memory...
    {
        let memory = Memory::new(&mut store, memory_type(10, 65536, false)).unwrap();
        assert_eq!(memory.size(&store).pages(), 10);
        memory.grow(&mut store, wasmer_engine::Pages::ONE).unwrap();
        assert_eq!(memory.size(&store).pages(), 11);
    }

    // ... and once with shared memory, since JS has different representations for it
    {
        let memory = Memory::new(&mut store, memory_type(10, 65536, true)).unwrap();
        assert_eq!(memory.size(&store).pages(), 10);
        memory.grow(&mut store, wasmer_engine::Pages::ONE).unwrap();
        assert_eq!(memory.size(&store).pages(), 11);
    }
}

#[test]
fn test_wasm_memory_grow_at_least_rounds_up() {
    let mut store = Store::default();
    let memory = Memory::new(&mut store, memory_type(1, 2, false)).unwrap();
    let page_size = wasmer_engine::WASM_PAGE_SIZE as u64;

    memory.grow_at_least(&mut store, page_size + 1).unwrap();
    assert_eq!(memory.size(&store).pages(), 2);
}

#[test]
fn test_wasm_memory_grow_at_least_rejects_unrepresentable_size() {
    let mut store = Store::default();
    let memory = Memory::new(&mut store, memory_type(1, 2, false)).unwrap();

    assert!(memory.grow_at_least(&mut store, u64::MAX).is_err());
    assert_eq!(memory.size(&store), wasmer_engine::Pages::ONE);
}

/// The 32-bit word of `memory` at `offset`.
#[cfg(feature = "js")]
fn word_at(memory: &Memory, store: &Store, offset: u64) -> u32 {
    let mut bytes = [0; 4];
    memory.view(store).read(offset, &mut bytes).unwrap();
    u32::from_le_bytes(bytes)
}

#[cfg(feature = "js")]
#[wasm_bindgen_test]
fn js_compare_exchange_replaces_only_an_expected_word() {
    for shared in [false, true] {
        let mut store = Store::default();
        let memory = Memory::new(&mut store, memory_type(1, 2, shared)).unwrap();
        let view = memory.as_js().view(&store);

        // The word is the expected one: it is replaced.
        assert_eq!(view.compare_exchange_u32(8, 0, u32::MAX).unwrap(), 0);
        assert_eq!(word_at(&memory, &store, 8), u32::MAX);
        // It is another one: it stays, and comes back.
        assert_eq!(view.compare_exchange_u32(8, 1, 2).unwrap(), u32::MAX);
        assert_eq!(word_at(&memory, &store, 8), u32::MAX);
        // A word with its high bit set compares as the same bits.
        assert_eq!(view.compare_exchange_u32(8, u32::MAX, 7).unwrap(), u32::MAX);
        assert_eq!(word_at(&memory, &store, 8), 7);

        // The words around it are not touched.
        assert_eq!(word_at(&memory, &store, 4), 0);
        assert_eq!(word_at(&memory, &store, 12), 0);
        // The last word of the memory is in bounds.
        assert_eq!(view.compare_exchange_u32(65532, 0, 1).unwrap(), 0);
        assert_eq!(word_at(&memory, &store, 65532), 1);
    }
}

#[cfg(feature = "js")]
#[wasm_bindgen_test]
fn js_compare_exchange_refuses_unaligned_and_out_of_bounds_offsets() {
    for shared in [false, true] {
        let mut store = Store::default();
        let memory = Memory::new(&mut store, memory_type(1, 2, shared)).unwrap();
        let view = memory.as_js().view(&store);

        for offset in [1, 2, 3, 65534] {
            assert!(matches!(
                view.compare_exchange_u32(offset, 0, 1),
                Err(MemoryAccessError::UnalignedPointerRead)
            ));
        }
        for offset in [65536, 1 << 20] {
            assert!(matches!(
                view.compare_exchange_u32(offset, 0, 1),
                Err(MemoryAccessError::HeapOutOfBounds)
            ));
        }
        // The word would end past what a JavaScript buffer can address.
        for offset in [u64::from(u32::MAX) - 3, 1 << 32, u64::MAX - 3] {
            assert!(matches!(
                view.compare_exchange_u32(offset, 0, 1),
                Err(MemoryAccessError::Overflow)
            ));
        }
        // A refused exchange writes nothing.
        assert_eq!(view.copy_range_to_vec(0..8).unwrap(), [0; 8]);
    }
}

#[cfg(feature = "js")]
#[wasm_bindgen_test]
fn js_compare_exchange_needs_a_new_view_after_growth() {
    for shared in [false, true] {
        let mut store = Store::default();
        let memory = Memory::new(&mut store, memory_type(1, 2, shared)).unwrap();
        let old_view = memory.as_js().view(&store);
        // A view borrows its store, so the memory grows as a guest on another
        // worker grows it: through its JavaScript object.
        let js_memory: js_sys::WebAssembly::Memory = memory.as_jsvalue(&store).unchecked_into();
        js_memory.grow(1);

        // The old view does not reach the new page.
        assert!(matches!(
            old_view.compare_exchange_u32(65536, 0, 42),
            Err(MemoryAccessError::HeapOutOfBounds)
        ));
        if shared {
            // The buffer of a shared memory stays, with its old length.
            assert_eq!(old_view.compare_exchange_u32(0, 0, 3).unwrap(), 0);
            assert_eq!(word_at(&memory, &store, 0), 3);
        } else {
            // Growing detached the buffer: the old view has nothing left.
            assert!(matches!(
                old_view.compare_exchange_u32(0, 0, 3),
                Err(MemoryAccessError::HeapOutOfBounds)
            ));
            assert_eq!(word_at(&memory, &store, 0), 0);
        }

        let view = memory.as_js().view(&store);
        assert_eq!(view.compare_exchange_u32(65536, 0, 42).unwrap(), 0);
        assert_eq!(word_at(&memory, &store, 65536), 42);
    }
}

/// The host's exchange and a guest's `i32.atomic.rmw.cmpxchg` act on the same
/// word, so each sees what the other did.
#[cfg(feature = "js")]
#[wasm_bindgen_test]
fn js_compare_exchange_is_the_atomic_exchange_of_a_guest() {
    let mut store = Store::default();
    let wat = r#"(module
(import "host" "memory" (memory 1 2 shared))
(func (export "cas") (param i32 i32 i32) (result i32)
  (i32.atomic.rmw.cmpxchg (local.get 0) (local.get 1) (local.get 2)))
)"#;
    let module = Module::new(&store, wat).unwrap();
    let memory = Memory::new(&mut store, memory_type(1, 2, true)).unwrap();
    let imports = imports! { "host" => { "memory" => memory.clone() } };
    let instance = Instance::new(&mut store, &module, &imports).unwrap();
    let guest_cas = instance.exports.get_function("cas").unwrap();
    let guest = |store: &mut Store, expected: i32, new: i32| {
        let args = [Value::I32(16), Value::I32(expected), Value::I32(new)];
        guest_cas.call(store, &args).unwrap()[0].unwrap_i32()
    };

    let host = |store: &Store, expected, new| {
        let view = memory.as_js().view(store);
        view.compare_exchange_u32(16, expected, new).unwrap()
    };
    assert_eq!(host(&store, 0, 5), 0);
    assert_eq!(guest(&mut store, 5, 9), 5);
    // The guest replaced the word the host expects.
    assert_eq!(host(&store, 5, 1), 9);
    assert_eq!(host(&store, 9, 2), 9);
    // And the host the one the guest expects.
    assert_eq!(guest(&mut store, 9, 3), 2);
    assert_eq!(word_at(&memory, &store, 16), 2);
}

#[cfg(feature = "js")]
#[wasm_bindgen_test]
fn js_shared_memory_gives_its_local_js_memory() {
    let mut store = Store::default();
    let memory = Memory::new(&mut store, memory_type(1, 2, true)).unwrap();
    let shared = memory.as_shared(&store).unwrap();

    // It is the object of the memory, not a copy of it.
    let js_memory = shared.local_js_memory().unwrap();
    assert!(js_sys::Object::is(&js_memory, &memory.as_jsvalue(&store)));
    assert!(js_sys::Object::is(
        &js_memory,
        &shared.clone().local_js_memory().unwrap()
    ));

    // A write through Wasmer is seen through the object, and the other way.
    memory.view(&store).write(0, b"wasmer").unwrap();
    let bytes = js_sys::Uint8Array::new(&js_memory.buffer());
    assert_eq!(bytes.subarray(0, 6).to_vec(), b"wasmer");
    bytes.set_index(0, b'W');
    let mut buffer = [0; 6];
    memory.view(&store).read(0, &mut buffer).unwrap();
    assert_eq!(&buffer, b"Wasmer");

    // So is a growth, and the memory attached to another store.
    memory.grow(&mut store, Pages::ONE).unwrap();
    let bytes = js_sys::Uint8Array::new(&js_memory.buffer());
    assert_eq!(bytes.length(), 2 * 65536);
    let mut other_store = Store::default();
    let attached = shared.clone().attach(&mut other_store);
    bytes.set_index(65536, 7);
    assert_eq!(attached.view(&other_store).read_u8(65536).unwrap(), 7);
    assert!(js_sys::Object::is(
        &js_memory,
        &attached.as_jsvalue(&other_store)
    ));
}

/// A memory grows by `Pages`, by a number of pages, and by anything that converts into `Pages`,
/// and refuses a number that is not a page count.
#[engine_test]
fn test_memory_grows_by_a_number_of_pages() -> Result<(), String> {
    fn grow_by<P: Into<Pages>>(
        memory: &Memory,
        store: &mut Store,
        delta: P,
    ) -> Result<Pages, wasmer_engine::MemoryError> {
        memory.grow(store, delta.into())
    }
    let mut store = Store::default();
    let memory = Memory::new(&mut store, memory_type(1, 10, false)).unwrap();
    assert_eq!(memory.grow(&mut store, 1u32).unwrap().pages(), 1);
    assert_eq!(memory.grow(&mut store, Pages::ONE).unwrap().pages(), 2);
    assert_eq!(grow_by(&memory, &mut store, Pages::ONE).unwrap().pages(), 3);
    assert_eq!(memory.grow(&mut store, 0u32).unwrap().pages(), 4);
    assert_eq!(
        memory.grow(&mut store, wasmer_engine::WASM_MAX_PAGES + 1),
        Err(wasmer_engine::MemoryError::InvalidPages(
            wasmer_engine::PagesError::PageCountOutOfRange
        ))
    );
    assert_eq!(memory.view(&store).size().pages(), 4);
    Ok(())
}

/// A memory type takes its limits in `Pages`, as numbers of pages, and from anything that
/// converts into `Pages`, and refuses a number that is not a page count.
#[engine_test]
fn test_memory_type_takes_numbers_of_pages() -> Result<(), String> {
    fn of<P: Into<Pages>>(minimum: P, maximum: P) -> MemoryType {
        MemoryType::new(minimum.into(), Some(maximum.into()), false).unwrap()
    }
    let numbers = MemoryType::new(1, Some(10), false).unwrap();
    assert_eq!(numbers.minimum().pages(), 1);
    assert_eq!(numbers.maximum().map(Pages::pages), Some(10));
    assert_eq!(
        MemoryType::new(Pages::ONE, None, true).unwrap().minimum(),
        Pages::ONE
    );
    assert_eq!(of(Pages::ONE, Pages::try_from(10).unwrap()), numbers);
    for (minimum, maximum) in [
        (wasmer_engine::WASM_MAX_PAGES + 1, None),
        (1, Some(wasmer_engine::WASM_MAX_PAGES + 1)),
    ] {
        assert_eq!(
            MemoryType::new(minimum, maximum, false),
            Err(wasmer_engine::PagesError::PageCountOutOfRange)
        );
    }
    let mut store = Store::default();
    Memory::new(&mut store, MemoryType::new(1u32, None, false).unwrap()).unwrap();
    Ok(())
}
