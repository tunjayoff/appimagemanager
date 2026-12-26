use std::sync::LazyLock;
use tokio::runtime::Runtime;

static TOKIO_RT: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("aim-worker")
        .build()
        .unwrap_or_else(|e| panic!("failed to initialize Tokio runtime: {e}"))
});

/// Returns a reference to the shared background Tokio runtime.
#[must_use]
pub fn tokio_runtime() -> &'static Runtime {
    &TOKIO_RT
}
