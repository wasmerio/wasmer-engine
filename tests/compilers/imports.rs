//! Testing the imports with different provided functions.
//! This tests checks that the provided functions (both native and
//! dynamic ones) work properly.

use anyhow::Result;
use std::convert::Infallible;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering::SeqCst},
};
use wasmer_engine::FunctionEnv;
use wasmer_engine::Type as ValueType;
use wasmer_engine::*;

fn get_module(store: &Store) -> Result<Module> {
    // Note: this module is also used to test indirect calls to imported
    // functions, do not remove the call_indirect instruction
    let wat = r#"
        (type (func))
        (import "host" "f0" (func $host_func_0 (type 0)))
        (import "host" "f1" (func (param i32) (result i32)))
        (import "host" "f2" (func (param i32) (param i64)))
        (import "host" "f3" (func (param i32 i64 i32 f32 f64)))
        (memory $mem 1)
        (export "memory" (memory $mem))

        (func $foo
            i32.const 1
            call_indirect (type 0)

            i32.const 0
            call 1
            i32.const 1
            i32.add
            i64.const 3
            call 2

            i32.const 100
            i64.const 200
            i32.const 300
            f32.const 400
            f64.const 500
            call 3
        )
        (table 2 2 funcref)
        (elem (i32.const 1) func $host_func_0)
        (start $foo)
    "#;

    let module = Module::new(store, wat)?;
    Ok(module)
}

#[compiler_test(imports)]
#[serial_test::serial(dynamic_function)]
fn dynamic_function(config: crate::Config) -> Result<()> {
    let mut store = config.store();
    let module = get_module(&store)?;
    static HITS: AtomicUsize = AtomicUsize::new(0);
    let imports = imports! {
        "host" => {
            "f0" => Function::new(&mut store, FunctionType::new(vec![], vec![]), |_values| {
                    assert_eq!(HITS.fetch_add(1, SeqCst), 0);
                    Ok(vec![])
                }),
            "f1" => Function::new(&mut store, FunctionType::new(vec![ValueType::I32], vec![ValueType::I32]), |values| {
                    assert_eq!(values[0], Value::I32(0));
                    assert_eq!(HITS.fetch_add(1, SeqCst), 1);
                    Ok(vec![Value::I32(1)])
                }),
            "f2" => Function::new(&mut store, FunctionType::new(vec![ValueType::I32, ValueType::I64], vec![]), |values| {
                    assert_eq!(values[0], Value::I32(2));
                    assert_eq!(values[1], Value::I64(3));
                    assert_eq!(HITS.fetch_add(1, SeqCst), 2);
                    Ok(vec![])
                }),
            "f3" => Function::new(&mut store, FunctionType::new(vec![ValueType::I32, ValueType::I64, ValueType::I32, ValueType::F32, ValueType::F64], vec![]), |values| {
                    assert_eq!(values[0], Value::I32(100));
                    assert_eq!(values[1], Value::I64(200));
                    assert_eq!(values[2], Value::I32(300));
                    assert_eq!(values[3], Value::F32(400.0));
                    assert_eq!(values[4], Value::F64(500.0));
                    assert_eq!(HITS.fetch_add(1, SeqCst), 3);
                    Ok(vec![])
                }),
        }
    };
    Instance::new(&mut store, &module, &imports)?;
    assert_eq!(HITS.swap(0, SeqCst), 4);
    Ok(())
}

