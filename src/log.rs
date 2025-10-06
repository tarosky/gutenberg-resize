use core::fmt;
use std::io::{self, ErrorKind, Write};

use serde::ser::{SerializeMap, Serializer};
use serde_json::{Value, from_str};
use tracing::{
    Event, Subscriber,
    level_filters::LevelFilter,
    subscriber::{self, DefaultGuard},
};
use tracing_serde::{AsSerde, SerdeMapVisitor};

use tracing_subscriber::{
    EnvFilter,
    fmt::{FmtContext, FormatEvent, FormatFields, FormattedFields, format::Writer},
    registry::LookupSpan,
};

use crate::VERSION;

struct MyWriter<'a>(Writer<'a>);

impl Write for MyWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .write_str(
                std::str::from_utf8(buf).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?,
            )
            .map_err(|e| io::Error::new(ErrorKind::Other, e))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) struct MyEventFormat;

impl MyEventFormat {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl<S, N> FormatEvent<S, N> for MyEventFormat
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
    N: for<'writer> FormatFields<'writer> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        writer: Writer<'_>,
        event: &Event<'_>,
    ) -> std::fmt::Result
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        let meta = event.metadata();

        let mut writer = MyWriter(writer);
        let mut ser = serde_json::Serializer::new(&mut writer);
        let mut map = ser
            .serialize_map(None)
            .expect("starting str should be written");

        map.serialize_entry("level", &meta.level().as_serde())
            .expect("level field should be serialized");
        map.serialize_entry("version", VERSION)
            .expect("version field should be serialized");

        if let Some(leaf_span) = ctx.lookup_current() {
            for span in leaf_span.scope().from_root() {
                let ext = span.extensions();
                let data = ext
                    .get::<FormattedFields<N>>()
                    .expect("FormattedFields should be found");

                let Value::Object(fields) =
                    from_str::<Value>(data).expect("data should contain well-formed JSON")
                else {
                    panic!("span data must be of an object JSON type: {}", data);
                };

                for field in fields {
                    map.serialize_entry(&field.0, &field.1)
                        .expect("each span field should be serialized");
                }
            }
        }
        let mut visitor = SerdeMapVisitor::new(map);
        event.record(&mut visitor);
        visitor
            .take_serializer()
            .expect("each field should be serialized")
            .end()
            .expect("ending str should be written");

        writeln!(writer).map_err(|_e| fmt::Error)
    }
}

pub fn setup_log() -> DefaultGuard {
    let filter = EnvFilter::builder()
        .with_default_directive(LevelFilter::INFO.into())
        .from_env()
        .expect("env should be properly configured")
        .add_directive(
            "gutenberg_resize=debug"
                .parse()
                .expect("directive should be in correct format"),
        );

    subscriber::set_default(
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .json()
            .event_format(MyEventFormat::new())
            .finish(),
    )
}
