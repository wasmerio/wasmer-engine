//! Guests of a store that block on their async host functions instead of
//! suspending (`js::block_async_imports`): an async import runs its host future to its
//! end and returns, also where the guest cannot suspend, as under a
//! synchronous call. One marked as waiting for this thread's event loop
//! (`js::waits_on_this_thread`) still suspends.
//!
//! These tests run where the thread cannot block (Node's main thread), so a
//! host future that waits fails there instead of parking the worker.
#![cfg(all(feature = "async", feature = "js", target_arch = "wasm32"))]

use std::{
    cell::Cell,
    future::{Future, poll_fn},
    rc::Rc,
    task::{Context, Poll},
};

use wasm_bindgen_test::wasm_bindgen_test;
use wasmer_engine::{
    AsyncEnv, Function, FunctionEnv, Instance, Module, Store, TypedFunction, Value, imports,
};
use wasmer_types::TrapCode;

/// A store whose guests block on their async imports.
fn blocking_store() -> Store {
    let mut store = Store::default();
    wasmer_engine::js::block_async_imports(&mut store, true);
    store
}

/// A guest whose `run` calls the import `host.step` on its parameter, then
/// again on the result.
fn guest(store: &mut Store, step: Function) -> Instance {
    let module = Module::new(
        &*store,
        r#"(module
          (import "host" "step" (func $step (param i32) (result i32)))
          (func (export "run") (param i32) (result i32)
            (call $step (call $step (local.get 0)))))"#,
    )
    .unwrap();
    let imports = imports! { "host" => { "step" => step } };
    Instance::new(store, &module, &imports).unwrap()
}

/// `step` adds one; its future is pending for its first `pending` polls.
fn step(store: &mut Store, pending: u32, polls: &Rc<Cell<u32>>) -> Function {
    let env = FunctionEnv::new(store, ());
    let polls = Rc::clone(polls);
    Function::new_typed_async(store, &env, move |_: &mut AsyncEnv<()>, value: i32| {
        let polls = Rc::clone(&polls);
        let mut left = pending;
        async move {
            poll_fn(|cx| {
                polls.set(polls.get() + 1);
                if left == 0 {
                    return Poll::Ready(());
                }
                left -= 1;
                cx.waker().wake_by_ref();
                Poll::Pending
            })
            .await;
            value + 1
        }
    })
}

fn assert_cannot_suspend(error: wasmer_engine::RuntimeError) {
    assert_eq!(
        error.clone().to_trap(),
        Some(TrapCode::YieldOutsideAsyncContext),
        "{error}"
    );
}

#[wasm_bindgen_test]
fn a_ready_async_import_returns_under_a_synchronous_call() {
    let mut store = blocking_store();
    let polls = Rc::new(Cell::new(0));
    let step = step(&mut store, 0, &polls);
    let instance = guest(&mut store, step);
    let run: TypedFunction<i32, i32> = instance.exports.get_typed_function(&store, "run").unwrap();
    assert_eq!(run.call(&mut store, 40).unwrap(), 42);
    assert_eq!(polls.get(), 2);

    // As does the dynamic form.
    let run = instance.exports.get_function("run").unwrap();
    assert_eq!(
        run.call(&mut store, &[Value::I32(1)]).unwrap().to_vec(),
        [Value::I32(3)]
    );
}

/// Parameters that are not all numbers come in an array, and several results
/// go back in one.
#[wasm_bindgen_test]
fn a_ready_async_import_with_bigints_and_two_results_returns() {
    let mut store = blocking_store();
    let env = FunctionEnv::new(&mut store, ());
    let split = Function::new_typed_async(
        &mut store,
        &env,
        |_: &mut AsyncEnv<()>, value: i64| async move { (value >> 32, value as i32) },
    );
    let module = Module::new(
        &store,
        r#"(module
          (import "host" "split" (func $split (param i64) (result i64 i32)))
          (func (export "run") (param i64) (result i64 i32)
            (call $split (local.get 0))))"#,
    )
    .unwrap();
    let imports = imports! { "host" => { "split" => split } };
    let instance = Instance::new(&mut store, &module, &imports).unwrap();
    let run: TypedFunction<i64, (i64, i32)> =
        instance.exports.get_typed_function(&store, "run").unwrap();
    assert_eq!(run.call(&mut store, (7 << 32) | 9).unwrap(), (7, 9));
}

#[wasm_bindgen_test]
fn an_async_import_that_waits_fails_where_the_thread_cannot_block() {
    let mut store = blocking_store();
    let polls = Rc::new(Cell::new(0));
    let step = step(&mut store, 1, &polls);
    let instance = guest(&mut store, step);
    let run: TypedFunction<i32, i32> = instance.exports.get_typed_function(&store, "run").unwrap();
    assert_cannot_suspend(run.call(&mut store, 40).unwrap_err());
    // Polled once, then dropped: the guest went no further.
    assert_eq!(polls.get(), 1);

    // The store is still usable.
    let ready = Rc::new(Cell::new(0));
    let step = self::step(&mut store, 0, &ready);
    let instance = guest(&mut store, step);
    let run: TypedFunction<i32, i32> = instance.exports.get_typed_function(&store, "run").unwrap();
    assert_eq!(run.call(&mut store, 0).unwrap(), 2);
}

