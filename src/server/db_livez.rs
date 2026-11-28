//! `/db-livez`: database connection liveness.

use axum::{extract::State, http::StatusCode, response::IntoResponse};

use super::AppState;

/// Database liveness: 200 while the database connection is up, 503 otherwise.
/// Reads the connection state kept in memory; does not query the database.
pub(super) async fn handler(State(state): State<AppState>) -> impl IntoResponse {
    if state.db.is_connected() {
        (StatusCode::OK, "ok\n")
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "database unavailable: not connected\n",
        )
    }
}
