//! What pawcord's window shows: the log, with the lines of user plugins marked as theirs, and a few lines about
//! each start of Phoenix.

use std::fmt::{self, Debug};
use std::io::IsTerminal;

use pawcord_plugin_api::native::{NativeReport, NativeStatus, Source};
use pawcord_scripting::{LOG_TARGET, plain};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::fmt::format::{Format, Writer};
use tracing_subscriber::fmt::time::{FormatTime, SystemTime};
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::registry::LookupSpan;
use windows::Win32::System::Console::{
    CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle,
    STD_OUTPUT_HANDLE, SetConsoleMode,
};
use windows::Win32::System::SystemInformation::GetLocalTime;

const DIM: &str = "2";
const RED: &str = "31";
const GREEN: &str = "32";
const YELLOW: &str = "33";
const BLUE: &str = "34";
const CYAN: &str = "36";

/// Text in a colour, or as it is.
struct Paint<T>(bool, &'static str, T);

impl<T: fmt::Display> fmt::Display for Paint<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(on, code, text) = self;
        if *on {
            write!(f, "\x1b[{code}m{text}\x1b[0m")
        } else {
            write!(f, "{text}")
        }
    }
}

/// Whether to use colours: only in a terminal that has them, and not if the user has set `NO_COLOR`.
pub fn colours() -> bool {
    if std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
        || !std::io::stdout().is_terminal()
    {
        return false;
    }
    let mut mode = CONSOLE_MODE::default();
    // SAFETY: the handle belongs to the process and is not closed here, and `mode` outlives the calls.
    unsafe {
        let Ok(output) = GetStdHandle(STD_OUTPUT_HANDLE) else {
            return false;
        };
        // An error is for a terminal that isn't Windows' own, such as Git Bash's, which always has colours.
        // Windows' own has to be asked, or it shows the codes.
        GetConsoleMode(output, &mut mode).is_err()
            || SetConsoleMode(output, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING).is_ok()
    }
}

/// A line that a script wrote.
#[derive(Default)]
struct Said {
    plugin: String,
    text: String,
}

impl Said {
    fn of(event: &Event<'_>) -> Option<Self> {
        (event.metadata().target() == LOG_TARGET).then(|| {
            let mut said = Self::default();
            event.record(&mut said);
            said
        })
    }
}

impl Visit for Said {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "plugin" {
            self.plugin = value.to_owned();
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "message" {
            self.text = format!("{value:?}");
        }
    }
}

/// The log as the window has it.
pub struct WindowLines;

impl<S, N> FormatEvent<S, N> for WindowLines
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        context: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let colours = writer.has_ansi_escapes();
        // SAFETY: it only returns a value.
        let now = unsafe { GetLocalTime() };
        let time = format!("{:02}:{:02}:{:02}", now.wHour, now.wMinute, now.wSecond);
        let level = *event.metadata().level();
        let code = match level {
            Level::ERROR => RED,
            Level::WARN => YELLOW,
            Level::INFO => GREEN,
            Level::DEBUG => BLUE,
            Level::TRACE => DIM,
        };
        let level = Paint(colours, code, format!("{level:>5}"));
        write!(writer, "{} {level} ", Paint(colours, DIM, time))?;
        match Said::of(event) {
            Some(Said { plugin, text }) => {
                let tag = Paint(colours, CYAN, format!("[plugin:{plugin}]"));
                let text = if colours { text } else { plain(&text) };
                write!(writer, "{tag} {text}")?;
            }
            None => context.format_fields(writer.by_ref(), event)?,
        }
        writeln!(writer)
    }
}

/// The log as the file has it, without the colours of scripts.
pub struct FileLines(Format);

impl Default for FileLines {
    fn default() -> Self {
        Self(Format::default().with_target(false).with_ansi(false))
    }
}

impl<S, N> FormatEvent<S, N> for FileLines
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        context: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let Some(Said { plugin, text }) = Said::of(event) else {
            return self.0.format_event(context, writer, event);
        };
        SystemTime.format_time(&mut writer)?;
        let level = event.metadata().level();
        writeln!(writer, " {level:>5} {} plugin={plugin:?}", plain(&text))
    }
}

