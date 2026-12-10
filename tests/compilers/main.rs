//! This test suite does all the tests that involve any compiler
//! implementation, such as: singlepass, cranelift or llvm depending
//! on what's available on the target.

#[macro_use]
extern crate compiler_test_derive;

mod artifact;
mod config;
mod deterministic;
mod imports;
#[cfg(unix)]
mod interrupt;
mod issues;
#[cfg(feature = "middlewares")]
mod metering;
mod middlewares;
mod multi_value_imports;
mod progress;
#[cfg(feature = "llvm")]
mod readonly_table;
mod serialize;
mod shared_memory;
mod traps;
mod typed_functions;
#[cfg(feature = "wast")]
mod wast;

pub use crate::config::{Compiler, Config};
#[cfg(feature = "wast")]
pub use crate::wast::run_wast;
