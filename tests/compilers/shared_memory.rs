//! Shared memories used by compiled code across stores.

use anyhow::{Context, Result};
use wasmer_engine::*;

const PAGE: u32 = 65536;

/// A shared memory that a module defines owns its definition, so compiled
/// code of the defining instance and of every instance that imports it in
/// another store see the same size, and the memory stays usable once the
/// defining store is gone.
#[compiler_test(shared_memory)]
fn shared_memory_defined_by_a_module_outlives_its_store(mut config: crate::Config) -> Result<()> {
    let mut features = config.features.clone().unwrap_or_default();
    features.threads(true);
    config.set_features(features);

    let accessors = r#"
      (func (export "size") (result i32) (memory.size))
      (func (export "grow") (param i32) (result i32) (memory.grow (local.get 0)))
      (func (export "load") (param i32) (result i32) (i32.load (local.get 0)))
      (func (export "store") (param i32 i32) (i32.store (local.get 0) (local.get 1)))
      (func (export "add") (param i32 i32) (result i32)
        (i32.atomic.rmw.add (local.get 0) (local.get 1)))
    "#;
    let defines = format!(r#"(module (memory (export "memory") 1 4 shared) {accessors})"#);
    let imports = format!(r#"(module (import "env" "memory" (memory 1 4 shared)) {accessors})"#);

    let mut store = config.store();
    let module = Module::new(&store, &defines)?;
    let instance = Instance::new(&mut store, &module, &imports! {})?;
    let size = instance
        .exports
        .get_typed_function::<(), i32>(&store, "size")?;
    let grow = instance
        .exports
        .get_typed_function::<i32, i32>(&store, "grow")?;
    let store_i32 = instance
        .exports
        .get_typed_function::<(i32, i32), ()>(&store, "store")?;
    store_i32.call(&mut store, 8, 42)?;
    let shared = instance
        .exports
        .get_memory("memory")?
        .as_shared(&store)
        .context("memory is not shared")?;

    let mut other_store = config.store();
    let other_module = Module::new(&other_store, &imports)?;
    let memory = shared.attach(&mut other_store);
    let other = Instance::new(
        &mut other_store,
        &other_module,
        &imports! { "env" => { "memory" => memory.clone() } },
    )?;
    let other_size = other
        .exports
        .get_typed_function::<(), i32>(&other_store, "size")?;
    let other_load = other
        .exports
        .get_typed_function::<i32, i32>(&other_store, "load")?;
    let other_store_i32 = other
        .exports
        .get_typed_function::<(i32, i32), ()>(&other_store, "store")?;
    let other_add = other
        .exports
        .get_typed_function::<(i32, i32), i32>(&other_store, "add")?;
    assert_eq!(other_load.call(&mut other_store, 8)?, 42);

    // Growing in either store is seen by the compiled code of both.
    memory.grow(&mut other_store, Pages::ONE)?;
    assert_eq!(size.call(&mut store)?, 2);
    store_i32.call(&mut store, PAGE as i32 + 4, 7)?;
    assert_eq!(other_load.call(&mut other_store, PAGE as i32 + 4)?, 7);
    assert_eq!(grow.call(&mut store, 1)?, 2);
    assert_eq!(other_size.call(&mut other_store)?, 3);

    drop((instance, size, grow, store_i32, module, store));

    // The memory, and the code that imports it, still work in the other store.
    assert_eq!(other_size.call(&mut other_store)?, 3);
    assert_eq!(memory.view(&other_store).data_size(), 3 * u64::from(PAGE));
    assert_eq!(other_load.call(&mut other_store, 8)?, 42);
    assert_eq!(other_add.call(&mut other_store, 8, 1)?, 42);
    assert_eq!(other_load.call(&mut other_store, PAGE as i32 + 4)?, 7);
    other_store_i32.call(&mut other_store, 2 * PAGE as i32 + 4, 9)?;
    assert_eq!(other_load.call(&mut other_store, 2 * PAGE as i32 + 4)?, 9);
    assert!(other_load.call(&mut other_store, 3 * PAGE as i32).is_err());
    memory.grow(&mut other_store, Pages::ONE)?;
    assert_eq!(other_size.call(&mut other_store)?, 4);
    assert_eq!(other_load.call(&mut other_store, 8)?, 43);
    Ok(())
}
