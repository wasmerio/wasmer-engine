extern crate wasmer_engine;

use wasmer_engine::{LazyInit, Memory, WasmerEnv};

#[derive(WasmerEnv)]
struct BadAttribute {
    #[wasmer(extraport)] //~ Unexpected identifier `extraport`. Expected `export`.
    memory: LazyInit<Memory>,
}

fn main() {}
