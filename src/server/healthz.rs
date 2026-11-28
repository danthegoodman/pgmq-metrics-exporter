//! `/healthz`: process liveness.

/// Always 200: the process is up and serving HTTP.
pub(super) async fn handler() -> &'static str {
    "ok\n"
}
