//! The native code of a module lives as long as something can run it: its
//! `Module`, or a store with an instance or a function that points into it.
//! After the last of them is gone, the engine must not keep it.
#![cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "cranelift", feature = "llvm", feature = "singlepass")
))]

use std::sync::Mutex;
#[cfg(target_os = "linux")]
use wasmer_engine::sys::NativeEngineExt;
use wasmer_engine::*;
use wasmer_types::TrapCode;

/// The tests count the mappings of the whole process, so they run one at a
/// time, and they are the only tests in this binary.
static SERIAL: Mutex<()> = Mutex::new(());

fn sys_engine() -> Engine {
    #[cfg(feature = "cranelift")]
    let engine: Engine =
        wasmer_engine::sys::EngineBuilder::new(wasmer_engine::sys::Cranelift::default())
            .engine()
            .into();
    #[cfg(all(not(feature = "cranelift"), feature = "singlepass"))]
    let engine: Engine =
        wasmer_engine::sys::EngineBuilder::new(wasmer_engine::sys::Singlepass::default())
            .engine()
            .into();
    #[cfg(all(
        not(feature = "cranelift"),
        not(feature = "singlepass"),
        feature = "llvm"
    ))]
    let engine: Engine =
        wasmer_engine::sys::EngineBuilder::new(wasmer_engine::sys::LLVM::default())
            .engine()
            .into();
    engine
}

const RUN_WAT: &str = r#"(module
    (func (export "run") (result i32) i32.const 42)
    (func $unreachable unreachable)
    (func (export "trap") call $unreachable))"#;

/// The number of executable mappings of this process, where the platform
/// lists them: a loaded native artifact maps its code as one of them.
#[cfg(unix)]
fn executable_mappings() -> usize {
    if !cfg!(target_os = "linux") {
        return 0;
    }
    std::fs::read_to_string("/proc/self/maps")
        .expect("read /proc/self/maps")
        .lines()
        // address perms offset dev inode [path]
        .filter(|line| {
            line.split_whitespace()
                .nth(1)
                .is_some_and(|perms| perms.contains('x'))
        })
        .count()
}

/// The number of open files of this process: an artifact that is mapped from
/// a file keeps it open, to read its debug info and trap tables from it.
#[cfg(unix)]
fn open_files() -> usize {
    std::fs::read_dir("/dev/fd").expect("read /dev/fd").count()
}