#[compiler_test(imports)]
fn dynamic_function_with_env(config: crate::Config) -> Result<()> {
    let mut store = config.store();
    let module = get_module(&store)?;

    #[derive(Clone)]
    struct Env {
        counter: Arc<AtomicUsize>,
    }

    impl std::ops::Deref for Env {
        type Target = Arc<AtomicUsize>;
        fn deref(&self) -> &Self::Target {
            &self.counter
        }
    }

    let env: Env = Env {
        counter: Arc::new(AtomicUsize::new(0)),
    };
    let mut env = FunctionEnv::new(&mut store, env);
    let f0 = Function::new_with_env(
        &mut store,
        &env,
        FunctionType::new(vec![], vec![]),
        |env, _values| {
            assert_eq!(env.data().fetch_add(1, SeqCst), 0);
            Ok(vec![])
        },
    );
    let f1 = Function::new_with_env(
        &mut store,
        &env,
        FunctionType::new(vec![ValueType::I32], vec![ValueType::I32]),
        |env, values| {
            assert_eq!(values[0], Value::I32(0));
            assert_eq!(env.data().fetch_add(1, SeqCst), 1);
            Ok(vec![Value::I32(1)])
        },
    );
    let f2 = Function::new_with_env(
        &mut store,
        &env,
        FunctionType::new(vec![ValueType::I32, ValueType::I64], vec![]),
        |env, values| {
            assert_eq!(values[0], Value::I32(2));
            assert_eq!(values[1], Value::I64(3));
            assert_eq!(env.data().fetch_add(1, SeqCst), 2);
            Ok(vec![])
        },
    );
    let f3 = Function::new_with_env(
        &mut store,
        &env,
        FunctionType::new(
            vec![
                ValueType::I32,
                ValueType::I64,
                ValueType::I32,
                ValueType::F32,
                ValueType::F64,
            ],
            vec![],
        ),
        |env, values| {
            assert_eq!(values[0], Value::I32(100));
            assert_eq!(values[1], Value::I64(200));
            assert_eq!(values[2], Value::I32(300));
            assert_eq!(values[3], Value::F32(400.0));
            assert_eq!(values[4], Value::F64(500.0));
            assert_eq!(env.data().fetch_add(1, SeqCst), 3);
            Ok(vec![])
        },
    );
    Instance::new(
        &mut store,
        &module,
        &imports! {
            "host" => {
                "f0" => f0,
                "f1" => f1,
                "f2" => f2,
                "f3" => f3,
            },
        },
    )?;
    assert_eq!(env.as_mut(&mut store).load(SeqCst), 4);
    Ok(())
}

#[compiler_test(imports)]
#[serial_test::serial(static_function)]
fn static_function(config: crate::Config) -> Result<()> {
    let mut store = config.store();
    let module = get_module(&store)?;

    static HITS: AtomicUsize = AtomicUsize::new(0);
    let f0 = Function::new_typed(&mut store, || {
        assert_eq!(HITS.fetch_add(1, SeqCst), 0);
    });
    let f1 = Function::new_typed(&mut store, |x: i32| -> i32 {
        assert_eq!(x, 0);
        assert_eq!(HITS.fetch_add(1, SeqCst), 1);
        1
    });
    let f2 = Function::new_typed(&mut store, |x: i32, y: i64| {
        assert_eq!(x, 2);
        assert_eq!(y, 3);
        assert_eq!(HITS.fetch_add(1, SeqCst), 2);
    });
    let f3 = Function::new_typed(&mut store, |a: i32, b: i64, c: i32, d: f32, e: f64| {
        assert_eq!(a, 100);
        assert_eq!(b, 200);
        assert_eq!(c, 300);
        assert_eq!(d, 400.0);
        assert_eq!(e, 500.0);
        assert_eq!(HITS.fetch_add(1, SeqCst), 3);
    });
    Instance::new(
        &mut store,
        &module,
        &imports! {
            "host" => {
                "f0" => f0,
                "f1" => f1,
                "f2" => f2,
                "f3" => f3,
            },
        },
    )?;
    assert_eq!(HITS.swap(0, SeqCst), 4);
    Ok(())
}

