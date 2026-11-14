//! `connect --record`: write every command exchanged with the server to a recording file
//! that `teas_client::Recording` reads (see `crates/teas-client/tests/recordings`).
//!
//! tsproto logs each command, after reassembly and in order, as a `Command` debug event
//! inside a `packet` span whose `dir` field says IN or OUT. This layer picks those up, so
//! nothing in the connection code needs to know about recording. The handshake (key
//! exchange, `clientinit`) is left out. A reconnect shows up as a second `initserver`.

use std::fmt;
use std::fs::File;
use std::io::{LineWriter, Write};
use std::path::Path;
use std::sync::Mutex;

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;

pub struct Recorder {
	out: Mutex<LineWriter<File>>,
}

/// The handshake: key exchange and `clientinit`. Not needed for replay, and it carries our
/// public key and client details.
const HANDSHAKE: &[&str] =
	&["initivexpand", "initivexpand2", "clientinitiv", "clientek", "clientinit"];

impl Recorder {
	pub fn create(path: &Path) -> std::io::Result<Self> {
		let mut out = LineWriter::new(File::create(path)?);
		writeln!(out, "# Teas recording, written by `teas-cli connect --record`.")?;
		writeln!(out, "# `<` received from the server, `>` sent by us, `L` low-priority packet.")?;
		writeln!(out, "# Passwords are redacted.")?;
		Ok(Self { out: Mutex::new(out) })
	}
}

/// Direction of the `packet` span a command was logged in.
struct Incoming(bool);

#[derive(Default)]
struct Fields {
	message: String,
	content: Option<String>,
	dir: Option<String>,
}

impl Visit for Fields {
	fn record_str(&mut self, field: &Field, value: &str) {
		match field.name() {
			"content" => self.content = Some(value.to_owned()),
			"message" => self.message = value.to_owned(),
			_ => {}
		}
	}

	fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
		match field.name() {
			"message" => self.message = format!("{value:?}"),
			"dir" => self.dir = Some(format!("{value:?}")),
			"content" => self.content = Some(format!("{value:?}")),
			_ => {}
		}
	}
}

impl<S> Layer<S> for Recorder
where
	S: Subscriber + for<'a> LookupSpan<'a>,
{
	fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
		if attrs.metadata().name() != "packet" {
			return;
		}
		let mut fields = Fields::default();
		attrs.record(&mut fields);
		// `dir` is "IN" or "OUT", possibly wrapped in terminal colour codes.
		if let (Some(dir), Some(span)) = (fields.dir, ctx.span(id)) {
			span.extensions_mut().insert(Incoming(dir.contains("IN")));
		}
	}

	fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
		let mut fields = Fields::default();
		event.record(&mut fields);
		if fields.message != "Command" && fields.message != "CommandLow" {
			return;
		}
		let (Some(content), Some(span)) = (fields.content, ctx.event_span(event)) else { return };
		let Some(incoming) = span.extensions().get::<Incoming>().map(|i| i.0) else { return };
		let line = teas_client::redact_command(content.trim_end());
		let name = line.split(' ').next().unwrap_or_default();
		if HANDSHAKE.contains(&name) {
			return;
		}
		let low = fields.message == "CommandLow";
		let _ = writeln!(
			self.out.lock().unwrap(),
			"{}",
			teas_client::RecordedLine::format(incoming, low, &line)
		);
	}
}
