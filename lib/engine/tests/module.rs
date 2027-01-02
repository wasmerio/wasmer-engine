use macro_wasmer_engine_test::engine_test;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::JsValue;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen_test::wasm_bindgen_test;

use wasmer_engine::*;

#[cfg(unix)]
use std::ffi::OsStr;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;

async fn assert_module_new_async() -> Result<(), String> {
    let store = Store::default();
    let wasm =
        wat::parse_str("(module (func (export \"run\")))").map_err(|error| format!("{error:?}"))?;
    let module = Module::new_async(&store, wasm)
        .await
        .map_err(|error| format!("{error:?}"))?;
    assert!(module.exports().any(|export| export.name() == "run"));
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn module_new_async() -> Result<(), String> {
    futures::executor::block_on(assert_module_new_async())
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test]
async fn module_new_async() -> Result<(), JsValue> {
    assert_module_new_async()
        .await
        .map_err(|error| JsValue::from_str(&error))
}

async fn assert_module_keeps_owned_bytes() -> Result<(), String> {
    let store = Store::default();
    let wasm =
        wat::parse_str("(module (func (export \"run\")))").map_err(|error| format!("{error:?}"))?;
    let shared = bytes::Bytes::from(wasm.clone());
    let modules = [
        Module::new(&store, &wasm[..]),
        Module::new(&store, shared.clone()),
        Module::from_binary(&store, &wasm),
        Module::from_binary(&store, shared.clone()),
        Module::new_async(&store, shared.clone()).await,
    ];
    for module in modules {
        let module = module.map_err(|error| format!("{error:?}"))?;
        assert!(module.exports().any(|export| export.name() == "run"));
    }

    // The JS backend retains the binary: it must keep owned bytes, not copy them.
    #[cfg(all(target_arch = "wasm32", feature = "js-serializable-module"))]
    for module in [
        Module::new(&store, shared.clone()),
        Module::from_binary(&store, shared.clone()),
        Module::new_async(&store, shared.clone()).await,
    ] {
        let module = module.map_err(|error| format!("{error:?}"))?;
        let retained = module.serialize().map_err(|error| format!("{error:?}"))?;
        assert_eq!(retained.as_ptr(), shared.as_ptr());
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn module_keeps_owned_bytes() -> Result<(), String> {
    futures::executor::block_on(assert_module_keeps_owned_bytes())
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test]
async fn module_keeps_owned_bytes() -> Result<(), JsValue> {
    assert_module_keeps_owned_bytes()
        .await
        .map_err(|error| JsValue::from_str(&error))
}

#[cfg(all(target_arch = "wasm32", feature = "js"))]
#[wasm_bindgen_test]
fn imported_table_elements_preserve_function_types() {
    let mut store = Store::default();
    let module = Module::new(
        &store,
        r#"
        (module
          (import "env" "table" (table 8 funcref))
          (import "env" "table_base" (global $table_base i32))
          (type $trampoline_type (func (param i32 i32 i32) (result i32)))
          (func $trampoline (type $trampoline_type)
            local.get 0)
          (elem (global.get $table_base) func $trampoline))
        "#,
    )
    .unwrap();
    let table = Table::new(
        &mut store,
        TableType::new(Type::FuncRef, 8, None),
        Value::FuncRef(None),
    )
    .unwrap();
    let table_base = Global::new(&mut store, Value::I32(3)).unwrap();
    let imports = imports! {
        "env" => {
            "table" => table.clone(),
            "table_base" => table_base,
        }
    };

    Instance::new(&mut store, &module, &imports).unwrap();
    let Value::FuncRef(Some(function)) = table.get(&mut store, 3).unwrap() else {
        panic!("expected the initialized table element to be a function");
    };
    assert_eq!(
        function.ty(&store),
        FunctionType::new(vec![Type::I32, Type::I32, Type::I32], vec![Type::I32])
    );
}

#[cfg(all(target_arch = "wasm32", feature = "js"))]
#[wasm_bindgen_test]
fn exported_table_elements_preserve_function_types() {
    let mut store = Store::default();
    let module = Module::new(
        &store,
        r#"
        (module
          (type $callback_type (func (param i32 i32) (result i32)))
          (func $callback (type $callback_type)
            local.get 0)
          (table (export "table") 1 funcref)
          (elem (i32.const 0) func $callback))
        "#,
    )
    .unwrap();
    let instance = Instance::new(&mut store, &module, &imports! {}).unwrap();
    let table = instance.exports.get_table("table").unwrap();
    let Value::FuncRef(Some(function)) = table.get(&mut store, 0).unwrap() else {
        panic!("expected the initialized table element to be a function");
    };
    assert_eq!(
        function.ty(&store),
        FunctionType::new(vec![Type::I32, Type::I32], vec![Type::I32])
    );
}

#[engine_test]
fn module_get_name() -> Result<(), String> {
    let store = Store::default();
    let wat = r#"(module)"#;
    let module = Module::new(&store, wat).map_err(|e| format!("{e:?}"))?;
    assert_eq!(module.name(), None);

    Ok(())
}

#[engine_test]
fn module_get_embedded_name() -> Result<(), String> {
    let store = Store::default();
    let wat = r#"(module $name)"#;
    let module = Module::new(&store, wat).map_err(|e| format!("{e:?}"))?;
    assert_eq!(module.name(), Some("name"));

    Ok(())
}

#[engine_test]
fn imports() -> Result<(), String> {
    let store = Store::default();
    let wat = r#"(module
(import "host" "func" (func))
(import "host" "memory" (memory 1))
(import "host" "table" (table 1 funcref))
(import "host" "global" (global i32))
)"#;
    let module = Module::new(&store, wat).map_err(|e| format!("{e:?}"))?;
    assert_eq!(
        module.imports().collect::<Vec<_>>(),
        vec![
            ImportType::new(
                "host",
                "func",
                ExternType::Function(FunctionType::new(vec![], vec![]))
            ),
            ImportType::new(
                "host",
                "memory",
                ExternType::Memory(MemoryType::new(Pages::ONE, None, false).unwrap())
            ),
            ImportType::new(
                "host",
                "table",
                ExternType::Table(TableType::new(Type::FuncRef, 1, None))
            ),
            ImportType::new(
                "host",
                "global",
                ExternType::Global(GlobalType::new(Type::I32, Mutability::Const))
            )
        ]
    );

    // Now we test the iterators
    assert_eq!(
        module.imports().functions().collect::<Vec<_>>(),
        vec![ImportType::new(
            "host",
            "func",
            FunctionType::new(vec![], vec![])
        ),]
    );
    assert_eq!(
        module.imports().memories().collect::<Vec<_>>(),
        vec![ImportType::new(
            "host",
            "memory",
            MemoryType::new(Pages::ONE, None, false).unwrap()
        ),]
    );
    assert_eq!(
        module.imports().tables().collect::<Vec<_>>(),
        vec![ImportType::new(
            "host",
            "table",
            TableType::new(Type::FuncRef, 1, None)
        ),]
    );
    assert_eq!(
        module.imports().globals().collect::<Vec<_>>(),
        vec![ImportType::new(
            "host",
            "global",
            GlobalType::new(Type::I32, Mutability::Const)
        ),]
    );
    Ok(())
}

#[test]
fn exports() -> Result<(), String> {
    let store = Store::default();
    let wat = r#"(module
(func (export "func") nop)
(memory (export "memory") 1)
(table (export "table") 1 funcref)
(global (export "global") i32 (i32.const 0))
)"#;
    let module = Module::new(&store, wat).map_err(|e| format!("{e:?}"))?;
    assert_eq!(
        module.exports().collect::<Vec<_>>(),
        vec![
            ExportType::new(
                "func",
                ExternType::Function(FunctionType::new(vec![], vec![]))
            ),
            ExportType::new(
                "memory",
                ExternType::Memory(MemoryType::new(Pages::ONE, None, false).unwrap())
            ),
            ExportType::new(
                "table",
                ExternType::Table(TableType::new(Type::FuncRef, 1, None))
            ),
            ExportType::new(
                "global",
                ExternType::Global(GlobalType::new(Type::I32, Mutability::Const))
            )
        ]
    );

    // Now we test the iterators
    assert_eq!(
        module.exports().functions().collect::<Vec<_>>(),
        vec![ExportType::new("func", FunctionType::new(vec![], vec![])),]
    );
    assert_eq!(
        module.exports().memories().collect::<Vec<_>>(),
        vec![ExportType::new(
            "memory",
            MemoryType::new(Pages::ONE, None, false).unwrap()
        ),]
    );
    assert_eq!(
        module.exports().tables().collect::<Vec<_>>(),
        vec![ExportType::new(
            "table",
            TableType::new(Type::FuncRef, 1, None)
        ),]
    );
    assert_eq!(
        module.exports().globals().collect::<Vec<_>>(),
        vec![ExportType::new(
            "global",
            GlobalType::new(Type::I32, Mutability::Const)
        ),]
    );
    Ok(())
}

#[engine_test]
fn calling_host_functions_with_negative_values_works() -> Result<(), String> {
    let mut store = Store::default();
    let wat = r#"(module
(import "host" "host_func1" (func (param i64)))
(import "host" "host_func2" (func (param i32)))
(import "host" "host_func3" (func (param i64)))
(import "host" "host_func4" (func (param i32)))
(import "host" "host_func5" (func (param i32)))
(import "host" "host_func6" (func (param i32)))
(import "host" "host_func7" (func (param i32)))
(import "host" "host_func8" (func (param i32)))

(func (export "call_host_func1")
      (call 0 (i64.const -1)))
(func (export "call_host_func2")
      (call 1 (i32.const -1)))
(func (export "call_host_func3")
      (call 2 (i64.const -1)))
(func (export "call_host_func4")
      (call 3 (i32.const -1)))
(func (export "call_host_func5")
      (call 4 (i32.const -1)))
(func (export "call_host_func6")
      (call 5 (i32.const -1)))
(func (export "call_host_func7")
      (call 6 (i32.const -1)))
(func (export "call_host_func8")
      (call 7 (i32.const -1)))
)"#;
    let module = Module::new(&store, wat).map_err(|e| format!("{e:?}"))?;
    let imports = imports! {
        "host" => {
            "host_func1" => Function::new_typed(&mut store, |p: u64| {
                println!("host_func1: Found number {p}");
                assert_eq!(p, u64::MAX);
            }),
            "host_func2" => Function::new_typed(&mut store, |p: u32| {
                println!("host_func2: Found number {p}");
                assert_eq!(p, u32::MAX);
            }),
            "host_func3" => Function::new_typed(&mut store, |p: i64| {
                println!("host_func3: Found number {p}");
                assert_eq!(p, -1);
            }),
            "host_func4" => Function::new_typed(&mut store, |p: i32| {
                println!("host_func4: Found number {p}");
                assert_eq!(p, -1);
            }),
            "host_func5" => Function::new_typed(&mut store, |p: i16| {
                println!("host_func5: Found number {p}");
                assert_eq!(p, -1);
            }),
            "host_func6" => Function::new_typed(&mut store, |p: u16| {
                println!("host_func6: Found number {p}");
                assert_eq!(p, u16::MAX);
            }),
            "host_func7" => Function::new_typed(&mut store, |p: i8| {
                println!("host_func7: Found number {p}");
                assert_eq!(p, -1);
            }),
            "host_func8" => Function::new_typed(&mut store, |p: u8| {
                println!("host_func8: Found number {p}");
                assert_eq!(p, u8::MAX);
            }),
        }
    };
    let instance = Instance::new(&mut store, &module, &imports).map_err(|e| format!("{e:?}"))?;

    let f1: TypedFunction<(), ()> = instance
        .exports
        .get_typed_function(&store, "call_host_func1")
        .map_err(|e| format!("{e:?}"))?;
    let f2: TypedFunction<(), ()> = instance
        .exports
        .get_typed_function(&store, "call_host_func2")
        .map_err(|e| format!("{e:?}"))?;
    let f3: TypedFunction<(), ()> = instance
        .exports
        .get_typed_function(&store, "call_host_func3")
        .map_err(|e| format!("{e:?}"))?;
    let f4: TypedFunction<(), ()> = instance
        .exports
        .get_typed_function(&store, "call_host_func4")
        .map_err(|e| format!("{e:?}"))?;
    let f5: TypedFunction<(), ()> = instance
        .exports
        .get_typed_function(&store, "call_host_func5")
        .map_err(|e| format!("{e:?}"))?;
    let f6: TypedFunction<(), ()> = instance
        .exports
        .get_typed_function(&store, "call_host_func6")
        .map_err(|e| format!("{e:?}"))?;
    let f7: TypedFunction<(), ()> = instance
        .exports
        .get_typed_function(&store, "call_host_func7")
        .map_err(|e| format!("{e:?}"))?;
    let f8: TypedFunction<(), ()> = instance
        .exports
        .get_typed_function(&store, "call_host_func8")
        .map_err(|e| format!("{e:?}"))?;

    f1.call(&mut store).map_err(|e| format!("{e:?}"))?;
    f2.call(&mut store).map_err(|e| format!("{e:?}"))?;
    f3.call(&mut store).map_err(|e| format!("{e:?}"))?;
    f4.call(&mut store).map_err(|e| format!("{e:?}"))?;
    f5.call(&mut store).map_err(|e| format!("{e:?}"))?;
    f6.call(&mut store).map_err(|e| format!("{e:?}"))?;
    f7.call(&mut store).map_err(|e| format!("{e:?}"))?;
    f8.call(&mut store).map_err(|e| format!("{e:?}"))?;

    Ok(())
}

