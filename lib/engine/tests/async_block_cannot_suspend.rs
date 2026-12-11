#![cfg(all(
    feature = "async",
    feature = "sys",
    not(feature = "v8-default"),
    not(target_arch = "wasm32")
))]
//! `block_guests_that_cannot_suspend`: an async import of a guest entered with
//! `Function::call` blocks its thread until its future is ready. In a binary of
//! its own, as it holds for the whole process.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Poll, Waker},
    time::Duration,
};

use wasmer_engine::{AsyncEnv, Function, FunctionEnv, Instance, Module, Store, Value, imports};

const GUEST: &str = r#"(module
  (import "h" "wait" (func $wait (param i32) (result i32)))
  (func (export "run") (param i32) (result i32)
    (local.get 0)
    (call $wait)
    (i32.add (i32.const 1))))"#;

/// Pending until another thread sets it, which wakes whoever waits.
#[derive(Default)]
struct Flag {
    set: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl Flag {
    fn set(&self) {
        self.set.store(true, Ordering::SeqCst);
        if let Some(waker) = self.waker.lock().unwrap().take() {
            waker.wake();
        }
    }
}

#[derive(Default)]
struct Env {
    flag: Arc<Flag>,
    cannot_suspend: Vec<bool>,
}

#[test]
fn an_import_of_a_guest_that_cannot_suspend_blocks_until_another_thread_wakes_it() {
    wasmer_engine::sys::block_guests_that_cannot_suspend();
    let mut store = Store::default();
    let module = Module::new(&store, GUEST).unwrap();
    let env = FunctionEnv::new(&mut store, Env::default());
    let wait = Function::new_typed_async(
        &mut store,
        &env,
        async |cx: &mut AsyncEnv<Env>, x: i32| -> i32 {
            let flag = cx.with(|env| env.data().flag.clone());
            std::future::poll_fn(|poll| {
                *flag.waker.lock().unwrap() = Some(poll.waker().clone());
                if flag.set.load(Ordering::SeqCst) {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
            let cannot = wasmer_engine::sys::guest_cannot_suspend();
            cx.with(|mut env| env.data_mut().cannot_suspend.push(cannot));
            x * 2
        },
    );
    let instance =
        Instance::new(&mut store, &module, &imports! { "h" => { "wait" => wait } }).unwrap();
    let run = instance.exports.get_function("run").unwrap().clone();

    let flag = env.as_ref(&store).flag.clone();
    let setter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        flag.set();
    });
    let results = run.call(&mut store, &[Value::I32(4)]).unwrap();
    setter.join().unwrap();
    assert_eq!(results[0].unwrap_i32(), 9);
    // The guest still could not suspend when the future was ready.
    assert_eq!(env.as_ref(&store).cannot_suspend, [true]);
}
