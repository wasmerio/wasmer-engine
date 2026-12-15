//! An async host function whose future is ready at its first poll returns at
//! once, without suspending its guest: also where the guest cannot suspend,
//! as under a synchronous call. One that is not ready is still refused there.
#![cfg(all(feature = "async", feature = "js", target_arch = "wasm32"))]

use std::{
    cell::{Cell, RefCell},
    future::{Future, poll_fn},
    pin::Pin,
    rc::Rc,
    task::{Context, Poll, Waker},
};

use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};
use wasm_bindgen_test::wasm_bindgen_test;
use wasmer_engine::{
    AsyncEnv, Function, FunctionEnv, FunctionEnvMut, FunctionType, Instance, Module, RuntimeError,
    SharedStore, Store, TypedFunction, Value, imports, js::AsJs,
};
use wasmer_types::TrapCode;

#[wasm_bindgen(inline_js = r#"
// A function that calls `target`, set later, and keeps what it throws.
export function catching() {
  let target;
  const thrown = [];
  const call = () => {
    try { target(); } catch (error) { thrown.push(String(error && error.name)); }
  };
  return [call, (f) => { target = f; }, thrown];
}
// Whether the engine refuses to suspend a guest before it runs the import
// the guest would wait in, as the JSPI standard has it, and not only after.
export function refusesBeforeItRuns() {
  // (module (import "h" "s" (func $s)) (func (export "f") (call $s)))
  const bytes = new Uint8Array([
    0, 97, 115, 109, 1, 0, 0, 0, 1, 4, 1, 96, 0, 0, 2, 7, 1, 1, 104, 1, 115, 0, 0,
    3, 2, 1, 0, 7, 5, 1, 1, 102, 0, 1, 10, 6, 1, 4, 0, 16, 0, 11,
  ]);
  let ran = false;
  const s = new WebAssembly.Suspending(() => { ran = true; return Promise.resolve(); });
  const f = new WebAssembly.Instance(new WebAssembly.Module(bytes), { h: { s } }).exports.f;
  try { f(); } catch {}
  return !ran;
}
"#)]
extern "C" {
    fn catching() -> js_sys::Array;
    #[wasm_bindgen(js_name = refusesBeforeItRuns)]
    fn refuses_before_it_runs() -> bool;
}