/// The names of the plugins, by how they are.
#[derive(Debug, Default)]
pub struct Active {
    pub built_in: Vec<String>,
    pub user: Vec<String>,
    /// Those that are on and don't run.
    pub failed: Vec<String>,
}

/// Logs one start of Phoenix. Where each function is only matters for debugging.
pub fn log_start(report: &NativeReport, active: &Active) {
    tracing::info!(
        pid = report.process,
        build = %report.build,
        "pawcord v{} is in {}",
        env!("CARGO_PKG_VERSION"),
        report.program,
    );

    tracing::debug!("{} is at {:#x}", report.program, report.base);
    let width = report.targets.iter().map(|t| t.name.len()).max();
    let width = width.unwrap_or_default();
    for target in &report.targets {
        let at = target
            .rva
            .map_or_else(|| "-".to_owned(), |at| format!("+{at:#010x}"));
        let size = target
            .size
            .map_or_else(|| "import".to_owned(), |size| format!("{size:#x}"));
        let status = status(target.status);
        tracing::debug!("{:<width$}  {at:<11}  {size:<6}  {status}", target.name);
    }

    let counts: Vec<_> = [
        NativeStatus::Hooked,
        NativeStatus::Resolved,
        NativeStatus::Fallback,
        NativeStatus::Disabled,
        NativeStatus::Missing,
    ]
    .into_iter()
    .filter_map(|kind| {
        let count = report.targets.iter().filter(|t| t.status == kind).count();
        (count > 0).then(|| format!("{count} {}", status(kind)))
    })
    .collect();
    if !counts.is_empty() {
        let source = match report.source {
            Some(Source::Cache) => "from cache, ",
            Some(Source::Scan) => "from scan, ",
            None => "",
        };
        tracing::info!(
            "native functions: {} ({source}{} ms)",
            counts.join(", "),
            report.took_ms
        );
    }
    for (feature, why) in &report.off {
        tracing::warn!("native feature off: {feature} ({why})");
    }
    if let Some(note) = &report.note {
        tracing::warn!("{note}");
    }

    let names = |names: &[String]| match names {
        [] => String::new(),
        names => format!(" ({})", names.join(", ")),
    };
    let plural = if active.user.len() == 1 { "" } else { "s" };
    tracing::info!(
        "plugins: {} built-in{}, {} user plugin{plural}{}",
        active.built_in.len(),
        names(&active.built_in),
        active.user.len(),
        names(&active.user),
    );
    if !active.failed.is_empty() {
        tracing::warn!("plugins not running: {}", active.failed.join(", "));
    }
}