#[compiler_test(imports)]
#[serial_test::serial(static_function_with_results)]
fn static_function_with_results(config: crate::Config) -> Result<()> {
    let mut store = config.store();
    let module = get_module(&store)?;

    static HITS: AtomicUsize = AtomicUsize::new(0);
    let f0 = Function::new_typed(&mut store, || {
        assert_eq!(HITS.fetch_add(1, SeqCst), 0);
    });
    let f1 = Function::new_typed(&mut store, |x: i32| -> Result<i32, Infallible> {
        assert_eq!(x, 0);
        assert_eq!(HITS.fetch_add(1, SeqCst), 1);
        Ok(1)
    });
    let f2 = Function::new_typed(&mut store, |x: i32, y: i64| {
        assert_eq!(x, 2);
        assert_eq!(y, 3);
        assert_eq!(HITS.fetch_add(1, SeqCst), 2);
    });
    let f3 = Function::new_typed(&mut store, |a: i32, b: i64, c: i32, d: f32, e: f64| {
        assert_eq!(a, 100);
        assert_eq!(b, 200);
        assert_eq!(c, 300);
        assert_eq!(d, 400.0);
        assert_eq!(e, 500.0);
        assert_eq!(HITS.fetch_add(1, SeqCst), 3);
    });
    Instance::new(
        &mut store,
        &module,
        &imports! {
            "host" => {
                "f0" => f0,
                "f1" => f1,
                "f2" => f2,
                "f3" => f3,
            },
        },
    )?;
    assert_eq!(HITS.swap(0, SeqCst), 4);
    Ok(())
}

