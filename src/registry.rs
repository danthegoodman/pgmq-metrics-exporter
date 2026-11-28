//! Encoding the metrics registry in the exposition formats `/metrics` serves.
//!
//! Every component registers its metrics while `main` builds it; after that it
//! is shared read-only, so it needs no lock.

use prometheus_client::{
    encoding::{prometheus_text, text},
    registry::Registry,
};

/// An exposition format the registry can be encoded in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Prometheus text format, version 0.0.4.
    Prometheus,
    /// OpenMetrics text format, version 1.0.0.
    OpenMetrics,
}

impl Format {
    pub fn content_type(self) -> &'static str {
        match self {
            Format::Prometheus => prometheus_text::CONTENT_TYPE,
            Format::OpenMetrics => "application/openmetrics-text; version=1.0.0; charset=utf-8",
        }
    }
}

/// Encodes every registered metric in `format`.
pub fn encode(registry: &Registry, format: Format) -> Result<String, std::fmt::Error> {
    let mut body = String::new();
    match format {
        Format::Prometheus => prometheus_text::encode(&mut body, registry)?,
        Format::OpenMetrics => text::encode(&mut body, registry)?,
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use prometheus_client::metrics::counter::Counter;

    fn registry_with_counter() -> Registry {
        let mut registry = Registry::default();
        let counter: Counter = Counter::default();
        counter.inc_by(3);
        registry.register("test_events", "Events seen", counter);
        registry
    }

    #[test]
    fn encodes_prometheus_text() {
        let out = encode(&registry_with_counter(), Format::Prometheus).unwrap();
        assert_eq!(
            out,
            "# HELP test_events_total Events seen.\n\
             # TYPE test_events_total counter\n\
             test_events_total 3\n"
        );
    }

    #[test]
    fn encodes_openmetrics() {
        let out = encode(&registry_with_counter(), Format::OpenMetrics).unwrap();
        assert_eq!(
            out,
            "# HELP test_events Events seen.\n\
             # TYPE test_events counter\n\
             test_events_total 3\n\
             # EOF\n"
        );
    }

    #[test]
    fn content_types() {
        assert_eq!(
            Format::Prometheus.content_type(),
            "text/plain; version=0.0.4; charset=utf-8"
        );
        assert_eq!(
            Format::OpenMetrics.content_type(),
            "application/openmetrics-text; version=1.0.0; charset=utf-8"
        );
    }
}
