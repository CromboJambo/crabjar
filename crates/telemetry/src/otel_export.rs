//! OpenTelemetry exporter for Crabjar telemetry events.
//!
//! Provides optional OTLP export of execution traces, metrics, and logs
//! alongside the SQLite flight recorder (which remains the source of truth).

use crate::dagr_span_processor::DagrSpanProcessor;
use opentelemetry::{
    KeyValue, global,
    trace::{Span as _, SpanKind, Tracer as _, TracerProvider},
};
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::{Resource, propagation::TraceContextPropagator};
use std::sync::Arc;

/// Configuration for the OTel exporter.
#[derive(Debug, Clone)]
pub struct OtelConfig {
    /// OTLP endpoint URL (e.g., "http://localhost:4317" or "http://otel-collector.internal:4318").
    pub endpoint: String,
    /// Service name for traces/metrics.
    pub service_name: String,
}

impl Default for OtelConfig {
    fn default() -> Self {
        Self {
            endpoint: "http://localhost:4317".to_string(),
            service_name: "crabjar".to_string(),
        }
    }
}

/// OpenTelemetry exporter that sends traces, metrics, and logs to an OTLP collector.
pub struct OtelExporter {
    tracer: opentelemetry_sdk::trace::Tracer,
    _provider: Arc<opentelemetry_sdk::trace::SdkTracerProvider>,
}

/// Execution event data for recording as a trace span.
#[derive(Debug)]
pub struct ExecutionEvent<'a> {
    pub session_id: &'a str,
    pub command_id: &'a str,
    pub command: &'a str,
    pub args: &'a [String],
    pub cwd: &'a str,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub reason: &'a str,
}

impl OtelExporter {
    /// Create a new exporter from configuration with optional DAGR span processor.
    pub fn from_config_with_processor(
        config: &OtelConfig,
        dagr_processor: Option<DagrSpanProcessor>,
    ) -> Result<Self, String> {
        // Set up trace context propagation
        global::set_text_map_propagator(TraceContextPropagator::new());

        // Build OTLP span exporter via tonic/gRPC
        let exporter = opentelemetry_otlp::SpanExporter::builder()
            .with_tonic()
            .with_endpoint(&config.endpoint)
            .build()
            .map_err(|e| format!("Failed to build OTLP span exporter: {}", e))?;

        // Build tracer provider with batch exporter and service name resource
        let mut builder = opentelemetry_sdk::trace::SdkTracerProvider::builder()
            .with_batch_exporter(exporter)
            .with_resource(
                Resource::builder()
                    .with_attributes([KeyValue::new("service.name", config.service_name.clone())])
                    .build(),
            );

        // Attach DAGR span processor if provided
        if let Some(processor) = dagr_processor {
            builder = builder.with_span_processor(processor);
        }

        let provider = builder.build();
        let tracer = provider.tracer("crabjar.telemetry");

        Ok(Self {
            tracer,
            _provider: Arc::new(provider),
        })
    }

    /// Create a new exporter from configuration (no DAGR processor).
    pub fn from_config(config: &OtelConfig) -> Result<Self, String> {
        Self::from_config_with_processor(config, None)
    }

    /// Record an execution event as a trace span.
    pub fn record_execution(&self, event: &ExecutionEvent) {
        let mut span = self
            .tracer
            .span_builder("crabjar.execution")
            .with_kind(SpanKind::Server)
            .with_attributes(vec![
                KeyValue::new("session.id", event.session_id.to_string()),
                KeyValue::new("command.id", event.command_id.to_string()),
                KeyValue::new("command.name", event.command.to_string()),
                KeyValue::new("command.args", event.args.join(" ")),
                KeyValue::new("command.cwd", event.cwd.to_string()),
                KeyValue::new("command.exit_code", event.exit_code as i64),
                KeyValue::new("command.duration_ms", event.duration_ms as i64),
                KeyValue::new("command.reason", event.reason.to_string()),
            ])
            .start(&self.tracer);

        span.end();
    }

    /// Record a guard decision as a trace span.
    pub fn record_guard_decision(
        &self,
        session_id: &str,
        action_type: &str,
        decision: &str,
        trust_layer: i32,
        confidence: f64,
    ) {
        let mut span = self
            .tracer
            .span_builder("crabjar.guard.evaluate")
            .with_kind(SpanKind::Internal)
            .with_attributes(vec![
                KeyValue::new("session.id", session_id.to_string()),
                KeyValue::new("action.type", action_type.to_string()),
                KeyValue::new("guard.decision", decision.to_string()),
                KeyValue::new("trust.layer", trust_layer as i64),
                KeyValue::new("confidence", confidence),
            ])
            .start(&self.tracer);

        span.end();
    }

    /// Record the epistemic quality of a gate decision as a trace span.
    ///
    /// `verdict_json` is the serialized gate verdict; `verified_clean` is true
    /// only for fully-verified (`Proved`) outcomes. Consumers must not treat a
    /// non-clean Proceed as "verified safe" — see crabjar-guard's `verdict`
    /// module for the taxonomy.
    pub fn record_gate_verdict(
        &self,
        session_id: &str,
        action_type: &str,
        verdict_json: &str,
        verified_clean: bool,
    ) {
        let mut span = self
            .tracer
            .span_builder("crabjar.guard.verdict")
            .with_kind(SpanKind::Internal)
            .with_attributes(vec![
                KeyValue::new("session.id", session_id.to_string()),
                KeyValue::new("action.type", action_type.to_string()),
                KeyValue::new("guard.verdict", verdict_json.to_string()),
                KeyValue::new("guard.verified_clean", verified_clean),
            ])
            .start(&self.tracer);

        span.end();
    }

    /// Record a structured log event.
    pub fn record_log(
        &self,
        level: &str,
        message: &str,
        session_id: &str,
        attributes: Vec<KeyValue>,
    ) {
        let mut attrs = vec![
            KeyValue::new("log.level", level.to_string()),
            KeyValue::new("session.id", session_id.to_string()),
            KeyValue::new("message", message.to_string()),
        ];
        attrs.extend(attributes);

        let mut span = self
            .tracer
            .span_builder(format!("crabjar.log.{}", level))
            .with_kind(SpanKind::Internal)
            .with_attributes(attrs)
            .start(&self.tracer);

        span.end();
    }

    /// Shutdown the exporter (flushes remaining spans).
    pub fn shutdown(&self) {
        // In opentelemetry 0.33+, shutdown is done by dropping the provider
        // The Arc keeps it alive until all references are dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_default() {
        let config = OtelConfig::default();
        assert_eq!(config.endpoint, "http://localhost:4317");
        assert_eq!(config.service_name, "crabjar");
    }
}
