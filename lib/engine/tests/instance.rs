use macro_wasmer_engine_test::engine_test;
#[cfg(feature = "js")]
use wasm_bindgen_test::*;

use wasmer_engine::*;

#[engine_test]
fn exports_work_after_multiple_instances_have_been_freed() -> Result<(), String> {
    let mut store = Store::default();
    let module = Module::new(
        &store,
        "
(module
  (type $sum_t (func (param i32 i32) (result i32)))
  (func $sum_f (type $sum_t) (param $x i32) (param $y i32) (result i32)
    local.get $x
    local.get $y
    i32.add)
  (export \"sum\" (func $sum_f)))
",
    )
    .map_err(|e| format!("{e:?}"))?;

    let imports = Imports::new();
    let instance = Instance::new(&mut store, &module, &imports).map_err(|e| format!("{e:?}"))?;
    let instance2 = instance.clone();
    let instance3 = instance.clone();

    // The function is cloned to “break” the connection with `instance`.
    let sum = instance
        .exports
        .get_function("sum")
        .map_err(|e| format!("{e:?}"))?
        .clone();

    drop(instance);
    drop(instance2);
    drop(instance3);

    // All instances have been dropped, but `sum` continues to work!
    assert_eq!(
        sum.call(&mut store, &[Value::I32(1), Value::I32(2)])
            .map_err(|e| format!("{e:?}"))?
            .into_vec(),
        vec![Value::I32(3)],
    );

    Ok(())
}

#[engine_test]
fn unit_native_function_env() -> Result<(), String> {
    let mut store = Store::default();

    #[derive(Clone, Debug)]
    struct Env {
        multiplier: u32,
    }

    fn imported_fn(env: FunctionEnvMut<Env>, args: &[Value]) -> Result<Vec<Value>, RuntimeError> {
        let value = env.data().multiplier * args[0].unwrap_i32() as u32;
        Ok(vec![Value::I32(value as _)])
    }

    // We create the environment
    let env = Env { multiplier: 3 };
    // We move the environment to the store, so it can be used by the `Function`
    let env = FunctionEnv::new(&mut store, env);

    let imported_signature = FunctionType::new(vec![Type::I32], vec![Type::I32]);
    let imported = Function::new_with_env(&mut store, &env, imported_signature, imported_fn);

    let expected = vec![Value::I32(12)].into_boxed_slice();
    let result = imported
        .call(&mut store, &[Value::I32(4)])
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(result, expected);

    Ok(())
}

#[engine_test]
fn exports_are_listed_in_order() -> Result<(), String> {
    let mut store = Store::default();
    let module = Module::new(
        &store,
        r#"(module
            (func (export "one") (result i32) i32.const 1)
            (memory (export "memory") 1)
            (global (export "global") i32 (i32.const 7))
            (func (export "two") (result i32) i32.const 2))"#,
    )
    .map_err(|e| format!("{e:?}"))?;
    let instance =
        Instance::new(&mut store, &module, &Imports::new()).map_err(|e| format!("{e:?}"))?;
    let exports = &instance.exports;

    assert_eq!(exports.len(), 4);
    assert!(exports.contains("two"));
    assert!(exports.get_function("memory").is_err());
    assert!(exports.get_function("missing").is_err());

    // A copy taken before any export was looked up lists the same exports.
    let copy = Exports::clone(exports);
    let names = |exports: &Exports| {
        exports
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(exports), ["one", "memory", "global", "two"]);
    assert_eq!(names(&copy), names(exports));
    assert_eq!(exports.iter().functions().count(), 2);
    assert!(&copy == &**exports);

    for (name, expected) in [("one", 1), ("two", 2)] {
        let function = exports.get_function(name).map_err(|e| format!("{e:?}"))?;
        let results = function
            .call(&mut store, &[])
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(results[0], Value::I32(expected));
    }
    let owned = copy.into_iter().map(|(name, _)| name).collect::<Vec<_>>();
    assert_eq!(owned, ["one", "memory", "global", "two"]);

    Ok(())
}
