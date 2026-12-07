//! Host interrupts of Wasm code that is running, through the polls the
//! compilers emit when `enable_host_interrupts` is set.

use std::{
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use anyhow::Result;
use wasmer_engine::{Instance, Module, Store, imports};
use wasmer_types::TrapCode;

const INFINITE_LOOP_WAT: &str = r#"
    (module
      (func (export "infinite")
        loop
          br 0
        end
      )
    )"#;

// TODO: VMOwnedMemory doesn't support memory.atomic.wait, otherwise the
// memory here doesn't need to be shared
const INFINITE_ATOMIC_WAIT_WAT: &str = r#"
    (module
      (memory 1 1 shared)
      (func (export "infinite")
        i32.const 0
        i32.const 0
        i64.const -1
        memory.atomic.wait32
        drop
      )
    )"#;

fn interruptible_store(mut config: crate::Config) -> Store {
    config.set_host_interrupts(true);
    config.store()
}

#[compiler_test(interrupt)]
fn interrupt_hot_loop(config: crate::Config) -> Result<()> {
    test_interruptible(config, INFINITE_LOOP_WAT)
}

#[compiler_test(interrupt)]
fn interrupt_memory_wait(config: crate::Config) -> Result<()> {
    test_interruptible(config, INFINITE_ATOMIC_WAIT_WAT)
}

#[cfg(feature = "llvm")]
#[compiler_test(interrupt)]
fn interrupt_return_call(mut config: crate::Config) -> Result<()> {
    if config.compiler != crate::Compiler::LLVM {
        return Ok(());
    }

    const INFINITE_RETURN_CALL_WAT: &str = r#"
    (module
      (func $ping (export "infinite")
        return_call $pong
      )
      (func $pong
        return_call $ping
      )
    )"#;

    test_interruptible(config, INFINITE_RETURN_CALL_WAT)
}

fn test_interruptible(config: crate::Config, wat: &'static str) -> Result<()> {
    let barrier = Arc::new(Barrier::new(2));
    let interrupter_slot = Arc::new(Mutex::new(None));

    let worker = thread::spawn({
        let barrier = barrier.clone();
        let interrupter_slot = interrupter_slot.clone();
        move || {
            let mut store = interruptible_store(config);
            let interrupter = store.interrupter();
            interrupter_slot.lock().unwrap().replace(interrupter);
            let module = Module::new(&store, wat)?;
            let instance = Instance::new(&mut store, &module, &imports! {})?;
            let f = instance
                .exports
                .get_typed_function::<(), ()>(&store, "infinite")?;

            barrier.wait();
            anyhow::Ok(f.call(&mut store))
        }
    });

    barrier.wait();
    // Make absolutely sure the function is running WASM when we raise the signal
    thread::sleep(Duration::from_millis(500));

    interrupter_slot
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .interrupt();
    let result = worker.join().unwrap().unwrap().unwrap_err();
    assert_eq!(result.to_trap().unwrap(), TrapCode::HostInterrupt);

    Ok(())
}

#[compiler_test(interrupt)]
fn correct_store_is_interrupted_only(config: crate::Config) -> Result<()> {
    let barrier = Arc::new(Barrier::new(2));
    let finished = Arc::new(AtomicBool::new(false));
    let interrupter_slot = Arc::new(Mutex::new(None));

    let store2 = interruptible_store(config.clone());
    let worker = thread::spawn({
        let barrier = barrier.clone();
        let finished = finished.clone();
        let interrupter_slot = interrupter_slot.clone();
        move || {
            let mut store = interruptible_store(config);
            let interrupter = store.interrupter();
            interrupter_slot.lock().unwrap().replace(interrupter);
            let module = Module::new(&store, INFINITE_LOOP_WAT)?;
            let instance = Instance::new(&mut store, &module, &imports! {})?;
            let f = instance
                .exports
                .get_typed_function::<(), ()>(&store, "infinite")?;

            barrier.wait();
            let res = f.call(&mut store);
            finished.store(true, Ordering::SeqCst);
            anyhow::Ok(res)
        }
    });

    let interrupter2 = store2.interrupter();

    barrier.wait();
    // Make absolutely sure the function is running WASM when we raise the signal
    thread::sleep(Duration::from_millis(500));

    // Interrupt store2; this should have no effect
    interrupter2.interrupt();
    // Joining at this point will deadlock, wait for some time instead...
    thread::sleep(Duration::from_millis(500));
    // ... and make sure the code wasn't interrupted by checking the atomic
    assert!(!finished.load(Ordering::SeqCst));

    interrupter_slot
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .interrupt();
    let result = worker.join().unwrap().unwrap().unwrap_err();
    assert!(finished.load(Ordering::SeqCst));
    assert_eq!(result.to_trap().unwrap(), TrapCode::HostInterrupt);

    Ok(())
}
