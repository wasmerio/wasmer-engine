//! Tracks cooperative host interrupts for running and suspended Wasm calls.
//!
//! This module is meant to be used from within the wasmer-engine crate. Embedders
//! should not call any of the functions here; instead, they should go
//! through `wasmer_engine::Store::interrupter`.

// TODO: Windows support

use thiserror::Error;
use wasmer_types::StoreId;

#[cfg(all(unix, not(feature = "baremetal")))]
mod unix;
#[cfg(all(unix, not(feature = "baremetal")))]
pub use unix::*;

// Without OS trap handling, never protect the poll address.
#[cfg(any(not(unix), feature = "baremetal"))]
mod unsupported;
#[cfg(any(not(unix), feature = "baremetal"))]
pub use unsupported::*;

#[derive(Debug, Error)]
#[allow(missing_docs)]
pub enum InstallError {
    #[error("This store was already interrupted and can't be entered again")]
    AlreadyInterrupted,
}

#[derive(Debug, Error)]
#[allow(missing_docs)]
pub enum InterruptError {
    #[error("Store not running")]
    StoreNotRunning,
    #[error("Could not change interrupt page protection: {0}")]
    PageProtection(String),
}

/// Uninstalls interrupt state when dropped
pub struct InterruptInstallGuard {
    store_id: StoreId,
}

impl Drop for InterruptInstallGuard {
    fn drop(&mut self) {
        let store_id = self.store_id;
        uninstall(store_id);
    }
}