#[engine_test]
#[allow(unused_attributes)]
fn module_custom_sections() -> Result<(), String> {
    let store = Store::default();
    let custom_section_wasm_bytes = include_bytes!("simple-name-section.wasm");
    let module = Module::new(&store, custom_section_wasm_bytes).map_err(|e| format!("{e:?}"))?;
    let sections = module.custom_sections("name");
    let sections_vec: Vec<Box<[u8]>> = sections.collect();
    assert_eq!(sections_vec.len(), 1);
    assert_eq!(
        sections_vec[0],
        vec![2, 2, 36, 105, 1, 0, 0, 0].into_boxed_slice()
    );
    Ok(())
}

/// What a module's bytes say beyond its imports and exports is in its info
/// whichever backend compiled it: how its globals start, and whether it has
/// data that an instantiation writes.
// V8 modules have no info.
#[cfg(not(feature = "v8"))]
#[engine_test]
fn module_info_describes_global_initializers_and_active_data() -> Result<(), String> {
    use wasmer_types::{FunctionIndex, GlobalIndex, InitExpr, InitExprOp, entity::EntityRef};

    let store = Store::default();
    let wat = r#"(module
        (import "env" "base" (global $base i32))
        (memory 1)
        (global i32 (i32.const 7))
        (global (mut i64) (i64.const -1))
        (global f32 (f32.const 0.5))
        (global f64 (f64.const 1.5))
        (global i32 (global.get $base))
        (global i32 (i32.add (global.get $base) (i32.const 4)))
        (global funcref (ref.func $f))
        (global externref (ref.null extern))
        (func $f)
        (data (i32.const 0) "a")
        (data (global.get $base) "b")
        (data $passive "c"))"#;
    let module = Module::new(&store, wat).map_err(|e| format!("{e:?}"))?;
    let info = module.info();

    let base = GlobalIndex::new(0);
    let sum = [
        InitExprOp::GlobalGetI32(base),
        InitExprOp::I32Const(4),
        InitExprOp::I32Add,
    ];
    let expected = [
        GlobalInit::I32Const(7),
        GlobalInit::I64Const(-1),
        GlobalInit::F32Const(0.5),
        GlobalInit::F64Const(1.5),
        GlobalInit::GetGlobal(base),
        GlobalInit::Expr(InitExpr::new(sum)),
        GlobalInit::RefFunc(FunctionIndex::new(0)),
        GlobalInit::RefNullConst,
    ];
    let initializers: Vec<_> = info.global_initializers.values().cloned().collect();
    assert_eq!(initializers, expected);
    // The passive segment is not one an instantiation writes.
    assert_eq!(info.num_active_data_segments, 2);

    // An artifact does not store the number: it has the segments.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let artifact = module.serialize().map_err(|e| format!("{e:?}"))?;
        let read_back =
            unsafe { Module::deserialize(&store, artifact) }.map_err(|e| format!("{e:?}"))?;
        assert_eq!(read_back.info().num_active_data_segments, 2);
        assert_eq!(read_back.info().global_initializers.len(), expected.len());
    }

    // A host compiles initializers this engine cannot describe. Such a module
    // still compiles, and keeps none of its initializers.
    #[cfg(target_arch = "wasm32")]
    {
        let wat = r#"(module
            (global i32 (i32.const 7))
            (global externref (extern.convert_any (ref.i31 (i32.const 1)))))"#;
        let module = Module::new(&store, wat).map_err(|e| format!("{e:?}"))?;
        assert_eq!(module.info().globals.len(), 2);
        assert!(module.info().global_initializers.is_empty());
    }

    Ok(())
}

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "cranelift", feature = "llvm", feature = "singlepass")
))]
mod function_extents_tests {
    use super::*;