/// A guest of `call_async` does not suspend either: both of its imports run
/// in the call's first poll, where a suspending import would have left its
/// host future for a microtask. (The call itself still settles on one: it
/// goes through `WebAssembly.promising`.) A host future that waits fails, as
/// under a synchronous call.
#[wasm_bindgen_test]
async fn a_guest_of_call_async_does_not_suspend() {
    let mut store = blocking_store();
    let polls = Rc::new(Cell::new(0));
    let step = step(&mut store, 0, &polls);
    let instance = guest(&mut store, step);
    let run: TypedFunction<i32, i32> = instance.exports.get_typed_function(&store, "run").unwrap();
    {
        let mut call = Box::pin(run.call_async(&mut store, 40));
        let polled = call
            .as_mut()
            .poll(&mut Context::from_waker(futures::task::noop_waker_ref()));
        assert!(polled.is_pending());
        assert_eq!(polls.get(), 2, "both imports ran in the first poll");
        assert_eq!(call.await.unwrap(), 42);
    }

    let waits = self::step(&mut store, 1, &polls);
    let instance = guest(&mut store, waits);
    let run: TypedFunction<i32, i32> = instance.exports.get_typed_function(&store, "run").unwrap();
    assert_cannot_suspend(run.call_async(&mut store, 40).await.unwrap_err());
}

/// An import marked as waiting for this thread's event loop still suspends a
/// guest of `call_async`, and is still refused under a synchronous call.
#[wasm_bindgen_test]
async fn an_import_that_waits_on_this_thread_still_suspends() {
    let mut store = blocking_store();
    let polls = Rc::new(Cell::new(0));
    let step = step(&mut store, 1, &polls);
    wasmer_engine::js::waits_on_this_thread(&step);
    let instance = guest(&mut store, step);
    let run: TypedFunction<i32, i32> = instance.exports.get_typed_function(&store, "run").unwrap();
    assert_eq!(run.call_async(&mut store, 40).await.unwrap(), 42);
    assert_eq!(polls.get(), 4);
    assert_cannot_suspend(run.call(&mut store, 40).unwrap_err());
}

/// What a guest imports is decided when its instance is made: one made
/// before still suspends, and one made after it is turned off again too.
#[wasm_bindgen_test]
async fn instances_made_while_it_is_off_suspend() {
    let mut store = Store::default();
    let polls = Rc::new(Cell::new(0));
    let step_before = step(&mut store, 0, &polls);
    let before = guest(&mut store, step_before);
    wasmer_engine::js::block_async_imports(&mut store, true);
    let step = step(&mut store, 0, &polls);
    let during = guest(&mut store, step.clone());
    wasmer_engine::js::block_async_imports(&mut store, false);
    let after = guest(&mut store, step);
    let run: TypedFunction<i32, i32> = during.exports.get_typed_function(&store, "run").unwrap();
    assert_eq!(run.call(&mut store, 0).unwrap(), 2);
    for instance in [&before, &after] {
        let run: TypedFunction<i32, i32> =
            instance.exports.get_typed_function(&store, "run").unwrap();
        assert_cannot_suspend(run.call(&mut store, 0).unwrap_err());
        assert_eq!(run.call_async(&mut store, 0).await.unwrap(), 2);
    }
}

/// It applies to one store: the guests of another store of the same thread
/// still suspend.
#[wasm_bindgen_test]
async fn the_guests_of_other_stores_suspend() {
    let mut blocking = blocking_store();
    let polls = Rc::new(Cell::new(0));
    let step_blocking = step(&mut blocking, 0, &polls);
    let blocks = guest(&mut blocking, step_blocking);
    let mut store = Store::default();
    let step = step(&mut store, 0, &polls);
    let suspends = guest(&mut store, step);
    let run: TypedFunction<i32, i32> = blocks.exports.get_typed_function(&blocking, "run").unwrap();
    assert_eq!(run.call(&mut blocking, 0).unwrap(), 2);
    let run: TypedFunction<i32, i32> = suspends.exports.get_typed_function(&store, "run").unwrap();
    assert_cannot_suspend(run.call(&mut store, 0).unwrap_err());
    assert_eq!(run.call_async(&mut store, 0).await.unwrap(), 2);
}

/// The host future of a blocking import may call back into its guest, as an
/// embedder's bindings do.
#[wasm_bindgen_test]
fn a_blocking_import_can_call_back_into_its_guest() {
    let mut store = blocking_store();
    let env = FunctionEnv::new(&mut store, None::<Function>);
    let step = Function::new_typed_async(
        &mut store,
        &env,
        |cx: &mut AsyncEnv<Option<Function>>, value: i32| {
            let doubled = cx.with(|mut env| {
                let double = env.data().clone().unwrap();
                double.call(&mut env, &[Value::I32(value)])
            });
            async move { doubled.unwrap()[0].unwrap_i32() + 1 }
        },
    );
    let module = Module::new(
        &store,
        r#"(module
          (import "host" "step" (func $step (param i32) (result i32)))
          (func (export "double") (param i32) (result i32)
            (i32.mul (local.get 0) (i32.const 2)))
          (func (export "run") (param i32) (result i32)
            (call $step (local.get 0))))"#,
    )
    .unwrap();
    let imports = imports! { "host" => { "step" => step } };
    let instance = Instance::new(&mut store, &module, &imports).unwrap();
    let double = instance.exports.get_function("double").unwrap().clone();
    *env.as_mut(&mut store) = Some(double);
    let run: TypedFunction<i32, i32> = instance.exports.get_typed_function(&store, "run").unwrap();
    assert_eq!(run.call(&mut store, 20).unwrap(), 41);
}