/// Loads a module with `load`, runs it and drops it with its store, many
/// times on one engine: the process must not hold more for it afterwards.
#[cfg(unix)]
fn assert_loads_are_released(
    engine: &Engine,
    how: &str,
    load: impl Fn(&Store) -> Result<Module, String>,
) -> Result<(), String> {
    let load_run_drop = || -> Result<(), String> {
        let mut store = Store::new(engine.clone());
        let module = load(&store)?;
        let instance =
            Instance::new(&mut store, &module, &imports! {}).map_err(|e| format!("{e:?}"))?;
        let run = instance
            .exports
            .get_typed_function::<(), i32>(&store, "run")
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(run.call(&mut store).map_err(|e| format!("{e:?}"))?, 42);
        Ok(())
    };

    // The first load may set up process-wide state.
    load_run_drop()?;
    let before = (executable_mappings(), open_files());
    const LOADS: usize = 16;
    for _ in 0..LOADS {
        load_run_drop()?;
    }
    let after = (executable_mappings(), open_files());
    assert!(
        after.0 <= before.0 && after.1 <= before.1,
        "{LOADS} loads of one {how} module on one engine, each dropped with its store, \
         left more (executable mappings, open files): {before:?} -> {after:?}"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn dropped_modules_release_their_code() -> Result<(), String> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let engine = sys_engine();
    let module = Module::new(&engine, RUN_WAT).map_err(|e| format!("{e:?}"))?;
    let artifact = module.serialize().map_err(|e| format!("{e:?}"))?;
    drop(module);
    let file = tempfile::NamedTempFile::new().map_err(|e| format!("{e:?}"))?;
    std::fs::write(file.path(), &artifact).map_err(|e| format!("{e:?}"))?;

    assert_loads_are_released(&engine, "compiled", |store| {
        Module::new(store, RUN_WAT).map_err(|e| format!("{e:?}"))
    })?;
    assert_loads_are_released(&engine, "deserialized", |store| {
        unsafe { Module::deserialize(store, artifact.clone()) }.map_err(|e| format!("{e:?}"))
    })?;
    assert_loads_are_released(&engine, "file-mapped", |store| {
        unsafe { Module::deserialize_from_file(store, file.path()) }.map_err(|e| format!("{e:?}"))
    })
}

#[cfg(target_os = "linux")]
#[test]
fn mmapped_file_loads_keep_code_file_backed() -> Result<(), String> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let engine = sys_engine();
    let module = Module::new(&engine, RUN_WAT).map_err(|e| format!("{e:?}"))?;
    let file = tempfile::NamedTempFile::new().map_err(|e| format!("{e:?}"))?;
    std::fs::write(
        file.path(),
        module.serialize().map_err(|e| format!("{e:?}"))?,
    )
    .map_err(|e| format!("{e:?}"))?;
    drop(module);

    for unchecked in [false, true] {
        let module = unsafe {
            if unchecked {
                engine.deserialize_from_mmapped_file_unchecked(file.path())
            } else {
                engine.deserialize_from_mmapped_file(file.path())
            }
        }
        .map_err(|e| format!("{e:?}"))?;
        let maps = std::fs::read_to_string("/proc/self/maps").map_err(|e| format!("{e:?}"))?;
        assert!(
            maps.lines().any(|line| {
                line.split_whitespace()
                    .nth(1)
                    .is_some_and(|perms| perms.contains('x'))
                    && line.contains(file.path().to_str().unwrap())
            }),
            "unchecked={unchecked}: executable code is not mapped from the artifact file"
        );

        let mut store = Store::new(engine.clone());
        let instance =
            Instance::new(&mut store, &module, &imports! {}).map_err(|e| format!("{e:?}"))?;
        let run = instance
            .exports
            .get_typed_function::<(), i32>(&store, "run")
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(run.call(&mut store).map_err(|e| format!("{e:?}"))?, 42);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn file_loaded_module_keeps_code_and_traps_after_source_mapping_is_dropped() -> Result<(), String> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let store = Store::new(sys_engine());
    let file = tempfile::NamedTempFile::new().map_err(|e| format!("{e:?}"))?;
    let module = Module::new(&store, RUN_WAT).map_err(|e| format!("{e:?}"))?;
    module
        .serialize_to_file(file.path())
        .map_err(|e| format!("{e:?}"))?;
    drop(module);

    // SAFETY: the file contains our own artifact and stays unchanged until
    // the store and its instance are gone.
    let module = unsafe { Module::deserialize_from_file(&store, file.path()) }
        .map_err(|e| format!("{e:?}"))?;
    assert_instance_runs_after_module_is_dropped(store, module)
}

#[test]
fn instance_runs_after_module_is_dropped() -> Result<(), String> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let store = Store::new(sys_engine());
    let module = Module::new(&store, RUN_WAT).map_err(|e| format!("{e:?}"))?;
    assert_instance_runs_after_module_is_dropped(store, module)
}

fn assert_instance_runs_after_module_is_dropped(
    mut store: Store,
    module: Module,
) -> Result<(), String> {
    let instance =
        Instance::new(&mut store, &module, &imports! {}).map_err(|e| format!("{e:?}"))?;
    let run = instance
        .exports
        .get_typed_function::<(), i32>(&store, "run")
        .map_err(|e| format!("{e:?}"))?;
    let trap = instance
        .exports
        .get_typed_function::<(), ()>(&store, "trap")
        .map_err(|e| format!("{e:?}"))?;
    drop(instance);
    drop(module);

    // The store runs the code, and still finds its frames.
    assert_eq!(run.call(&mut store).map_err(|e| format!("{e:?}"))?, 42);
    let error = trap.call(&mut store).expect_err("unreachable traps");
    assert_eq!(
        error.clone().to_trap(),
        Some(TrapCode::UnreachableCodeReached)
    );
    // The frame of the caller is only found through the unwind records of the
    // code, which are kept with it, like its frame info.
    assert_eq!(
        error.trace().len(),
        2,
        "a trap after the module was dropped lost Wasm frames: {:?}",
        error.trace()
    );
    Ok(())
}