    /// Returns a [`Store`] backed by the sys engine using whatever compiler is
    /// available. Cranelift is preferred, then Singlepass, then LLVM.
    fn sys_store() -> Store {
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
        Store::new(engine)
    }

    #[test]
    fn returns_one_entry_per_local_function() -> Result<(), String> {
        let store = sys_store();
        let wat = r#"(module
            (func $f1 (result i32) i32.const 1)
            (func $f2 (result i32) i32.const 2)
            (func $f3 (param i32) (result i32) local.get 0)
        )"#;
        let module = Module::new(&store, wat).map_err(|e| format!("{e:?}"))?;
        let extents = module
            .sys_artifact()
            .expect("expected sys-backend module artifact")
            .finished_function_extents()
            .expect("JIT-compiled artifact must have function extents");

        assert_eq!(extents.len(), 3, "expected one extent per local function");
        let indices: Vec<u32> = extents.iter().map(|(i, _)| i.as_u32()).collect();
        assert_eq!(
            indices,
            vec![0, 1, 2],
            "indices must be sequential starting from 0"
        );
        for (index, extent) in &extents {
            assert!(
                !extent.ptr.0.is_null(),
                "function {} has null address",
                index.as_u32()
            );
            assert_ne!(
                extent.length,
                0,
                "function {} has zero length",
                index.as_u32()
            );
        }