/// Pending at its first poll, and ready at the next.
async fn yield_now() {
    let mut yielded = false;
    poll_fn(|cx| {
        if std::mem::replace(&mut yielded, true) {
            return Poll::Ready(());
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await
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

/// An async host function called itself, with the synchronous `call`, runs
/// as a guest's import does there: it returns if it is ready at its first
/// poll, and is refused if it is not.
#[wasm_bindgen_test]
fn an_async_host_function_called_synchronously_returns_if_it_is_ready() {
    let mut store = Store::default();
    let env = FunctionEnv::new(&mut store, ());
    let add_one = Function::new_typed_async(
        &mut store,
        &env,
        async |_: &mut AsyncEnv<()>, value: i64| -> i64 {
            if value < 0 {
                yield_now().await;
            }
            value + 1
        },
    );
    let results = add_one.call(&mut store, &[Value::I64(41)]).unwrap();
    assert_eq!(results.to_vec(), [Value::I64(42)]);
    let typed: TypedFunction<i64, i64> = add_one.typed(&store).unwrap();
    assert_eq!(typed.call(&mut store, 1).unwrap(), 2);

    for error in [
        add_one.call(&mut store, &[Value::I64(-1)]).unwrap_err(),
        typed.call(&mut store, -1).unwrap_err(),
    ] {
        assert_eq!(
            error.clone().to_trap(),
            Some(TrapCode::YieldOutsideAsyncContext),
            "{error}"
        );
    }
    assert_eq!(typed.call(&mut store, 1).unwrap(), 2);
}

/// A guest calls JavaScript this crate did not make, which calls back into
/// the guest, which calls an async import that is not ready: the engine
/// refuses to suspend it there. The JavaScript catches that, and the guest
/// goes on as the running one: its host functions have its store, and it can
/// still wait. The refused host future is dropped after its first poll.
#[wasm_bindgen_test]
async fn a_guest_the_engine_refused_to_suspend_goes_on_running() {
    // An engine that refuses only once the import has run takes the guest
    // for suspended, as it always did (Node 24).
    if !refuses_before_it_runs() {
        return;
    }
    for resumed in [0, 1] {
        let mut store = Store::default();
        let module = Module::new(
            &store,
            r#"(module
              (import "h" "tick" (func $tick))
              (import "h" "foreign" (func $foreign))
              (import "h" "wait" (func $wait (result i32)))
              (import "h" "touch" (func $touch))
              (func (export "inner") (drop (call $wait)))
              (func (export "run") (param i32)
                (if (local.get 0) (then (call $tick)))
                (call $foreign)
                (call $touch)
                (call $tick)
                (call $touch)))"#,
        )
        .unwrap();
        let polls = Rc::new(Cell::new(0));
        let env = FunctionEnv::new(&mut store, 0);
        let tick = Function::new_typed_async(&mut store, &env, async |_: &mut AsyncEnv<i32>| {
            yield_now().await
        });
        let counted = Rc::clone(&polls);
        let wait = Function::new_typed_async(&mut store, &env, move |_: &mut AsyncEnv<i32>| {
            let counted = Rc::clone(&counted);
            async move {
                poll_fn(|_| {
                    counted.set(counted.get() + 1);
                    Poll::<i32>::Pending
                })
                .await
            }
        });
        let touch =
            Function::new_typed_with_env(&mut store, &env, |mut env: FunctionEnvMut<i32>| {
                *env.data_mut() += 1;
            });
        let catching = catching();
        let ty = FunctionType::new([], []);
        let foreign = Function::from_jsvalue(&mut store, &ty, &catching.get(0)).unwrap();
        let imports = imports! { "h" => {
            "tick" => tick, "foreign" => foreign, "wait" => wait, "touch" => touch,
        } };
        let instance = Instance::new(&mut store, &module, &imports).unwrap();
        let inner = instance.exports.get_function("inner").unwrap();
        let set: js_sys::Function = catching.get(1).unchecked_into();
        set.call1(&JsValue::UNDEFINED, &inner.as_jsvalue(&store))
            .unwrap();

        let run = instance.exports.get_function("run").unwrap();
        let result = run.call_async(&mut store, &[Value::I32(resumed)]).await;
        result.unwrap_or_else(|error| panic!("resumed: {resumed}: {error}"));
        let thrown: Vec<_> = catching
            .get(2)
            .unchecked_into::<js_sys::Array>()
            .iter()
            .collect();
        assert_eq!(thrown, ["SuspendError"], "resumed: {resumed}");
        assert_eq!(*env.as_ref(&store), 2, "resumed: {resumed}");
        assert_eq!(
            polls.get(),
            1,
            "resumed: {resumed}: a refused host future ran on"
        );
    }
}

type Call = Pin<Box<dyn Future<Output = Result<Box<[Value]>, RuntimeError>>>>;

thread_local! {
    /// The shared store of the test below, and its guest's `inner`.
    static SHARED: RefCell<Option<(SharedStore, Function)>> = const { RefCell::new(None) };
    /// Whether a handle of the store was let in at each first poll.
    static LET_IN: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
    /// A call a host future made and left to go on.
    static LEFT: RefCell<Option<Call>> = const { RefCell::new(None) };
}

/// A host future is polled for the first time where its guest called it, and
/// has the store there as in every later poll: a handle of the shared store
/// is let in, and a call made with one runs, whether the host future waits
/// for it or leaves it to go on.
#[wasm_bindgen_test]
async fn a_host_future_has_the_shared_store_at_its_first_poll() {
    let mut store = Store::default();
    let module = Module::new(
        &store,
        r#"(module
          (import "h" "tick" (func $tick))
          (import "h" "outer" (func $outer (param i32) (result i32)))
          (func (export "inner") (result i32) (call $tick) (i32.const 7))
          (func (export "run") (param i32) (result i32) (call $outer (local.get 0))))"#,
    )
    .unwrap();
    let env = FunctionEnv::new(&mut store, ());
    let tick = Function::new_typed_async(&mut store, &env, async |_: &mut AsyncEnv<()>| {
        yield_now().await
    });
    let outer = Function::new_typed_async(
        &mut store,
        &env,
        async |_: &mut AsyncEnv<()>, awaits: i32| -> i32 {
            let (shared, inner) = SHARED.with(|shared| shared.borrow().clone()).unwrap();
            LET_IN.with(|let_in| let_in.borrow_mut().push(shared.try_with(|_| ()).is_ok()));
            // The guest of this call suspends in the same poll.
            let mut call: Call =
                Box::pin(async move { inner.call_async(&mut shared.clone(), &[]).await });
            if awaits != 0 {
                return call.await.unwrap()[0].unwrap_i32();
            }
            let poll = call.as_mut().poll(&mut Context::from_waker(Waker::noop()));
            assert!(poll.is_pending());
            LEFT.with(|left| *left.borrow_mut() = Some(call));
            1
        },
    );
    let imports = imports! { "h" => { "tick" => tick, "outer" => outer } };
    let instance = Instance::new(&mut store, &module, &imports).unwrap();
    let inner = instance.exports.get_function("inner").unwrap().clone();
    let run = instance.exports.get_function("run").unwrap().clone();
    let store = store.into_shared();
    SHARED.with(|shared| *shared.borrow_mut() = Some((store.clone(), inner)));

    // The host future is ready, though a guest it ran waits.
    let results = run.call_async(&mut store.clone(), &[Value::I32(0)]).await;
    assert_eq!(results.unwrap().to_vec(), [Value::I32(1)]);
    let left = LEFT.with(|left| left.borrow_mut().take()).unwrap();
    assert_eq!(left.await.unwrap().to_vec(), [Value::I32(7)]);

    // The host future waits for the guest it ran.
    let results = run.call_async(&mut store.clone(), &[Value::I32(1)]).await;
    assert_eq!(results.unwrap().to_vec(), [Value::I32(7)]);

    assert_eq!(LET_IN.with(|let_in| let_in.take()), [true, true]);
    drop(SHARED.with(|shared| shared.borrow_mut().take()));
    assert!(store.into_store().is_ok());
}