#[compiler_test(imports)]
fn static_function_with_env(config: crate::Config) -> Result<()> {
    let mut store = config.store();
    let module = get_module(&store)?;

    #[derive(Clone)]
    struct Env(Arc<AtomicUsize>);

    impl std::ops::Deref for Env {
        type Target = Arc<AtomicUsize>;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    let env: Env = Env(Arc::new(AtomicUsize::new(0)));
    let mut env = FunctionEnv::new(&mut store, env);
    let f0 = Function::new_typed_with_env(&mut store, &env, |env: FunctionEnvMut<Env>| {
        assert_eq!(env.data().fetch_add(1, SeqCst), 0);
    });
    let f1 = Function::new_typed_with_env(
        &mut store,
        &env,
        |env: FunctionEnvMut<Env>, x: i32| -> i32 {
            assert_eq!(x, 0);
            assert_eq!(env.data().fetch_add(1, SeqCst), 1);
            1
        },
    );
    let f2 = Function::new_typed_with_env(
        &mut store,
        &env,
        |env: FunctionEnvMut<Env>, x: i32, y: i64| {
            assert_eq!(x, 2);
            assert_eq!(y, 3);
            assert_eq!(env.data().fetch_add(1, SeqCst), 2);
        },
    );
    let f3 = Function::new_typed_with_env(
        &mut store,
        &env,
        |env: FunctionEnvMut<Env>, a: i32, b: i64, c: i32, d: f32, e: f64| {
            assert_eq!(a, 100);
            assert_eq!(b, 200);
            assert_eq!(c, 300);
            assert_eq!(d, 400.0);
            assert_eq!(e, 500.0);
            assert_eq!(env.data().fetch_add(1, SeqCst), 3);
        },
    );
    Instance::new(
        &mut store,
        &module,
        &imports! {
            "host" => {
                "f0" => f0,
                "f1" => f1,
                "f2" => f2,
                "f3" => f3,
            },
        },
    )?;
    assert_eq!(env.as_mut(&mut store).load(SeqCst), 4);
    Ok(())
}

#[compiler_test(imports)]
fn static_function_that_fails(config: crate::Config) -> Result<()> {
    let mut store = config.store();
    let wat = r#"
        (import "host" "f0" (func))

        (func $foo
            call 0
        )
        (start $foo)
    "#;

    let module = Module::new(&store, wat)?;
    let f0 = Function::new_typed(&mut store, || -> Result<Infallible, RuntimeError> {
        Err(RuntimeError::new("oops"))
    });
    let result = Instance::new(
        &mut store,
        &module,
        &imports! {
            "host" => {
                "f0" => f0,
            },
        },
    );

    assert!(result.is_err());

    match result {
        Err(InstantiationError::Start(runtime_error)) => {
            assert_eq!(runtime_error.message(), "oops")
        }
        _ => panic!(),
    }

    Ok(())
}

fn get_module2(store: &Store) -> Result<Module> {
    let wat = r#"
        (import "host" "fn" (func))
        (memory $mem 1)
        (export "memory" (memory $mem))
        (export "main" (func $main))
        (func $main (param) (result)
          (call 0))
    "#;

    let module = Module::new(store, wat)?;
    Ok(module)
}

#[compiler_test(imports)]
fn dynamic_function_with_env_wasmer_env_init_works(config: crate::Config) -> Result<()> {
    let mut store = config.store();
    let module = get_module2(&store)?;

    #[allow(dead_code)]
    #[derive(Clone)]
    struct Env {
        memory: Option<Memory>,
    }

    let env: Env = Env { memory: None };
    let mut env = FunctionEnv::new(&mut store, env);
    let f0 = Function::new_with_env(
        &mut store,
        &env,
        FunctionType::new(vec![], vec![]),
        |env, _values| {
            assert!(env.data().memory.as_ref().is_some());
            Ok(vec![])
        },
    );
    let instance = Instance::new(
        &mut store,
        &module,
        &imports! {
            "host" => {
                "fn" => f0,
            },
        },
    )?;
    let memory = instance.exports.get_memory("memory")?;
    env.as_mut(&mut store).memory = Some(memory.clone());
    let f: TypedFunction<(), ()> = instance.exports.get_typed_function(&store, "main")?;
    f.call(&mut store)?;
    Ok(())
}

#[compiler_test(imports)]
fn multi_use_host_fn_manages_memory_correctly(config: crate::Config) -> Result<()> {
    let mut store = config.store();
    let module = get_module2(&store)?;

    #[allow(dead_code)]
    #[derive(Clone)]
    struct Env {
        memory: Option<Memory>,
    }

    /*    impl WasmerEnv for Env {
        fn init_with_instance(&mut self, instance: &Instance) -> Result<(), HostEnvInitError> {
            let memory = instance.exports.get_memory("memory")?.clone();
            self.memory.initialize(memory);
            Ok(())
        }
    }*/

    let env: Env = Env { memory: None };
    let mut env = FunctionEnv::new(&mut store, env);
    fn host_fn(env: FunctionEnvMut<Env>) {
        assert!(env.data().memory.is_some());
        println!("Hello, world!");
    }
    let imports = imports! {
        "host" => {
            "fn" => Function::new_typed_with_env(&mut store, &env, host_fn),
        },
    };
    let instance1 = Instance::new(&mut store, &module, &imports)?;
    let instance2 = Instance::new(&mut store, &module, &imports)?;
    {
        let f1: TypedFunction<(), ()> = instance1.exports.get_typed_function(&store, "main")?;
        let memory = instance1.exports.get_memory("memory")?;
        env.as_mut(&mut store).memory = Some(memory.clone());
        f1.call(&mut store)?;
    }
    drop(instance1);
    {
        let f2: TypedFunction<(), ()> = instance2.exports.get_typed_function(&store, "main")?;
        let memory = instance2.exports.get_memory("memory")?;
        env.as_mut(&mut store).memory = Some(memory.clone());
        f2.call(&mut store)?;
    }
    drop(instance2);
    Ok(())
}

#[compiler_test(imports)]
fn instance_local_memory_lifetime(config: crate::Config) -> Result<()> {
    let mut store = config.store();
    let mut env = FunctionEnv::new(&mut store, ());
    let memory: Memory = {
        let wat = r#"(module
    (memory $mem 1)
    (export "memory" (memory $mem))
)"#;
        let module = Module::new(&store, wat)?;
        let instance = Instance::new(&mut store, &module, &imports! {})?;
        instance.exports.get_memory("memory")?.clone()
    };

    let wat = r#"(module
    (import "env" "memory" (memory $mem 1) )
    (func $get_at (type $get_at_t) (param $idx i32) (result i32)
      (i32.load (local.get $idx)))
    (type $get_at_t (func (param i32) (result i32)))
    (type $set_at_t (func (param i32) (param i32)))
    (func $set_at (type $set_at_t) (param $idx i32) (param $val i32)
      (i32.store (local.get $idx) (local.get $val)))
    (export "get_at" (func $get_at))
    (export "set_at" (func $set_at))
)"#;
    let module = Module::new(&store, wat)?;
    let imports = imports! {
        "env" => {
            "memory" => memory,
        },
    };
    let instance = Instance::new(&mut store, &module, &imports)?;
    let set_at: TypedFunction<(i32, i32), ()> =
        instance.exports.get_typed_function(&store, "set_at")?;
    let get_at: TypedFunction<i32, i32> = instance.exports.get_typed_function(&store, "get_at")?;
    set_at.call(&mut store, 200, 123)?;
    assert_eq!(get_at.call(&mut store, 200)?, 123);

    Ok(())
}

