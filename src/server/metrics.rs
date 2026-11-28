//! `/metrics`: polls pgmq (unless a recent poll can be reused) and serves
//! every registered metric, in the format the scraper asks for.

use std::time::Duration;

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};

use super::AppState;
use crate::registry::{self, Format};

/// Refreshes the pgmq metrics within the scrape's timeout, then encodes the
/// registry in the negotiated format.
pub(super) async fn handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let accept = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok());
    let format = negotiate_format(accept);

    let header = headers
        .get("x-prometheus-scrape-timeout-seconds")
        .and_then(|v| v.to_str().ok());
    let timeout = scrape_timeout(header, state.scrape_max_timeout);
    state.monitor.refresh(timeout).await;

    match registry::encode(&state.registry, format) {
        Ok(body) => (
            [
                (header::CONTENT_TYPE, format.content_type()),
                (header::VARY, "Accept"),
            ],
            body,
        )
            .into_response(),
        Err(error) => {
            tracing::error!(%error, "failed to encode metrics");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                "failed to encode metrics\n",
            )
                .into_response()
        }
    }
}

/// How long a scrape may take: its timeout from the
/// `X-Prometheus-Scrape-Timeout-Seconds` header, capped at `max`, or `max`
/// when the header is missing or unusable.
fn scrape_timeout(header: Option<&str>, max: Duration) -> Duration {
    header
        .and_then(|v| v.trim().parse::<f64>().ok())
        .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
        .filter(|timeout| !timeout.is_zero())
        .map_or(max, |timeout| timeout.min(max))
}

/// Picks the response format from an `Accept` header value, honouring
/// q-values. Falls back to the Prometheus text format when the header is
/// missing or names nothing we can produce more specifically.
fn negotiate_format(accept: Option<&str>) -> Format {
    let Some(accept) = accept else {
        return Format::Prometheus;
    };

    // Highest q wins; ties go to the earliest entry.
    let mut best: Option<(f32, Format)> = None;
    for range in accept.split(',') {
        let Ok(mime) = range.trim().parse::<mime::Mime>() else {
            continue;
        };
        let q: f32 = mime
            .get_param("q")
            .map_or(Some(1.0), |q| q.as_str().parse().ok())
            .unwrap_or(0.0);
        let supported_version = mime
            .get_param("version")
            .is_none_or(|v| v == "1.0.0" || v == "0.0.1");

        let format = match mime.essence_str() {
            "application/openmetrics-text" if supported_version => Format::OpenMetrics,
            "text/plain" | "text/*" | "*/*" => Format::Prometheus,
            _ => continue,
        };
        if q > 0.0 && best.is_none_or(|(best_q, _)| q > best_q) {
            best = Some((q, format));
        }
    }
    best.map_or(Format::Prometheus, |(_, format)| format)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrape_timeout_is_the_header_capped_at_the_max() {
        let secs = Duration::from_secs_f64;
        let max = secs(30.0);
        for (header, expected) in [
            (None, secs(30.0)),
            (Some("10"), secs(10.0)),
            (Some(" 2.5 "), secs(2.5)),
            (Some("30"), secs(30.0)),
            (Some("120"), secs(30.0)),
            (Some("0"), secs(30.0)),
            (Some("-3"), secs(30.0)),
            (Some("ten"), secs(30.0)),
        ] {
            assert_eq!(scrape_timeout(header, max), expected, "{header:?}");
        }
    }

    #[test]
    fn negotiation() {
        use Format::*;
        let cases = [
            (None, Prometheus),
            (Some(""), Prometheus),
            (Some("*/*"), Prometheus),
            (Some("text/plain"), Prometheus),
            (Some("application/json"), Prometheus),
            (Some("application/openmetrics-text"), OpenMetrics),
            (
                Some("application/openmetrics-text; version=1.0.0"),
                OpenMetrics,
            ),
            (
                Some("application/openmetrics-text; version=2.0.0"),
                Prometheus,
            ),
            (Some("application/openmetrics-text;q=0"), Prometheus),
            (
                Some("text/plain;q=0.9, application/openmetrics-text"),
                OpenMetrics,
            ),
            (Some("text/plain, application/openmetrics-text"), Prometheus),
            (
                Some("text/plain;q=0.5, application/openmetrics-text;q=0.4"),
                Prometheus,
            ),
            // What Prometheus 3.x sends by default.
            (
                Some(
                    "application/openmetrics-text;version=1.0.0;escaping=allow-utf-8;q=0.6,\
                     application/openmetrics-text;version=0.0.1;q=0.5,\
                     text/plain;version=1.0.0;escaping=allow-utf-8;q=0.4,\
                     text/plain;version=0.0.4;q=0.3,*/*;q=0.2",
                ),
                OpenMetrics,
            ),
            // Malformed entries are skipped entirely.
            (
                Some("not a media type, application/openmetrics-text"),
                OpenMetrics,
            ),
            (
                Some("application/openmetrics-text;=broken, text/plain;q=0.5"),
                Prometheus,
            ),
            (Some("application/openmetrics-text;q=abc"), Prometheus),
            // Prometheus configured with `scrape_protocols: [PrometheusText0.0.4]`.
            (Some("text/plain;version=0.0.4;q=0.3,*/*;q=0.2"), Prometheus),
        ];
        for (accept, expected) in cases {
            assert_eq!(negotiate_format(accept), expected, "Accept: {accept:?}");
        }
    }
}
