//! A fixed `funcref` table that the LLVM compiler finds nothing changes gets
//! `TableStyle::ReadonlyCallerChecksSignature`: calls through it work, and the
//! runtime refuses to change it.

use anyhow::Result;
use wasmer_engine::*;

const WAT: &str = r#"(module
  (type $t (func (result i32)))
  (table $table (export "table") 3 3 funcref)
  (elem (i32.const 1) $ten $twenty)
  (func $ten (type $t) i32.const 10)
  (func $twenty (type $t) i32.const 20)
  (func (export "call") (param i32) (result i32)
    (call_indirect (type $t) (local.get 0))))"#;

fn instance(readonly_funcref_table: bool) -> Result<(Store, Instance)> {
    let mut compiler = wasmer_compiler_llvm::LLVM::new();
    compiler.readonly_funcref_table(readonly_funcref_table);
    let engine: Engine = wasmer_engine::sys::EngineBuilder::new(compiler)
        .engine()
        .into();
    let mut store = Store::new(engine);
    let module = Module::new(&store, WAT)?;
    let instance = Instance::new(&mut store, &module, &imports! {})?;
    Ok((store, instance))
}

#[test]
fn a_readonly_funcref_table_is_called_through_and_cannot_change() -> Result<()> {
    for readonly in [false, true] {
        let (mut store, instance) = instance(readonly)?;
        let call = instance
            .exports
            .get_typed_function::<i32, i32>(&store, "call")?;
        assert_eq!(call.call(&mut store, 1)?, 10);
        assert_eq!(call.call(&mut store, 2)?, 20);
        let table = instance.exports.get_table("table")?;
        assert_eq!(
            table.grow(&mut store, 0, Value::FuncRef(None)).is_err(),
            readonly,
            "a read-only table refuses even an empty growth"
        );
    }
    Ok(())
}
