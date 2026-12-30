//! A supervisor is only made on tokio, and not every test is one of tokio's.

use std::sync::LazyLock;

use tokio::runtime::{Handle, Runtime};

/// Makes something on the tokio of the test, or on one for all those that have none.
pub fn on_tokio<T>(make: impl FnOnce() -> T) -> T {
    static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().unwrap());
    let runtime = Handle::try_current().unwrap_or_else(|_| RUNTIME.handle().clone());
    let _here = runtime.enter();
    make()
}
