//! Micro-bench for the host -> wasm typed-call latency: the cost of
//! `TypedFunction::call` around a guest body that does next to nothing, for
//! every compiler enabled in the build and a few signature shapes.
//!
//! Run from the repository root:
//!
//! ```shell
//! cargo bench --locked -p wasmer-workspace --features singlepass,cranelift,llvm --bench typed_call
//! ```
//!
//! Leave out the compilers you do not have; each enabled one gets its own
//! `typed_call/<compiler>/<case>` group.
//!
//!   * Every guest body is a handful of instructions, so virtually all of the
//!     measured time is the host -> guest transition and the argument and
//!     result marshaling done by `TypedFunction`.
//!   * The `TypedFunction` handle is fetched once outside the timer, so the
//!     export-name lookup is amortized away.
//!   * `black_box` on the arguments and return value keeps the host compiler
//!     from folding the call away.
//!   * Criterion handles warmup, sample count, and outlier reporting.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use wasmer_engine::{Engine, Instance, Module, Store, TypedFunction, imports};

const WAT: &str = r#"
(module
    (func (export "noop"))
    (func (export "lit") (result i32)
        i32.const 1
        i32.const 1
        i32.add)
    (func (export "add") (param i32 i32) (result i32)
        local.get 0
        local.get 1
        i32.add)
    (func (export "mix") (param i64 f64) (result f64)
        (f64.add (f64.convert_i64_s (local.get 0)) (local.get 1)))
    ;; Ten arguments: some go on the stack on both x86_64 and AArch64.
    (func (export "many") (param i64 i64 i64 i64 i64 i64 i64 i64 i64 i64) (result i64)
        (i64.add (local.get 0) (local.get 9)))
    ;; Two results.
    (func (export "swap") (param i32 i32) (result i32 i32)
        local.get 1
        local.get 0))
"#;

fn engines() -> Vec<(&'static str, Engine)> {
    #[allow(unused_mut)]
    let mut engines: Vec<(&'static str, Engine)> = Vec::new();
    #[cfg(feature = "singlepass")]
    engines.push((
        "singlepass",
        wasmer_compiler_singlepass::Singlepass::default().into(),
    ));
    #[cfg(feature = "cranelift")]
    engines.push((
        "cranelift",
        wasmer_compiler_cranelift::Cranelift::default().into(),
    ));
    #[cfg(feature = "llvm")]
    engines.push(("llvm", wasmer_compiler_llvm::LLVM::default().into()));
    engines
}

fn typed_call(c: &mut Criterion) {
    for (name, engine) in engines() {
        let mut store = Store::new(engine);
        let module = Module::new(&store, WAT).expect("compile");
        let instance = Instance::new(&mut store, &module, &imports! {}).expect("instantiate");
        let exports = &instance.exports;
        let noop: TypedFunction<(), ()> = exports.get_typed_function(&store, "noop").unwrap();
        let lit: TypedFunction<(), i32> = exports.get_typed_function(&store, "lit").unwrap();
        let add: TypedFunction<(i32, i32), i32> =
            exports.get_typed_function(&store, "add").unwrap();
        let mix: TypedFunction<(i64, f64), f64> =
            exports.get_typed_function(&store, "mix").unwrap();
        #[allow(clippy::type_complexity)]
        let many: TypedFunction<(i64, i64, i64, i64, i64, i64, i64, i64, i64, i64), i64> =
            exports.get_typed_function(&store, "many").unwrap();
        let swap: TypedFunction<(i32, i32), (i32, i32)> =
            exports.get_typed_function(&store, "swap").unwrap();

        assert_eq!(lit.call(&mut store).unwrap(), 2);
        assert_eq!(add.call(&mut store, 1, 2).unwrap(), 3);
        assert_eq!(mix.call(&mut store, 2, 0.5).unwrap(), 2.5);
        assert_eq!(
            many.call(&mut store, 1, 0, 0, 0, 0, 0, 0, 0, 0, 10)
                .unwrap(),
            11
        );
        assert_eq!(swap.call(&mut store, 1, 2).unwrap(), (2, 1));

        let mut group = c.benchmark_group(format!("typed_call/{name}"));
        group.bench_function("noop", |b| {
            b.iter(|| black_box(noop.call(&mut store).unwrap()))
        });
        group.bench_function("lit", |b| {
            b.iter(|| black_box(lit.call(&mut store).unwrap()))
        });
        group.bench_function("add_i32_i32", |b| {
            b.iter(|| black_box(add.call(&mut store, black_box(1), black_box(1)).unwrap()))
        });
        group.bench_function("mix_i64_f64", |b| {
            b.iter(|| black_box(mix.call(&mut store, black_box(1), black_box(0.5)).unwrap()))
        });
        group.bench_function("many_10xi64", |b| {
            b.iter(|| {
                let a = black_box(1);
                black_box(many.call(&mut store, a, a, a, a, a, a, a, a, a, a).unwrap())
            })
        });
        group.bench_function("swap_multi_value", |b| {
            b.iter(|| black_box(swap.call(&mut store, black_box(1), black_box(2)).unwrap()))
        });
        group.finish();
    }
}

/// Sanity baseline: the same `1 + 1` in native Rust with `black_box` on the
/// inputs, to anchor the numbers above.
fn native_baseline(c: &mut Criterion) {
    c.bench_function("native_baseline/one_plus_one", |b| {
        b.iter(|| {
            let r = black_box(1i32) + black_box(1i32);
            black_box(r);
        });
    });
}

criterion_group!(benches, typed_call, native_baseline);
criterion_main!(benches);