#[test]
fn table_calls_into_dropped_module() -> Result<(), String> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let engine = sys_engine();
    let mut store = Store::new(engine.clone());
    let callee = Module::new(
        &store,
        r#"(module (func (export "f") (result i32) i32.const 7))"#,
    )
    .map_err(|e| format!("{e:?}"))?;
    let caller = Module::new(
        &store,
        r#"(module
            (import "callee" "f" (func $f (result i32)))
            (type $t (func (result i32)))
            (table 1 funcref)
            (elem (i32.const 0) $f)
            (func (export "call") (result i32) i32.const 0 call_indirect (type $t)))"#,
    )
    .map_err(|e| format!("{e:?}"))?;
    let callee_instance =
        Instance::new(&mut store, &callee, &imports! {}).map_err(|e| format!("{e:?}"))?;
    let f = callee_instance
        .exports
        .get_function("f")
        .map_err(|e| format!("{e:?}"))?
        .clone();
    let caller_instance =
        Instance::new(&mut store, &caller, &imports! { "callee" => { "f" => f } })
            .map_err(|e| format!("{e:?}"))?;
    let call = caller_instance
        .exports
        .get_typed_function::<(), i32>(&store, "call")
        .map_err(|e| format!("{e:?}"))?;
    drop((callee_instance, caller_instance, callee, caller));

    // Load and drop other modules, so that freed code addresses get reused.
    for _ in 0..8 {
        let other = Store::new(engine.clone());
        Module::new(&other, RUN_WAT).map_err(|e| format!("{e:?}"))?;
    }

    // The table of the caller still calls into the code of the callee.
    assert_eq!(call.call(&mut store).map_err(|e| format!("{e:?}"))?, 7);
    Ok(())
}

#[cfg(unix)]
#[test]
fn file_backed_metadata_survives_module_drop() -> Result<(), Box<dyn std::error::Error>> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let engine = sys_engine();
    let file = tempfile::NamedTempFile::new()?;
    let original = Module::new(
        &engine,
        r#"(module
            (@custom "test" "metadata")
            (memory 1)
            (data (i32.const 0) "A")
            (data $passive "B")
            (func (export "run") (result i32)
                i32.const 1 i32.const 0 i32.const 1 memory.init $passive
                data.drop $passive
                i32.const 0 i32.load16_u))"#,
    )?;
    original.serialize_to_file(file.path())?;
    drop(original);

    // SAFETY: the file is our own artifact and remains unchanged for the test.
    let module = unsafe { Module::deserialize_from_file(&engine, file.path()) }?;
    let info = module.info().clone();
    assert_eq!(
        module.custom_sections("test").next().unwrap().as_ref(),
        b"metadata"
    );
    let mut store = Store::new(engine);
    let first = Instance::new(&mut store, &module, &imports! {})?;
    let second = Instance::new(&mut store, &module, &imports! {})?;
    drop(module);
    for instance in [first, second] {
        let run = instance
            .exports
            .get_typed_function::<(), i32>(&store, "run")?;
        assert_eq!(run.call(&mut store)?, 0x4241);
        let error = run
            .call(&mut store)
            .expect_err("data.drop empties the segment");
        assert_eq!(error.to_trap(), Some(TrapCode::HeapAccessOutOfBounds));
    }
    drop(store);
    assert_eq!(
        info.custom_sections("test").next().unwrap().as_ref(),
        b"metadata"
    );
    assert_eq!(info.passive_data.values().next().unwrap().as_ref(), b"B");
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn file_backed_start_initializes_each_instance() -> Result<(), Box<dyn std::error::Error>> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let engine = sys_engine();
    let file = tempfile::NamedTempFile::new()?;
    let wasm = format!(
        r#"(module
            (memory 2)
            (data "")
            (data $passive "{}Z")
            (func $init
                i32.const 0 i32.const 0 i32.const 65537 memory.init $passive
                data.drop $passive)
            (start $init)
            (func (export "last") (result i32)
                i32.const 65536 i32.load8_u))"#,
        "x".repeat(65536)
    );
    Module::new(&engine, wasm)?.serialize_to_file(file.path())?;

    // SAFETY: the file is our own artifact and remains unchanged for the test.
    let module = unsafe { Module::deserialize_from_file(&engine, file.path()) }?;
    for _ in 0..2 {
        let mut store = Store::new(engine.clone());
        let instance = Instance::new(&mut store, &module, &imports! {})?;
        let last = instance
            .exports
            .get_typed_function::<(), i32>(&store, "last")?;
        assert_eq!(last.call(&mut store)?, i32::from(b'Z'));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn file_backed_trap_keeps_names_and_indices_after_module_drop()
-> Result<(), Box<dyn std::error::Error>> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let engine = sys_engine();
    let file = tempfile::NamedTempFile::new()?;
    let original = Module::new(
        &engine,
        r#"(module
            (import "host" "unused" (func))
            (func $named_inner_function unreachable)
            (func $caller (export "run") call $named_inner_function))"#,
    )?;
    original.serialize_to_file(file.path())?;
    drop(original);

    // SAFETY: our own artifact stays unchanged until the store is dropped.
    let module = unsafe { Module::deserialize_from_file(&engine, file.path()) }?;
    let mut store = Store::new(engine);
    let unused = Function::new_typed(&mut store, || {});
    let instance = Instance::new(
        &mut store,
        &module,
        &imports! { "host" => { "unused" => unused } },
    )?;
    let run = instance
        .exports
        .get_typed_function::<(), ()>(&store, "run")?;
    drop((instance, module));
    let error = run.call(&mut store).expect_err("unreachable traps");
    let trace = error.trace();
    assert_eq!(trace.len(), 2);
    assert_eq!(trace[0].func_index(), 1);
    assert_eq!(trace[0].function_name(), Some("named_inner_function"));
    assert_eq!(trace[1].func_index(), 2);
    assert_eq!(trace[1].function_name(), Some("caller"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn active_segments_use_each_instances_globals_in_order() -> Result<(), Box<dyn std::error::Error>> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let engine = sys_engine();
    let file = tempfile::NamedTempFile::new()?;
    let original = Module::new(
        &engine,
        r#"(module
            (import "env" "offset" (global $offset i32))
            (memory (export "memory") 1)
            (data (i32.const 0) "abcd")
            (data "passive")
            (data (global.get $offset) "XY")
            (data (i32.const 2) "!")
            (data (i32.const 65536) ""))"#,
    )?;
    let bytes = original.serialize()?;
    std::fs::write(file.path(), &bytes)?;
    // SAFETY: both sources contain our own artifact and stay unchanged.
    let from_bytes = unsafe { Module::deserialize(&engine, bytes) }?;
    let from_file = unsafe { Module::deserialize_from_file(&engine, file.path()) }?;
    for module in [original, from_bytes, from_file] {
        assert_eq!(module.info().num_active_data_segments, 4);
        assert_eq!(
            module.info().passive_data[&wasmer_types::DataIndex::from_u32(1)].as_ref(),
            b"passive"
        );
        for (offset, expected) in [
            (1, Some(b"aX!d")),
            (0, Some(b"XY!d")),
            (65535, None),
            (-1, None),
        ] {
            let mut store = Store::new(engine.clone());
            let global = Global::new(&mut store, Value::I32(offset))?;
            let result = Instance::new(
                &mut store,
                &module,
                &imports! { "env" => { "offset" => global } },
            );
            let Some(expected) = expected else {
                let Err(InstantiationError::Start(error)) = result else {
                    panic!("expected a bounds trap for offset {offset}");
                };
                assert_eq!(error.to_trap(), Some(TrapCode::HeapAccessOutOfBounds));
                continue;
            };
            let instance = result?;
            let mut actual = [0; 4];
            instance
                .exports
                .get_memory("memory")?
                .view(&store)
                .read(0, &mut actual)?;
            assert_eq!(&actual, expected);
        }
    }
    Ok(())
}