        Ok(())
    }

    #[test]
    fn excludes_imported_functions() -> Result<(), String> {
        let store = sys_store();
        let wat = r#"(module
            (import "env" "f" (func (param i32)))
            (func $local1 (result i32) i32.const 42)
            (func $local2 (param i32) (result i32) local.get 0)
        )"#;
        let module = Module::new(&store, wat).map_err(|e| format!("{e:?}"))?;
        let extents = module
            .sys_artifact()
            .expect("expected sys-backend module artifact")
            .finished_function_extents()
            .expect("JIT-compiled artifact must have function extents");

        assert_eq!(
            extents.len(),
            2,
            "imported functions must not appear in extents"
        );
        let indices: Vec<u32> = extents.iter().map(|(i, _)| i.as_u32()).collect();
        assert_eq!(
            indices,
            vec![0, 1],
            "indices must be local (0-based), not global function indices"
        );

        Ok(())
    }
}

#[test]
#[cfg(unix)]
fn module_from_file_non_utf8_path() -> Result<(), String> {
    let store = Store::default();
    let wasm_bytes = wat2wasm(b"(module $name)").map_err(|e| format!("{e:?}"))?;

    let dir = tempfile::tempdir().map_err(|e| format!("{e:?}"))?;
    let non_utf8_name = OsStr::from_bytes(b"module_\xff\xfe.wasm");
    let path = dir.path().join(non_utf8_name);

    // Some platforms and file systems do not support non-UTF-8 paths, so skip them.
    if std::fs::write(&path, &wasm_bytes).is_err() {
        return Ok(());
    }

    let module = Module::from_file(&store, &path).map_err(|e| format!("{e:?}"))?;
    assert_eq!(module.name(), Some("name"));
    Ok(())
}

