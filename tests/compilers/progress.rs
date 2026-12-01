use anyhow::Result;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use wasmer_engine::{Engine, Instance, Module, Store, imports, sys::NativeEngineExt, wat2wasm};
use wasmer_types::{CompilationProgressCallback, CompileError, UserAbort};

const SIMPLE_WAT: &str = r#"(module
  (import "env" "div" (func $div (param i32 i32) (result i32)))
  (func (export "add") (param i32 i32) (result i32)
    local.get 0
    local.get 1
    i32.add)
  (func (export "sub") (param i32 i32) (result i32)
    local.get 0
    local.get 1
    i32.sub)
)"#;

/// How long a test waits for another thread before it fails.
const TIMEOUT: Duration = Duration::from_secs(30);

fn wasm_bytes() -> Vec<u8> {
    wat2wasm(SIMPLE_WAT.as_bytes()).expect("valid wat").to_vec()
}

/// A module whose `run` function returns `value`.
fn constant_wat(value: i32) -> String {
    format!(r#"(module (func (export "run") (result i32) i32.const {value}))"#)
}

/// Instantiates a module of [`constant_wat`] and calls its function.
fn run(engine: &Engine, module: &Module) -> Result<i32> {
    let mut store = Store::new(engine.clone());
    let instance = Instance::new(&mut store, module, &imports! {})?;
    let run = instance
        .exports
        .get_typed_function::<(), i32>(&store, "run")?;
    Ok(run.call(&mut store)?)
}

/// Runs `f` on a thread that is never joined, so that a test which waits for
/// the result with a timeout fails instead of hanging.
fn spawn<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (result, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = result.send(f());
    });
    receiver
}

/// A compile that is stopped in its progress callback.
struct PausedCompile {
    resume: mpsc::Sender<()>,
    result: mpsc::Receiver<Result<Module, CompileError>>,
}

impl PausedCompile {
    /// Starts to compile `wat`, and returns once its callback has been called.
    fn start(engine: &Engine, wat: String) -> Self {
        let (paused, wait_for_pause) = mpsc::channel();
        let (resume, wait_for_resume) = mpsc::channel();
        let first_call = Mutex::new(Some((paused, wait_for_resume)));
        let callback = CompilationProgressCallback::new(move |_| {
            let first_call = first_call.lock().unwrap().take();
            if let Some((paused, wait_for_resume)) = first_call {
                let _ = paused.send(());
                // A test that fails drops `resume`, which ends this wait too.
                let _ = wait_for_resume.recv();
            }
            Ok(())
        });

        let engine = engine.clone();
        let result = spawn(move || engine.new_module_with_progress(wat.as_bytes(), callback));
        wait_for_pause
            .recv_timeout(TIMEOUT)
            .expect("the compile does not reach its callback");
        Self { resume, result }
    }

    fn finish(self) -> Result<Module> {
        self.resume.send(())?;
        Ok(self.result.recv_timeout(TIMEOUT)??)
    }
}

#[compiler_test(issues)]
fn reports_progress_steps(mut config: crate::Config) -> Result<()> {
    let engine = config.store();
    let wasm = wasm_bytes();

    let events = Arc::new(Mutex::new(Vec::new()));
    let cb = CompilationProgressCallback::new({
        let events = events.clone();
        move |progress| {
            events.lock().unwrap().push(progress);
            Ok(())
        }
    });

    engine
        .engine()
        .new_module_with_progress(&wasm, cb)
        .expect("compilation succeeds");

    let events = events.lock().unwrap();
    assert!(
        !events.is_empty(),
        "expected at least one progress notification"
    );
    let last = events.last().unwrap();
    assert_eq!(last.phase_step_count(), Some(2014));
    assert_eq!(last.phase_step(), Some(2014));
    Ok(())
}

#[compiler_test(issues)]
fn progress_can_abort(mut config: crate::Config) -> Result<()> {
    let engine = config.store();
    let wasm = wasm_bytes();

    let cb = CompilationProgressCallback::new(|_| Err(UserAbort::new("abort")));
    match engine.engine().new_module_with_progress(&wasm, cb) {
        Err(CompileError::Aborted(e)) => assert_eq!(e.reason(), "abort"),
        other => panic!("expected CompileError::Aborted, got {:?}", other),
    }
    Ok(())
}

#[compiler_test(issues)]
fn instantiates_and_calls_during_a_compile(config: crate::Config) -> Result<()> {
    let engine = config.engine();
    let compiled = Module::new(&engine, constant_wat(1))?;
    let compile = PausedCompile::start(&engine, constant_wat(2));

    let result = spawn({
        let engine = engine.clone();
        move || run(&engine, &compiled)
    });
    let result = result
        .recv_timeout(TIMEOUT)
        .expect("the compile blocks the other module");
    assert_eq!(result?, 1);

    assert_eq!(run(&engine, &compile.finish()?)?, 2);
    Ok(())
}

#[compiler_test(issues)]
fn compiles_two_modules_at_once(config: crate::Config) -> Result<()> {
    let engine = config.engine();
    let first = PausedCompile::start(&engine, constant_wat(1));
    let second = PausedCompile::start(&engine, constant_wat(2));

    // They end in the opposite order.
    let second = second.finish()?;
    assert_eq!(run(&engine, &second)?, 2);
    let first = first.finish()?;
    assert_eq!(run(&engine, &first)?, 1);
    assert_eq!(run(&engine, &second)?, 2);
    Ok(())
}
