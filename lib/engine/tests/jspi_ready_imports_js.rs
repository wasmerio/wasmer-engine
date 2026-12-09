//! An async host function whose future is ready at its first poll returns at
//! once, without suspending its guest: also where the guest cannot suspend,
//! as under a synchronous call. One that is not ready is still refused there.
#![cfg(all(feature = "async", feature = "js", target_arch = "wasm32"))]

use std::{cell::Cell, future::poll_fn, rc::Rc, task::Poll};

use wasm_bindgen_test::wasm_bindgen_test;
use wasmer_engine::{
    AsyncEnv, Function, FunctionEnv, Instance, Module, Store, TypedFunction, Value, imports,
};
use wasmer_types::TrapCode;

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

#[wasm_bindgen_test]
fn a_ready_async_import_returns_under_a_synchronous_call() {
    let mut store = Store::default();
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

#[wasm_bindgen_test]
fn an_async_import_not_ready_under_a_synchronous_call_is_refused() {
    let mut store = Store::default();
    let polls = Rc::new(Cell::new(0));
    let step = step(&mut store, 1, &polls);
    let instance = guest(&mut store, step);
    let run: TypedFunction<i32, i32> = instance.exports.get_typed_function(&store, "run").unwrap();
    let error = run.call(&mut store, 40).unwrap_err();
    assert_eq!(
        error.clone().to_trap(),
        Some(TrapCode::YieldOutsideAsyncContext),
        "{error}"
    );
    // Polled once, then dropped: the guest went no further.
    assert_eq!(polls.get(), 1);

    // The store is still usable.
    let ready = Rc::new(Cell::new(0));
    let step = self::step(&mut store, 0, &ready);
    let instance = guest(&mut store, step);
    let run: TypedFunction<i32, i32> = instance.exports.get_typed_function(&store, "run").unwrap();
    assert_eq!(run.call(&mut store, 0).unwrap(), 2);
}

#[wasm_bindgen_test]
async fn call_async_runs_ready_and_pending_imports_alike() {
    for pending in [0, 1, 3] {
        let mut store = Store::default();
        let polls = Rc::new(Cell::new(0));
        let step = step(&mut store, pending, &polls);
        let instance = guest(&mut store, step);
        let run: TypedFunction<i32, i32> =
            instance.exports.get_typed_function(&store, "run").unwrap();
        assert_eq!(
            run.call_async(&mut store, 40).await.unwrap(),
            42,
            "pending: {pending}"
        );
        assert_eq!(polls.get(), 2 * (pending + 1), "pending: {pending}");
    }
}

/// The thread markers change nothing where this thread cannot block (it is
/// not a worker with shared memory): a pending import still suspends a guest
/// of `call_async`, and is still refused under a synchronous call. (Setting
/// `block_unless_waiting_on_this_thread` lasts for the thread, so it would
/// reach the other tests, but it has no effect here.)
#[wasm_bindgen_test]
async fn the_thread_markers_change_nothing_where_the_thread_cannot_block() {
    wasmer_engine::js::block_unless_waiting_on_this_thread();
    let mut store = Store::default();
    let env = FunctionEnv::new(&mut store, ());
    let step = Function::new_typed_async(&mut store, &env, |_: &mut AsyncEnv<()>, value: i32| {
        let mut first = true;
        async move {
            poll_fn(|cx| {
                wasmer_engine::js::waits_on_this_thread();
                if std::mem::take(&mut first) {
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                Poll::Ready(())
            })
            .await;
            value + 1
        }
    });
    let instance = guest(&mut store, step);
    let run: TypedFunction<i32, i32> = instance.exports.get_typed_function(&store, "run").unwrap();
    assert_eq!(run.call_async(&mut store, 1).await.unwrap(), 3);
    let error = run.call(&mut store, 1).unwrap_err();
    assert_eq!(
        error.clone().to_trap(),
        Some(TrapCode::YieldOutsideAsyncContext),
        "{error}"
    );
}
