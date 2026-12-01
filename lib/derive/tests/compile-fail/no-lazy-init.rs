extern crate wasmer_engine;

use wasmer_engine::{LazyInit, Memory, WasmerEnv};

#[derive(WasmerEnv)]
struct ExportNotWrappedInLazyInit {
    #[wasmer(export)]
    memory: Memory, //~ WasmerEnv derive expects all `export`s to be wrapped in `LazyInit`
}

fn main() {}