#[compiler_test(imports)]
fn dynamic_function_call_indirect_mixed_types(config: crate::Config) -> Result<()> {
    let mut store = config.store();
    let module = Module::new(
        &store,
        r#"
        (type $callback (func (param i32 i64 f32 f64) (result f64)))
        (import "host" "callback" (func $callback (type $callback)))
        (table 1 funcref)
        (elem (i32.const 0) func $callback)
        (func (export "run") (result f64)
            i32.const -123
            i64.const 4294967298
            f32.const 3.5
            f64.const -4.25
            i32.const 0
            call_indirect (type $callback)
            f64.const 1
            f64.add)
        "#,
    )?;
    let hits = Arc::new(AtomicUsize::new(0));
    let callback_hits = hits.clone();
    let callback = Function::new(
        &mut store,
        FunctionType::new(
            vec![
                ValueType::I32,
                ValueType::I64,
                ValueType::F32,
                ValueType::F64,
            ],
            vec![ValueType::F64],
        ),
        move |values| {
            assert_eq!(
                values,
                &[
                    Value::I32(-123),
                    Value::I64(4294967298),
                    Value::F32(3.5),
                    Value::F64(-4.25),
                ]
            );
            callback_hits.fetch_add(1, SeqCst);
            Ok(vec![Value::F64(42.5)])
        },
    );
    let instance = Instance::new(
        &mut store,
        &module,
        &imports! { "host" => { "callback" => callback } },
    )?;
    let run: TypedFunction<(), f64> = instance.exports.get_typed_function(&store, "run")?;
    for _ in 0..2 {
        assert_eq!(run.call(&mut store)?, 43.5);
    }
    assert_eq!(hits.load(SeqCst), 2);
    Ok(())
}

#[compiler_test(imports)]
fn dynamic_function_float_results(config: crate::Config) -> Result<()> {
    let mut store = config.store();
    let module = Module::new(
        &store,
        r#"
        (import "host" "ret_f32" (func $ret_f32 (result f32)))
        (import "host" "ret_f64" (func $ret_f64 (result f64)))
        (func (export "ret_f32") (result i32) (i32.reinterpret_f32 (call $ret_f32)))
        (func (export "ret_f64") (result i64) (i64.reinterpret_f64 (call $ret_f64)))
        "#,
    )?;
    let t32 = FunctionType::new(vec![], vec![ValueType::F32]);
    let t64 = FunctionType::new(vec![], vec![ValueType::F64]);
    let imports = imports! {
        "host" => {
            "ret_f32" => Function::new(&mut store, t32, |_| Ok(vec![Value::F32(2.5)])),
            "ret_f64" => Function::new(&mut store, t64, |_| Ok(vec![Value::F64(1.25)])),
        }
    };
    let instance = Instance::new(&mut store, &module, &imports)?;
    let ret_f32: TypedFunction<(), i32> = instance.exports.get_typed_function(&store, "ret_f32")?;
    let ret_f64: TypedFunction<(), i64> = instance.exports.get_typed_function(&store, "ret_f64")?;
    assert_eq!(ret_f32.call(&mut store)? as u32, 2.5_f32.to_bits());
    assert_eq!(ret_f64.call(&mut store)? as u64, 1.25_f64.to_bits());
    Ok(())
}

