//! Logging built on [tracing](https://crates.io/crates/tracing),
//! [tracing-subscriber](https://crates.io/crates/tracing-subscriber) and
//! [tracing-appender](https://crates.io/crates/tracing-appender).
//!
//! Log events with the [`tracing`] macros; this module only configures where
//! and how they are written. By default logs are colored, written at `INFO` level, and routed
//! to stderr for `WARN`/`ERROR` and stdout for the rest. Writes go through a non-blocking
//! worker thread, so keep the [`LoggerGuard`] alive until the program exits.
//!
//! # Example
//!
//! ```rust
//! use axum_cloud::logger::LoggerBuilder;
//! use axum_cloud::tracing::{self, Level};
//!
//! let guard = LoggerBuilder::new().level(Level::INFO).start();
//! tracing::info!("server started");
//! drop(guard); // flush and stop the logger threads
//! ```

use std::{borrow::Cow, fmt, io, path::PathBuf, sync::Mutex};

use chrono::Local;
use tracing::{Event, Level, Subscriber};
pub use tracing_appender;
pub use tracing_appender::rolling::Rotation;
use tracing_appender::{
    non_blocking::{NonBlocking, WorkerGuard},
    rolling::RollingFileAppender,
};
pub use tracing_subscriber;
use tracing_subscriber::{
    Layer,
    field::RecordFields,
    filter::LevelFilter,
    fmt::{
        FmtContext, FormattedFields,
        format::{FormatEvent, FormatFields, Writer},
        writer::MakeWriterExt,
    },
    layer::SubscriberExt,
    registry::{LookupSpan, Registry},
    util::SubscriberInitExt,
};

/// Log a message at `ERROR` level and terminate the process with exit code 1.
///
/// Takes the same arguments as [`tracing::error!`].
///
/// Before exiting, [`flush`] is called so that every log entry queued so far (including
/// this one) has been written out. Destructors will not run — in particular
/// [`LoggerGuard`] is **not** dropped — so only call this when the process cannot continue.
///
/// # Examples
/// ```no_run
/// use axum_cloud::fatal;
///
/// let path = "config.yml";
/// fatal!("config file not found: {}", path);
/// ```
#[cfg(feature = "logger")]
#[macro_export]
macro_rules! fatal {
    ($($arg:tt)*) => {{
        $crate::tracing::error!($($arg)*);
        $crate::logger::flush();
        std::process::exit(1);
    }};
}

/// Unwrap a [`Result`](std::result::Result), or log the error's
/// [`Display`](std::fmt::Display) output via [`fatal!`] and exit with code 1.
///
/// Expands at the call site, so the log records the caller's module, file and line.
///
/// # Examples
/// ```no_run
/// use axum_cloud::unwrap_fatal;
///
/// let home = unwrap_fatal!(std::env::var("HOME"));
/// ```
#[cfg(feature = "logger")]
#[macro_export]
macro_rules! unwrap_fatal {
    ($e:expr) => {
        match $e {
            ::core::result::Result::Ok(v) => v,
            ::core::result::Result::Err(e) => $crate::fatal!("{}", e),
        }
    };
}

/// Unwrap a [`Result`](std::result::Result), or log `msg` together with the error's
/// [`Display`](std::fmt::Display) output via [`fatal!`] and exit with code 1.
///
/// Expands at the call site, so the log records the caller's module, file and line.
///
/// # Examples
/// ```no_run
/// use axum_cloud::expect_fatal;
///
/// let home = expect_fatal!(std::env::var("HOME"), "HOME is not set");
/// ```
#[cfg(feature = "logger")]
#[macro_export]
macro_rules! expect_fatal {
    ($e:expr, $msg:expr) => {
        match $e {
            ::core::result::Result::Ok(v) => v,
            ::core::result::Result::Err(e) => $crate::fatal!("{}: {}", $msg, e),
        }
    };
}

/// Non-blocking worker guards of the running logger.
///
/// Dropping the guards drains the queued logs and stops the worker threads.
static GUARDS: Mutex<Vec<WorkerGuard>> = Mutex::new(Vec::new());

