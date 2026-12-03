//! Test helpers: a subscriber layer that records every span field as
//! text, and an OpenTelemetry tracer that records every span it builds.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use tracing::Subscriber;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing_subscriber::layer::{Context, Layer};

/// One recorded field: span name, field name, value.
pub type Field3 = (String, String, String);

#[derive(Clone, Default)]
pub struct Recorder(pub Arc<Mutex<Vec<Field3>>>);

impl Recorder {
    pub fn fields(&self) -> Vec<Field3> {
        self.0.lock().unwrap().clone()
    }

    pub fn value(&self, field: &str) -> Option<String> {
        self.fields()
            .into_iter()
            .find(|(_, name, _)| name == field)
            .map(|(_, _, value)| value)
    }
}

struct Visitor<'a>(&'a str, &'a Mutex<Vec<Field3>>);

impl Visit for Visitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.push(field, value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.push(field, format!("{value:?}"));
    }
}

impl Visitor<'_> {
    fn push(&self, field: &Field, value: String) {
        let entry = (self.0.to_owned(), field.name().to_owned(), value);
        self.1.lock().unwrap().push(entry);
    }
}

impl<S> Layer<S> for Recorder
where
    S: Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, _id: &Id, _ctx: Context<'_, S>) {
        attrs.record(&mut Visitor(attrs.metadata().name(), &self.0));
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let name = ctx.span(id).map(|span| span.name()).unwrap_or_default();
        values.record(&mut Visitor(name, &self.0));
    }

    /// Also records the event's level and the name of its span.
    fn on_event(&self, event: &tracing::Event<'_>, ctx: Context<'_, S>) {
        let name = event.metadata().name();
        event.record(&mut Visitor(name, &self.0));
        let span = ctx
            .event_span(event)
            .map(|span| span.name())
            .unwrap_or_default();
        let mut fields = self.0.lock().unwrap();
        fields.push((
            name.to_owned(),
            "level".to_owned(),
            event.metadata().level().to_string(),
        ));
        fields.push((name.to_owned(), "span".to_owned(), span.to_owned()));
    }
}

/// One span built by [`OtelRecorder`].
#[derive(Clone, Debug)]
pub struct OtelSpan {
    pub name: String,
    pub context: opentelemetry::trace::SpanContext,
    /// Span id of the parent, `None` for a root.
    pub parent: Option<opentelemetry::trace::SpanId>,
    pub attributes: Vec<opentelemetry::KeyValue>,
    pub status: opentelemetry::trace::Status,
}

impl OtelSpan {
    pub fn attribute(&self, key: &str) -> Option<opentelemetry::Value> {
        self.attributes
            .iter()
            .rev()
            .find(|kv| kv.key.as_str() == key)
            .map(|kv| kv.value.clone())
    }
}

/// Tracer that gives each span real ids (a child keeps its parent's trace
/// id) and records it, so tests can check parents and attributes.
#[derive(Clone, Default)]
pub struct OtelRecorder {
    spans: Arc<Mutex<Vec<OtelSpan>>>,
    next_id: Arc<std::sync::atomic::AtomicU64>,
}

impl OtelRecorder {
    pub fn spans(&self) -> Vec<OtelSpan> {
        self.spans.lock().unwrap().clone()
    }

    pub fn span(&self, name: &str) -> OtelSpan {
        self.spans()
            .into_iter()
            .find(|span| span.name == name)
            .unwrap_or_else(|| panic!("no span named {name}"))
    }
}

pub struct RecordedSpan {
    index: usize,
    context: opentelemetry::trace::SpanContext,
    spans: Arc<Mutex<Vec<OtelSpan>>>,
}

impl opentelemetry::trace::Tracer for OtelRecorder {
    type Span = RecordedSpan;

    fn build_with_context(
        &self,
        builder: opentelemetry::trace::SpanBuilder,
        parent_cx: &opentelemetry::Context,
    ) -> RecordedSpan {
        use opentelemetry::trace::{
            SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState,
        };
        use std::sync::atomic::Ordering;

        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let parent = parent_cx.span().span_context().clone();
        // A child keeps its parent's sampled flag.
        let (trace_id, parent_id, flags) = if parent.is_valid() {
            (
                parent.trace_id(),
                Some(parent.span_id()),
                parent.trace_flags(),
            )
        } else {
            (TraceId::from(u128::from(id)), None, TraceFlags::SAMPLED)
        };
        let context = SpanContext::new(trace_id, SpanId::from(id), flags, false, TraceState::NONE);
        let mut spans = self.spans.lock().unwrap();
        spans.push(OtelSpan {
            name: builder.name.to_string(),
            context: context.clone(),
            parent: parent_id,
            attributes: builder.attributes.unwrap_or_default(),
            status: opentelemetry::trace::Status::Unset,
        });
        RecordedSpan {
            index: spans.len() - 1,
            context,
            spans: self.spans.clone(),
        }
    }
}

impl opentelemetry::trace::Span for RecordedSpan {
    fn add_event_with_timestamp<T>(
        &mut self,
        _name: T,
        _timestamp: std::time::SystemTime,
        _attributes: Vec<opentelemetry::KeyValue>,
    ) where
        T: Into<std::borrow::Cow<'static, str>>,
    {
    }

    fn span_context(&self) -> &opentelemetry::trace::SpanContext {
        &self.context
    }

    fn is_recording(&self) -> bool {
        true
    }

    fn set_attribute(&mut self, attribute: opentelemetry::KeyValue) {
        self.spans.lock().unwrap()[self.index]
            .attributes
            .push(attribute);
    }

    fn set_status(&mut self, status: opentelemetry::trace::Status) {
        self.spans.lock().unwrap()[self.index].status = status;
    }

    fn update_name<T>(&mut self, new_name: T)
    where
        T: Into<std::borrow::Cow<'static, str>>,
    {
        self.spans.lock().unwrap()[self.index].name = new_name.into().into_owned();
    }

    fn add_link(
        &mut self,
        _span_context: opentelemetry::trace::SpanContext,
        _attributes: Vec<opentelemetry::KeyValue>,
    ) {
    }

    fn end_with_timestamp(&mut self, _timestamp: std::time::SystemTime) {}
}
