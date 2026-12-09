//! An async host function whose future is ready at its first poll returns at
//! once, without suspending its guest: also where the guest cannot suspend,
//! as under a synchronous call. One that is not ready is still refused there.
#![cfg(all(feature = "async", feature = "js", target_arch = "wasm32"))]

use std::{
    cell::{Cell, RefCell},
    future::poll_fn,
    rc::Rc,
    task::Poll,
};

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

/// A host future can tell, as it is polled, whether its guest can suspend:
/// not under a synchronous call, where it must be ready at once; under
/// `call_async` it can, also after it suspended. Outside a poll, nothing
/// cannot.
#[wasm_bindgen_test]
async fn a_host_future_can_tell_whether_its_guest_can_suspend() {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut store = Store::default();
    let env = FunctionEnv::new(&mut store, ());
    let record = Rc::clone(&seen);
    let step =
        Function::new_typed_async(&mut store, &env, move |_: &mut AsyncEnv<()>, value: i32| {
            let record = Rc::clone(&record);
            let mut first = value < 0;
            async move {
                poll_fn(|cx| {
                    record
                        .borrow_mut()
                        .push(wasmer_engine::js::guest_cannot_suspend());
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

    assert_eq!(run.call(&mut store, 1).unwrap(), 3);
    assert_eq!(seen.take(), [true, true]);

    assert_eq!(run.call_async(&mut store, 1).await.unwrap(), 3);
    assert_eq!(seen.take(), [false, false]);

    // Pending at its first poll each time, then polled again by the engine.
    assert_eq!(run.call_async(&mut store, -3).await.unwrap(), -1);
    assert_eq!(seen.take(), [false, false, false, false]);

    assert!(!wasmer_engine::js::guest_cannot_suspend());
}
