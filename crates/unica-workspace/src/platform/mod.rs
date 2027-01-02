pub(crate) mod filesystem;
pub(crate) mod host;
pub(crate) mod secure_read;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(any(test, feature = "test-support"))]
pub(crate) mod testing;

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod filesystem_contract_tests;

pub(crate) mod state_stream;

#[cfg(all(windows, target_pointer_width = "64"))]
pub(crate) mod name_oplocks;
#[cfg(not(all(windows, target_pointer_width = "64")))]
pub(crate) mod name_oplocks {
    pub struct WalkGuard;
    pub fn begin_work(_: Box<dyn Fn() -> bool>) -> WalkGuard {
        WalkGuard
    }
}
