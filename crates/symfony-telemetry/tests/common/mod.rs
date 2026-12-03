//! Test subscriber layer that records every span field as text.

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

    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        event.record(&mut Visitor(event.metadata().name(), &self.0));
    }
}