fn take_guards() -> Vec<WorkerGuard> {
    std::mem::take(&mut *GUARDS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Wait until every log entry queued before this call has been written out, then stop the
/// logger threads.
///
/// `tracing-appender` only flushes when its [`WorkerGuard`] is dropped, so this drains the
/// queue by dropping the guards: **logging produces no output after `flush` returns**.
/// It exists for process-exit paths such as [`fatal!`], where destructors will not run;
/// returns immediately if no logger has been started (or it was already flushed).
pub fn flush() {
    drop(take_guards());
}

/// Keep this guard alive while you use the logger.
///
/// Dropping it flushes pending logs and stops the logger threads; no more logs will be
/// recorded afterwards. This will wait for the logger threads to exit.
pub struct LoggerGuard;

impl Drop for LoggerGuard {
    fn drop(&mut self) {
        flush();
    }
}

/// Escape control characters in untrusted text for terminal output.
///
/// Printable text, including non-ASCII characters, is kept as-is. JSON escaping
/// libraries stop at C0 controls, but terminals in UTF-8 mode also interpret C1
/// controls (e.g. `U+009B` as CSI), so every `char::is_control` character is escaped.
///
/// ```
/// use axum_cloud::logger::escape_control;
///
/// assert_eq!(escape_control("a\nb"), "a\\nb");
/// assert_eq!(escape_control("plain 文本"), "plain 文本");
/// assert_eq!(escape_control("\u{9b}[31mred"), "\\u{9b}[31mred");
/// ```
pub fn escape_control(s: &str) -> Cow<'_, str> {
    if !s.chars().any(char::is_control) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_control() {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Builder for the tracing subscriber started by [`LoggerBuilder::start`].
///
/// Defaults to the colored console writer at `INFO` level without filename/line number;
/// see the individual setters for the customization points.
#[derive(Clone, Debug)]
pub struct LoggerBuilder {
    json: bool,
    level: Level,
    filename: bool,
    line_number: bool,
    ansi: bool,
    file: Option<(PathBuf, String)>,
    rotation: Rotation,
    max_log_files: usize,
}

impl Default for LoggerBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl LoggerBuilder {
    /// Create a new logger builder.
    /// Default is the colored writer, `INFO` level, no filename and line number.
    pub fn new() -> Self {
        Self {
            json: false,
            level: Level::INFO,
            filename: false,
            line_number: false,
            ansi: true,
            file: None,
            rotation: Rotation::NEVER,
            max_log_files: 0,
        }
    }

    /// Use JSON output instead of the colored console format.
    pub fn json(mut self) -> Self {
        self.json = true;
        self
    }

    /// Set the maximum log level.
    pub fn level(mut self, level: Level) -> Self {
        self.level = level;
        self
    }

    /// Include the file name in the log.
    pub fn filename(mut self) -> Self {
        self.filename = true;
        self
    }

    /// Include the line number in the log.
    pub fn line_number(mut self) -> Self {
        self.line_number = true;
        self
    }

    /// Enable or disable ANSI colors for the console output (default enabled).
    pub fn ansi(mut self, ansi: bool) -> Self {
        self.ansi = ansi;
        self
    }

    /// Also write logs to rolling files in `dir`, with file names starting with `prefix`.
    ///
    /// Files are written through a non-blocking worker and rotated according to
    /// [`Self::rotation`]. File output is never colored.
    pub fn file(mut self, dir: impl Into<PathBuf>, prefix: impl Into<String>) -> Self {
        self.file = Some((dir.into(), prefix.into()));
        self
    }

    /// Set the rolling file rotation interval (default [`Rotation::DAILY`]).
    ///
    /// Only takes effect when [`Self::file`] is set.
    pub fn rotation(mut self, rotation: Rotation) -> Self {
        self.rotation = rotation;
        self
    }

    /// Keep at most `n` rolling log files; `0` disables the limit (the default).
    ///
    /// Only takes effect when [`Self::file`] is set.
    pub fn max_log_files(mut self, n: usize) -> Self {
        self.max_log_files = n;
        self
    }

    /// Start the logger.
    ///
    /// This installs the global tracing subscriber and spawns the non-blocking writer
    /// threads. Call it only once for the entire program, and keep the returned
    /// [`LoggerGuard`] alive until exit so remaining logs are flushed.
    ///
    /// # Panics
    ///
    /// Panics if a global subscriber was already set, or if the log directory for
    /// [`Self::file`] cannot be initialized.
    pub fn start(self) -> LoggerGuard {
        let (layer, guard) = self.layers();
        tracing_subscriber::registry().with(layer).init();
        guard
    }

    /// Build the configured default layer without installing it.
    ///
    /// Returns the console layer (plus the rolling file layer when [`Self::file`] is
    /// set) with its filter and formatter already applied, together with a
    /// [`LoggerGuard`] that must be kept alive while logging: dropping it flushes and
    /// stops the non-blocking writer threads.
    ///
    /// The returned layer can be stacked with additional `tracing_subscriber` layers
    /// (custom filters, writers, formats or outputs). `tracing_subscriber` and
    /// `tracing_appender` are re-exported from this module for convenience.
    ///
    /// Note that the default layer already applies [`Self::level`]; additional filters
    /// can only narrow it further. Set `.level(Level::TRACE)` if an outer filter should
    /// control the level entirely.
    ///
    /// # Example
    ///
    /// ```rust
    /// use axum_cloud::{
    ///     logger::{
    ///         LoggerBuilder,
    ///         tracing_subscriber::{self, layer::SubscriberExt},
    ///     },
    ///     tracing::{self, Level},
    /// };
    ///
    /// let (default_layer, guard) = LoggerBuilder::new().level(Level::DEBUG).layers();
    /// let subscriber = tracing_subscriber::registry().with(default_layer);
    /// tracing::subscriber::set_global_default(subscriber).unwrap();
    /// tracing::info!("written by the default layer");
    /// drop(guard); // flush and stop the writer threads
    /// ```
    pub fn layers(self) -> (Box<dyn Layer<Registry> + Send + Sync>, LoggerGuard) {
        let (layers, guards) = self.build_layers();
        *GUARDS.lock().unwrap_or_else(|e| e.into_inner()) = guards;
        let layer: Box<dyn Layer<Registry> + Send + Sync> = Box::new(layers);
        (layer, LoggerGuard)
    }

    /// Build the configured layers and their non-blocking worker guards.
    fn build_layers(
        &self,
    ) -> (
        Vec<Box<dyn Layer<Registry> + Send + Sync>>,
        Vec<WorkerGuard>,
    ) {
        let mut guards = Vec::new();
        let mut layers: Vec<Box<dyn Layer<Registry> + Send + Sync>> = Vec::new();

        let (stdout, stdout_guard) = tracing_appender::non_blocking(io::stdout());
        let (stderr, stderr_guard) = tracing_appender::non_blocking(io::stderr());
        guards.push(stdout_guard);
        guards.push(stderr_guard);

        // WARN/ERROR to stderr, TRACE/DEBUG/INFO to stdout.
        let console_writer = stdout
            .with_min_level(Level::INFO)
            .and(stderr.with_max_level(Level::WARN));

        let file_writer: Option<NonBlocking> = self.file.as_ref().map(|(dir, prefix)| {
            let appender = RollingFileAppender::builder()
                .rotation(self.rotation.clone())
                .filename_prefix(prefix)
                .max_log_files(self.max_log_files)
                .build(dir)
                .expect("failed to initialize rolling file appender");
            let (writer, guard) = tracing_appender::non_blocking(appender);
            guards.push(guard);
            writer
        });

        let level_filter = LevelFilter::from_level(self.level);

        if self.json {
            let console_layer = tracing_subscriber::fmt::layer()
                .json()
                .with_writer(console_writer)
                .with_file(self.filename)
                .with_line_number(self.line_number)
                .with_filter(level_filter);
            layers.push(Box::new(console_layer));

            if let Some(writer) = file_writer {
                let file_layer = tracing_subscriber::fmt::layer()
                    .json()
                    .with_writer(writer)
                    .with_file(self.filename)
                    .with_line_number(self.line_number)
                    .with_filter(level_filter);
                layers.push(Box::new(file_layer));
            }
        } else {
            let console_format = ConsoleFormat {
                filename: self.filename,
                line_number: self.line_number,
                ansi: self.ansi,
            };

            let console_layer = tracing_subscriber::fmt::layer()
                .with_writer(console_writer)
                .event_format(console_format)
                .fmt_fields(SpanFields)
                .with_filter(level_filter);
            layers.push(Box::new(console_layer));

            let file_format = ConsoleFormat {
                ansi: false,
                ..console_format
            };
            if let Some(writer) = file_writer {
                let file_layer = tracing_subscriber::fmt::layer()
                    .with_writer(writer)
                    .event_format(file_format)
                    .fmt_fields(SpanFields)
                    .with_filter(level_filter);
                layers.push(Box::new(file_layer));
            }
        }

        (layers, guards)
    }
}

/// Colored (or plain, for files) console event formatter.
#[derive(Clone, Copy)]
struct ConsoleFormat {
    filename: bool,
    line_number: bool,
    ansi: bool,
}

impl ConsoleFormat {
    fn paint(&self, text: &str, code: u8) -> String {
        if self.ansi {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn paint_level(&self, level: &Level) -> String {
        let color = match *level {
            Level::TRACE | Level::DEBUG => 35,
            Level::INFO => 32,
            Level::WARN => 33,
            Level::ERROR => 31,
        };
        let text = format!("{: >5}", level.as_str());
        if self.ansi {
            format!("\x1b[1;{color}m{text}\x1b[0m")
        } else {
            text
        }
    }
}

impl<S, N> FormatEvent<S, N> for ConsoleFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let meta = event.metadata();

        let visitor = EventVisitor::record(event);

        let time = Local::now().format("%F %T%.6f").to_string();
        let mut out = String::new();
        out.push_str(&self.paint(&time, 90));
        out.push(' ');
        out.push_str(&self.paint_level(meta.level()));
        out.push(' ');
        out.push_str(&self.paint(meta.target(), 90));

        // Like the reference implementation, the location is shown only when both
        // file name and line number are enabled.
        if self.filename
            && self.line_number
            && let (Some(file), Some(line)) = (meta.file(), meta.line())
        {
            out.push_str(&self.paint(&format!("({file}:{line})"), 90));
        }

        out.push_str(&self.paint(":", 90));
        out.push(' ');
        out.push_str(&visitor.message);

        for (k, v) in &visitor.fields {
            if !k.starts_with("log.") {
                out.push_str(&self.paint(&format!(" field.{k}={v}"), 90));
            }
        }

        if let Some(span) = ctx.lookup_current() {
            let ext = span.extensions();
            if let Some(fields) = ext.get::<FormattedFields<N>>()
                && !fields.is_empty()
            {
                out.push_str(&self.paint(&fields.fields, 90));
            }
        }

        writeln!(writer, "{out}")
    }
}

#[derive(Default)]
struct EventVisitor {
    message: String,
    fields: Vec<(String, String)>,
}

impl EventVisitor {
    /// Render an event's message and fields, escaping control characters.
    fn record(event: &Event<'_>) -> Self {
        let mut visitor = Self::default();
        {
            let mut fields = FieldsVisitor {
                on_field: |name: &str, rendered: String| {
                    let rendered = escape_control(&rendered).into_owned();
                    if name == "message" {
                        visitor.message = rendered;
                    } else {
                        visitor.fields.push((name.to_owned(), rendered));
                    }
                },
            };
            event.record(&mut fields);
        }
        visitor
    }
}

/// Shared `Visit` implementation rendering every field to a string.
///
/// String fields are debug-quoted, except a `message` recorded via `record_str` which
/// is kept verbatim; debug fields use `{:?}` and error fields use `Display`.
struct FieldsVisitor<F> {
    on_field: F,
}

impl<F> tracing::field::Visit for FieldsVisitor<F>
where
    F: FnMut(&str, String),
{
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        let rendered = if field.name() == "message" {
            value.to_owned()
        } else {
            format!("{value:?}")
        };
        (self.on_field)(field.name(), rendered);
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        (self.on_field)(field.name(), format!("{value:?}"));
    }

    fn record_error(
        &mut self,
        field: &tracing::field::Field,
        value: &(dyn std::error::Error + 'static),
    ) {
        (self.on_field)(field.name(), format!("{value}"));
    }
}

/// Field formatter storing span fields as ` span.k=v` (escaped) in `FormattedFields`.
#[derive(Clone, Copy, Debug, Default)]
struct SpanFields;

impl<'a> FormatFields<'a> for SpanFields {
    fn format_fields<R: RecordFields>(&self, mut writer: Writer<'a>, fields: R) -> fmt::Result {
        let mut out = String::new();
        {
            let mut visitor = FieldsVisitor {
                on_field: |name: &str, rendered: String| {
                    let hidden = name == "name"
                        || name.starts_with("log.")
                        || name.starts_with("otel.")
                        || (name.starts_with("http.")
                            && name != "http.method"
                            && name != "http.target");
                    if !hidden {
                        out.push_str(&format!(" span.{name}={}", escape_control(&rendered)));
                    }
                },
            };
            fields.record(&mut visitor);
        }
        writer.write_str(&out)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};

    use tracing_subscriber::fmt::format::FmtSpan;

    use super::*;

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<StdMutex<Vec<u8>>>);

    struct SharedWriter(Arc<StdMutex<Vec<u8>>>);

    impl io::Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl SharedBuf {
        fn make_writer(&self) -> impl Fn() -> SharedWriter + 'static {
            let buf = self.0.clone();
            move || SharedWriter(buf.clone())
        }

        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    fn console_subscriber(
        buf: &SharedBuf,
        format: ConsoleFormat,
    ) -> impl Subscriber + Send + Sync + 'static {
        tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_writer(buf.make_writer())
                .event_format(format)
                .fmt_fields(SpanFields),
        )
    }

    #[test]
    fn console_formatter_renders_fields_and_filters_span_internals() {
        let buf = SharedBuf::default();
        let subscriber = console_subscriber(
            &buf,
            ConsoleFormat {
                filename: true,
                line_number: true,
                ansi: false,
            },
        );

        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!(
                "s",
                http.method = "GET",
                http.target = "/",
                http.status_code = 200,
                otel.trace_id = "id",
                custom = "v"
            );
            let _entered = span.enter();
            tracing::info!(visible = 1, "hello");
        });

        let text = buf.text();
        assert!(text.contains("INFO"));
        assert!(text.contains("logger.rs:"));
        assert!(text.contains("hello"));
        assert!(text.contains("field.visible=1"));
        assert!(text.contains("span.http.method=\"GET\""));
        assert!(text.contains("span.http.target=\"/\""));
        assert!(text.contains("span.custom=\"v\""));
        assert!(!text.contains("http.status_code"));
        assert!(!text.contains("otel.trace_id"));
        assert!(!text.contains("span.name="));
    }

    #[test]
    fn console_formatter_escapes_control_characters() {
        let buf = SharedBuf::default();
        let subscriber = console_subscriber(
            &buf,
            ConsoleFormat {
                filename: false,
                line_number: false,
                ansi: false,
            },
        );

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(user = "x\n\u{1b}\u{9b}y", "ok\nforged: entry\u{1b}[31mred");
        });

        let text = buf.text();
        // Only the formatter's trailing newline remains.
        assert_eq!(text.matches('\n').count(), 1);
        assert!(!text.contains('\r'));
        assert!(!text.contains("\u{1b}[31m"));
        assert!(!text.contains('\u{9b}'), "raw C1 leaked: {text}");
        assert!(text.contains("ok\\nforged: entry\\u{1b}[31mred"));
        assert!(text.contains("field.user="), "{text}");
    }

    #[test]
    fn console_formatter_colors_when_ansi_is_enabled() {
        let buf = SharedBuf::default();
        let subscriber = console_subscriber(
            &buf,
            ConsoleFormat {
                filename: false,
                line_number: false,
                ansi: true,
            },
        );

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("colored");
        });

        let text = buf.text();
        assert!(text.contains("\x1b[1;32m INFO\x1b[0m"), "{text}");
        assert!(text.contains("\x1b[90m"), "{text}");
    }

    #[test]
    fn console_formatter_omits_location_unless_both_enabled() {
        let buf = SharedBuf::default();
        let subscriber = console_subscriber(
            &buf,
            ConsoleFormat {
                filename: true,
                line_number: false,
                ansi: false,
            },
        );

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("no location");
        });

        assert!(!buf.text().contains("logger.rs:"));
    }

    #[test]
    fn json_layer_emits_one_json_line_per_event() {
        let buf = SharedBuf::default();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_writer(buf.make_writer())
                .with_span_events(FmtSpan::NONE),
        );

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(visible = 1, "hello");
        });

        let text = buf.text();
        assert_eq!(text.matches('\n').count(), 1);
        assert!(text.starts_with('{'), "{text}");
        assert!(text.contains("\"level\":\"INFO\""), "{text}");
        assert!(text.contains("\"message\":\"hello\""), "{text}");
        assert!(text.contains("\"visible\":1"), "{text}");
    }

    #[test]
    fn logger_builder_defaults_and_setters() {
        let b = LoggerBuilder::new();
        assert!(!b.json);
        assert_eq!(b.level, Level::INFO);
        assert!(!b.filename);
        assert!(!b.line_number);
        assert!(b.ansi);
        assert!(b.file.is_none());
        assert_eq!(b.max_log_files, 0);

        let b = LoggerBuilder::new()
            .json()
            .level(Level::DEBUG)
            .filename()
            .line_number()
            .ansi(false)
            .file("logs", "app.log")
            .rotation(Rotation::HOURLY)
            .max_log_files(3);
        assert!(b.json);
        assert_eq!(b.level, Level::DEBUG);
        assert!(b.filename);
        assert!(b.line_number);
        assert!(!b.ansi);
        assert_eq!(
            b.file,
            Some((PathBuf::from("logs"), String::from("app.log")))
        );
        assert_eq!(b.rotation, Rotation::HOURLY);
        assert_eq!(b.max_log_files, 3);
    }

    #[test]
    fn escape_control_keeps_printable_text() {
        assert_eq!(escape_control("plain 文本"), "plain 文本");
        assert_eq!(escape_control("emoji 🦀"), "emoji 🦀");
        assert_eq!(escape_control("a\tb"), "a\\tb");
        assert_eq!(escape_control("a\u{7f}b"), "a\\u{7f}b");
        // U+00A0 is printable, not a control character.
        assert_eq!(escape_control("\u{a0}"), "\u{a0}");
    }

    #[test]
    fn escape_control_escapes_c1_controls() {
        assert_eq!(escape_control("\u{9b}"), "\\u{9b}");
        assert_eq!(escape_control("a\u{9b}[31mb"), "a\\u{9b}[31mb");
        assert_eq!(escape_control("\u{80}"), "\\u{80}");
        assert_eq!(escape_control("\u{9f}"), "\\u{9f}");
    }

    #[test]
    fn escape_control_escapes_every_control_character() {
        for c in (0..=0x10FFFF).filter_map(char::from_u32) {
            if !c.is_control() {
                continue;
            }
            let s = c.to_string();
            let escaped = escape_control(&s);
            assert!(
                !escaped.chars().any(char::is_control),
                "U+{:04X} was not escaped",
                c as u32
            );
        }
    }

    #[test]
    fn fatal_macros_pass_through_ok_values() {
        assert_eq!(crate::unwrap_fatal!(Ok::<_, io::Error>(3)), 3);
        assert_eq!(crate::expect_fatal!(Ok::<_, io::Error>(4), "message"), 4);
    }

    #[test]
    fn default_layers_can_be_combined_with_custom_layers() {
        let buf = SharedBuf::default();
        let (layers, guards) = LoggerBuilder::new().level(Level::INFO).build_layers();
        let custom = tracing_subscriber::fmt::layer()
            .with_writer(buf.make_writer())
            .with_ansi(false);

        let subscriber = tracing_subscriber::registry().with(layers).with(custom);
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(from = "test", "layered output");
        });
        drop(guards);

        let text = buf.text();
        assert!(text.contains("layered output"), "{text}");
        assert!(text.contains("from=\"test\""), "{text}");
    }

    #[test]
    fn start_writes_rolling_file_and_guard_flushes() {
        let dir =
            std::env::temp_dir().join(format!("axum-cloud-logger-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let guard = LoggerBuilder::new()
            .level(Level::INFO)
            .file(&dir, "app.log")
            .start();
        tracing::info!("written to file");

        drop(guard);

        let mut contents = String::new();
        for entry in std::fs::read_dir(&dir).expect("log dir") {
            let path = entry.expect("entry").path();
            contents.push_str(&std::fs::read_to_string(&path).expect("read log"));
        }
        assert!(contents.contains("written to file"), "{contents}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