#[test]
fn table_offsets_survive_serialization() -> Result<(), Box<dyn std::error::Error>> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let engine = sys_engine();
    let original = Module::new(
        &engine,
        r#"(module
            (import "env" "base" (global $base i32))
            (type $t (func (result i32)))
            (table 2 funcref)
            (func $a (result i32) i32.const 7)
            (func $b (result i32) i32.const 9)
            (elem (i32.const 0) $a)
            (elem (i32.add (global.get $base) (i32.const 1)) $b)
            (func (export "call") (result i32) i32.const 0 call_indirect (type $t)))"#,
    )?;
    // SAFETY: the artifact was just produced by this engine.
    let module = unsafe { Module::deserialize(&engine, original.serialize()?) }?;
    assert_eq!(
        module.info().table_initializers[0].offset_expr,
        wasmer_types::InitExpr::I32Const(0)
    );
    for base in [-1, 0, 1] {
        let mut store = Store::new(engine.clone());
        let global = Global::new(&mut store, Value::I32(base))?;
        let result = Instance::new(
            &mut store,
            &module,
            &imports! { "env" => { "base" => global } },
        );
        if base == 1 {
            let Err(InstantiationError::Start(error)) = result else {
                panic!("expected a table bounds trap");
            };
            assert_eq!(error.to_trap(), Some(TrapCode::TableAccessOutOfBounds));
            continue;
        }
        let instance = result?;
        let call = instance
            .exports
            .get_typed_function::<(), i32>(&store, "call")?;
        // A base of -1 puts the second initializer at zero, overwriting the first.
        assert_eq!(call.call(&mut store)?, if base == -1 { 9 } else { 7 });
    }
    Ok(())
}