#[compiler_test(imports)]
fn static_function_float_results(config: crate::Config) -> Result<()> {
    let mut store = config.store();
    let module = Module::new(
        &store,
        r#"
        (type $t64 (func (param i32 f64) (result f64)))
        (import "host" "ret_f32" (func $ret_f32 (param f32 i64) (result f32)))
        (import "host" "ret_f64" (func $ret_f64 (type $t64)))
        (table 1 funcref)
        (elem (i32.const 0) func $ret_f64)
        (func (export "ret_f32") (result i32)
            (i32.reinterpret_f32 (call $ret_f32 (f32.const 1.5) (i64.const 7))))
        (func (export "ret_f64") (result i64)
            (i64.reinterpret_f64 (call $ret_f64 (i32.const 3) (f64.const 0.25))))
        (func (export "ret_f64_indirect") (result i64)
            (i64.reinterpret_f64
                (call_indirect (type $t64) (i32.const 3) (f64.const 0.25) (i32.const 0))))
        "#,
    )?;
    let imports = imports! {
        "host" => {
            "ret_f32" => Function::new_typed(&mut store, |x: f32, y: i64| -> f32 {
                assert_eq!(x, 1.5);
                assert_eq!(y, 7);
                x + 1.0
            }),
            "ret_f64" => Function::new_typed(&mut store, |x: i32, y: f64| -> f64 {
                assert_eq!(x, 3);
                assert_eq!(y, 0.25);
                x as f64 + y
            }),
        }
    };
    let instance = Instance::new(&mut store, &module, &imports)?;
    let ret_f32: TypedFunction<(), i32> = instance.exports.get_typed_function(&store, "ret_f32")?;
    let ret_f64: TypedFunction<(), i64> = instance.exports.get_typed_function(&store, "ret_f64")?;
    let ret_f64_indirect: TypedFunction<(), i64> = instance
        .exports
        .get_typed_function(&store, "ret_f64_indirect")?;
    assert_eq!(ret_f32.call(&mut store)? as u32, 2.5_f32.to_bits());
    assert_eq!(ret_f64.call(&mut store)? as u64, 3.25_f64.to_bits());
    assert_eq!(
        ret_f64_indirect.call(&mut store)? as u64,
        3.25_f64.to_bits()
    );
    Ok(())
}

#[compiler_test(imports)]
fn wasm_import_mixed_float_params(config: crate::Config) -> Result<()> {
    let mut store = config.store();
    let callee = Module::new(
        &store,
        r#"(func (export "add") (param f64 i32) (result i64)
             (i64.add (i64.reinterpret_f64 (local.get 0)) (i64.extend_i32_u (local.get 1))))"#,
    )?;
    let callee = Instance::new(&mut store, &callee, &imports! {})?;
    let caller = Module::new(
        &store,
        r#"
        (import "m" "add" (func $add (param f64 i32) (result i64)))
        (func (export "go") (param i64 i32) (result i64)
            (call $add (f64.reinterpret_i64 (local.get 0)) (local.get 1)))
        "#,
    )?;
    let imports = imports! { "m" => { "add" => callee.exports.get_function("add")?.clone() } };
    let instance = Instance::new(&mut store, &caller, &imports)?;
    let go: TypedFunction<(i64, i32), i64> = instance.exports.get_typed_function(&store, "go")?;
    let bits = 1.25_f64.to_bits();
    assert_eq!(go.call(&mut store, bits as i64, 7)? as u64, bits + 7);
    Ok(())
}