#[test]
// `Engine::default()` is a `sys` engine.
#[cfg(all(feature = "sys", not(feature = "v8-default")))]
fn funcrefs_of_a_module_compiled_by_another_engine() -> Result<(), String> {
    // Each engine has a registry of signatures, and the memory of the code it
    // compiled, of its own. The module keeps the engine that compiled it.
    let module = Module::new(
        &Engine::default(),
        r#"(module
            (type $t (func (param i64 i64 f32) (result f64)))
            (func $f (type $t) f64.const 1.5)
            (table (export "table") 1 funcref)
            (elem (i32.const 0) $f))"#,
    )
    .map_err(|e| format!("{e:?}"))?;
    let mut store = Store::new(Engine::default());
    let instance =
        Instance::new(&mut store, &module, &imports! {}).map_err(|e| format!("{e:?}"))?;
    let table = instance
        .exports
        .get_table("table")
        .map_err(|e| format!("{e:?}"))?;

    let Some(Value::FuncRef(Some(function))) = table.get(&mut store, 0) else {
        return Err("the table does not hold the function".into());
    };
    assert_eq!(
        function.ty(&store),
        FunctionType::new([Type::I64, Type::I64, Type::F32], [Type::F64])
    );
    let results = function
        .call(&mut store, &[Value::I64(0), Value::I64(0), Value::F32(0.0)])
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(results.to_vec(), vec![Value::F64(1.5)]);
    Ok(())
}

/// V8 drops a NUL at the end of a name when it looks up an export.
#[test]
#[cfg(all(feature = "v8", any(feature = "v8-default", not(feature = "sys"))))]
fn v8_refuses_an_export_name_that_ends_with_a_nul() {
    let store = Store::default();
    for (name, accepted) in [("f", true), ("f\\00g", true), ("f\\00", false)] {
        let module = Module::new(&store, format!(r#"(module (func (export "{name}")))"#));
        assert_eq!(module.is_ok(), accepted, "{name}");
    }
}
