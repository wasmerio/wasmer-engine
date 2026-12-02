//! The native code of a module lives as long as something can run it: its
//! `Module`, or a store with an instance or a function that points into it.
//! After the last of them is gone, the engine must not keep it.
#![cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "cranelift", feature = "llvm", feature = "singlepass")
))]

use std::sync::Mutex;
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
    (func (export "trap") unreachable))"#;

/// The number of anonymous executable mappings of this process: a loaded
/// native artifact maps its code as one of them.
#[cfg(target_os = "linux")]
fn anonymous_executable_mappings() -> usize {
    std::fs::read_to_string("/proc/self/maps")
        .expect("read /proc/self/maps")
        .lines()
        .filter(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            // address perms offset dev inode [path]
            fields.len() == 5 && fields[1].contains('x') && fields[4] == "0"
        })
        .count()
}

#[cfg(target_os = "linux")]
#[test]
fn dropped_modules_release_their_code() -> Result<(), String> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let engine = sys_engine();
    let module = Module::new(&Store::new(engine.clone()), RUN_WAT).map_err(|e| format!("{e:?}"))?;
    let artifact = module.serialize().map_err(|e| format!("{e:?}"))?;
    drop(module);

    let load_run_drop = || -> Result<(), String> {
        let mut store = Store::new(engine.clone());
        let module = unsafe { Module::deserialize(&store, artifact.clone()) }
            .map_err(|e| format!("{e:?}"))?;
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
    let before = anonymous_executable_mappings();
    const LOADS: usize = 16;
    for _ in 0..LOADS {
        load_run_drop()?;
    }
    let after = anonymous_executable_mappings();
    assert!(
        after <= before,
        "{LOADS} loads of one module on one engine, each dropped with its store, \
         left {} more executable mappings ({before} -> {after})",
        after.saturating_sub(before)
    );
    Ok(())
}

#[test]
fn instance_runs_after_module_is_dropped() -> Result<(), String> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = Store::new(sys_engine());
    let module = Module::new(&store, RUN_WAT).map_err(|e| format!("{e:?}"))?;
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
    assert!(
        !error.trace().is_empty(),
        "a trap after the module was dropped has no Wasm frames"
    );
    Ok(())
}
