use super::*;
use crate::StoreObjects;

/// Does nothing when dropped: unsupported platforms do not track entries.
pub struct InterruptInstallGuard(());

impl InterruptInstallGuard {
    /// On unsupported platforms interrupts are not tracked.
    pub fn is_interrupted(&self) -> bool {
        false
    }
}

/// Install interrupt state for the given store.
///
/// On unsupported platforms this is a no-op.
#[inline]
pub fn install(_objects: &StoreObjects) -> Result<InterruptInstallGuard, InstallError> {
    Ok(InterruptInstallGuard(()))
}

/// Returns whether the given store has been interrupted.
///
/// On unsupported platforms interrupts are not tracked.
#[inline]
pub fn is_interrupted(_objects: &StoreObjects) -> bool {
    false
}

/// Clears nothing: unsupported platforms do not track waits.
pub struct WaitRegistration;

/// On unsupported platforms waits cannot be interrupted.
pub fn register_waiter(
    _objects: &StoreObjects,
    _waiter: &std::sync::Arc<crate::Waiter>,
) -> WaitRegistration {
    WaitRegistration
}