fn status(status: NativeStatus) -> &'static str {
    match status {
        NativeStatus::Hooked => "hooked",
        NativeStatus::Resolved => "resolved",
        NativeStatus::Fallback => "fallback",
        NativeStatus::Disabled => "disabled",
        NativeStatus::Missing => "missing",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use pawcord_plugin_api::native::NativeTarget;
    use tracing_subscriber::filter::LevelFilter;
    use tracing_subscriber::layer::{Layer, SubscriberExt};

    use super::*;

    fn report() -> NativeReport {
        let target = |name: &str, rva, size, status| NativeTarget {
            name: name.into(),
            rva,
            size,
            status,
        };
        NativeReport {
            process: 14820,
            program: "Discord.exe".into(),
            base: 0x7ff6_a120_0000,
            build: "2a45".into(),
            took_ms: 160,
            source: Some(Source::Cache),
            targets: vec![
                target(
                    "ws2_32!connect",
                    Some(0xd3f_1000),
                    None,
                    NativeStatus::Hooked,
                ),
                target(
                    "sidebar_logout_row",
                    Some(0x20_95c9),
                    Some(0x128),
                    NativeStatus::Hooked,
                ),
                target(
                    "ui_button_node",
                    Some(0xaed_2b60),
                    Some(0x5903),
                    NativeStatus::Resolved,
                ),
                target("optional", None, Some(0x10), NativeStatus::Fallback),
                target("gone", None, Some(0x187), NativeStatus::Missing),
            ],
            off: vec![("red messages".into(), "gone is not in this Phoenix".into())],
            note: None,
        }
    }

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Sink {
        fn write(&mut self, part: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(part);
            Ok(part.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Sink {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    fn layer<S>(sink: &Sink, colours: bool) -> impl Layer<S> + use<S>
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        let sink = sink.clone();
        tracing_subscriber::fmt::layer()
            .with_ansi(colours)
            .event_format(WindowLines)
            .with_writer(move || sink.clone())
    }

    #[test]
    fn a_start_is_logged() {
        let active = Active {
            built_in: vec!["NoTrack".into(), "SilentTyping".into()],
            user: vec!["clear-urls".into()],
            failed: vec!["raw".into()],
        };
        let logged = |report: &NativeReport, level: LevelFilter| {
            let sink = Sink::default();
            let subscriber =
                tracing_subscriber::registry().with(layer(&sink, false).with_filter(level));
            tracing::subscriber::with_default(subscriber, || log_start(report, &active));
            // Without the times.
            let text = sink.text();
            text.lines().map(|line| line[9..].to_owned()).collect()
        };
        let head = format!(
            " INFO pawcord v{} is in Discord.exe pid=14820 build=2a45",
            env!("CARGO_PKG_VERSION")
        );
        let rest = [
            " INFO native functions: 2 hooked, 1 resolved, 1 fallback, 1 missing (from cache, 160 ms)",
            " WARN native feature off: red messages (gone is not in this Phoenix)",
            " INFO plugins: 2 built-in (NoTrack, SilentTyping), 1 user plugin (clear-urls)",
            " WARN plugins not running: raw",
        ];
        let addresses = [
            "DEBUG Discord.exe is at 0x7ff6a1200000",
            "DEBUG ws2_32!connect      +0x0d3f1000  import  hooked",
            "DEBUG sidebar_logout_row  +0x002095c9  0x128   hooked",
            "DEBUG ui_button_node      +0x0aed2b60  0x5903  resolved",
            "DEBUG optional            -            0x10    fallback",
            "DEBUG gone                -            0x187   missing",
        ];
        let info: Vec<String> = logged(&report(), LevelFilter::INFO);
        assert_eq!(info, [&[head.as_str()], &rest[..]].concat());
        let debug = logged(&report(), LevelFilter::DEBUG);
        assert_eq!(
            debug,
            [&[head.as_str()], &addresses[..], &rest[..]].concat()
        );
        let scan = NativeReport {
            source: Some(Source::Scan),
            ..report()
        };
        assert!(logged(&scan, LevelFilter::INFO)[1].ends_with("(from scan, 160 ms)"));
    }

    #[test]
    fn lines_of_plugins_are_marked() {
        let (window, pipe, file) = (Sink::default(), Sink::default(), Sink::default());
        let to_file = file.clone();
        let subscriber = tracing_subscriber::registry()
            .with(layer(&window, true))
            .with(layer(&pipe, false))
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .event_format(FileLines::default())
                    .with_writer(move || to_file.clone()),
            );
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(target: LOG_TARGET, plugin = "a", "{}", "\x1b[31mred\x1b[0m {\"x\":1}");
            tracing::info!(plugin = "a", "user plugin runs");
        });
        let window = window.text();
        assert!(
            window.contains("\x1b[36m[plugin:a]\x1b[0m \x1b[31mred\x1b[0m {\"x\":1}\n"),
            "{window:?}"
        );
        let lines = |text: String| text.lines().map(str::to_owned).collect::<Vec<_>>();
        let pipe = lines(pipe.text());
        // After the time.
        assert_eq!(&pipe[0][8..], "  WARN [plugin:a] red {\"x\":1}");
        assert_eq!(&pipe[1][8..], "  INFO user plugin runs plugin=\"a\"");
        let file = lines(file.text());
        assert!(
            file[0].ends_with("Z  WARN red {\"x\":1} plugin=\"a\""),
            "{file:?}"
        );
        assert!(
            file[1].ends_with("Z  INFO user plugin runs plugin=\"a\""),
            "{file:?}"
        );
    }
}
