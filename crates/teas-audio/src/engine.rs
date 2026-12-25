use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self as std_mpsc, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{BufferSize, StreamConfig};
use tokio::sync::mpsc;
use tsproto_packets::packets::{InAudioBuf, OutPacket};

use crate::devices::{find_input, find_output};
use crate::resample::{Resampler, stereo_to};
use crate::watch::InputWatch;
use crate::{AudioSession, CaptureProcessor, Error, Mixer, Result, SAMPLE_RATE, TalkerId};

/// Which devices to open.
#[derive(Clone, Debug, Default)]
pub struct EngineConfig {
	/// `None` means the system default.
	pub input_device: Option<String>,
	pub output_device: Option<String>,
	/// Open the microphone. Off for listen-only sessions and before permission is granted.
	pub capture: bool,
}

enum Control {
	Shutdown,
	/// A stream died because its device changed rate or went away: open them again.
	Reopen,
}

/// How long to let the system finish switching a device before opening it again.
const SETTLE: Duration = Duration::from_millis(400);
/// Tries to open again after a change, a second apart.
const REOPEN_TRIES: u32 = 5;
/// Look after the open streams between control messages. On macOS an input stream can stop
/// or go silent without any error (after sleep, for example), and it stays on its device
/// when the system default changes or the chosen device comes back. Not on iOS, where the
/// audio session and CallKit decide when streams run.
const WATCH: bool = cfg!(target_os = "macos");
/// How often to look.
const WATCH_INTERVAL: Duration = Duration::from_secs(2);

/// An open stream and the device it runs on.
struct Opened {
	/// Held to keep the stream running.
	_stream: cpal::Stream,
	device: Option<cpal::DeviceId>,
}

/// What the capture callback has seen, for [`InputWatch`].
#[derive(Default)]
struct InputActivity {
	/// Callbacks so far.
	blocks: AtomicU64,
	/// Callbacks with anything but digital silence.
	sounding: AtomicU64,
}

/// Runs the device streams.
///
/// `cpal` streams are not `Send` on every platform, so they live on a dedicated thread for
/// their whole life. Everything else talks to the shared [`Mixer`] and
/// [`CaptureProcessor`].
pub struct AudioEngine {
	mixer: Arc<Mutex<Mixer>>,
	capture: Arc<Mutex<CaptureProcessor>>,
	control: std_mpsc::Sender<Control>,
	thread: Option<JoinHandle<()>>,
	/// Whether the microphone is open (capture was asked for and access was granted).
	microphone: bool,
}

impl AudioEngine {
	/// Open the devices. Encoded voice packets are sent to `packets`.
	pub fn start(
		config: EngineConfig,
		mut session: Box<dyn AudioSession>,
		packets: mpsc::Sender<OutPacket>,
	) -> Result<Self> {
		let mixer = Arc::new(Mutex::new(Mixer::new()));
		let capture = Arc::new(Mutex::new(CaptureProcessor::new()?));
		let (control, control_rx) = std_mpsc::channel();
		let control_tx = control.clone();
		let (ready_tx, ready_rx) = std_mpsc::channel();

		let thread = {
			let mixer = mixer.clone();
			let capture = capture.clone();
			std::thread::Builder::new()
				.name("teas-audio".into())
				.spawn(move || {
					let reopen = control_tx.clone();
					let activity = Arc::new(InputActivity::default());
					let open_mic = || {
						open_input(
							&config,
							capture.clone(),
							packets.clone(),
							activity.clone(),
							reopen.clone(),
						)
					};
					let open = |microphone: bool| {
						let output = open_output(&config, mixer.clone(), reopen.clone())?;
						let input = if microphone { Some(open_mic()?) } else { None };
						Ok::<_, Error>((output, input))
					};
					let first = session.activate().and_then(|()| {
						let microphone = config.capture && session.request_microphone();
						open(microphone)
					});
					let (mut output, mut input) = match first {
						Ok((output, input)) => {
							let _ = ready_tx.send(Ok(input.is_some()));
							(Some(output), input)
						}
						Err(e) => {
							let _ = ready_tx.send(Err(e));
							session.deactivate();
							return;
						}
					};
					let microphone = input.is_some();
					let mut watch = InputWatch::default();
					// Park until told to stop (or the engine is dropped); the streams run on
					// their own callbacks meanwhile. A device that changes its rate (a
					// Bluetooth headset leaving headset mode) or goes away ends its stream;
					// then the streams are opened again at the new format.
					loop {
						let message = if WATCH {
							control_rx.recv_timeout(WATCH_INTERVAL)
						} else {
							control_rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
						};
						match message {
							Ok(Control::Reopen) => {}
							Err(RecvTimeoutError::Timeout) => {
								let trouble = if microphone {
									watch.tick(
										activity.blocks.load(Ordering::Relaxed),
										activity.sounding.load(Ordering::Relaxed),
									)
								} else {
									None
								};
								let output_moved = config.output_device.is_some()
									&& output.as_ref().is_some_and(|o| {
										moved(o, find_output(config.output_device.as_deref()))
									});
								let input_moved = input.as_ref().is_some_and(|i| {
									moved(i, find_input(config.input_device.as_deref()))
								});
								if output_moved || (output.is_none() && trouble.is_some()) {
									// Everything again, below.
									tracing::info!(output_moved, "opening the audio devices again");
								} else if input_moved || trouble.is_some() {
									tracing::info!(
										input_moved,
										?trouble,
										"opening the microphone again"
									);
									// Close first: some devices cannot be opened twice.
									drop(input.take());
									match open_mic() {
										Ok(i) => input = Some(i),
										// The watch sees no callbacks and asks again.
										Err(error) => {
											tracing::warn!(%error, "cannot open the microphone again");
										}
									}
									continue;
								} else {
									continue;
								}
							}
							Ok(Control::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
						}
						std::thread::sleep(SETTLE);
						// One reopen for a burst of changes; a shutdown still wins.
						let mut shutdown = false;
						while let Ok(c) = control_rx.try_recv() {
							shutdown |= matches!(c, Control::Shutdown);
						}
						drop((output.take(), input.take()));
						if shutdown {
							break;
						}
						for attempt in 1..=REOPEN_TRIES {
							match open(microphone) {
								Ok((o, i)) => {
									tracing::info!(attempt, "audio devices opened again");
									(output, input) = (Some(o), i);
									break;
								}
								Err(error) => {
									tracing::warn!(%error, attempt, "cannot open the audio devices again");
									std::thread::sleep(Duration::from_secs(1));
								}
							}
						}
					}
					drop((output, input));
					session.deactivate();
				})
				.map_err(|e| Error::Device(e.to_string()))?
		};

		let microphone = ready_rx.recv().map_err(|_| Error::EngineStopped)??;
		Ok(Self { mixer, capture, control, thread: Some(thread), microphone })
	}

	/// Queue a received voice packet for playback. Returns `true` if the talker just started.
	pub fn play(&self, id: TalkerId, packet: InAudioBuf) -> bool {
		self.mixer.lock().unwrap().push(id, packet)
	}

	/// Play a notification sound.
	pub fn play_cue(&self, cue: crate::Cue, gain: f32) {
		self.mixer.lock().unwrap().play_cue(cue, gain);
	}

	pub fn mixer(&self) -> MutexGuard<'_, Mixer> {
		self.mixer.lock().unwrap()
	}

	/// False when capture was asked for but the user has not allowed microphone access.
	pub fn has_microphone(&self) -> bool {
		self.microphone
	}

	pub fn capture(&self) -> MutexGuard<'_, CaptureProcessor> {
		self.capture.lock().unwrap()
	}

	/// Close and reopen the audio streams (for example, after iOS CallKit activates the
	/// audio session or switches the route to CarPlay).
	pub fn reopen(&self) {
		let _ = self.control.send(Control::Reopen);
	}
}

impl Drop for AudioEngine {
	fn drop(&mut self) {
		let _ = self.control.send(Control::Shutdown);
		if let Some(t) = self.thread.take() {
			let _ = t.join();
		}
	}
}

fn device_err(e: impl std::fmt::Display) -> Error {
	Error::Device(e.to_string())
}

/// Whether the settings now lead to another device than the one `opened` runs on. A device
/// that cannot be found or identified is no reason to leave the current one.
fn moved(opened: &Opened, wanted: Result<cpal::Device>) -> bool {
	let wanted = wanted.ok().and_then(|d| d.id().ok());
	wanted.is_some() && opened.device.is_some() && wanted != opened.device
}

/// The rate and channels a device runs at now. Opening it at another rate would make the
/// system switch the device for every app, which can time out (Bluetooth headsets).
fn current_format<E>(
	config: std::result::Result<cpal::SupportedStreamConfig, E>,
	fallback_channels: u16,
) -> (u32, u16) {
	match config {
		Ok(c) => (c.sample_rate(), c.channels().max(1)),
		Err(_) => (SAMPLE_RATE, fallback_channels),
	}
}

/// The error callback of a stream: a changed or vanished device asks for a reopen; the rest
/// is logged (dropouts only at debug level, they happen under load).
fn on_stream_error(
	what: &'static str,
	reopen: std_mpsc::Sender<Control>,
) -> impl FnMut(cpal::Error) + Send {
	move |error| match error.kind() {
		cpal::ErrorKind::StreamInvalidated | cpal::ErrorKind::DeviceNotAvailable => {
			tracing::info!(%error, what, "audio device changed, opening it again");
			let _ = reopen.send(Control::Reopen);
		}
		cpal::ErrorKind::Xrun => tracing::debug!(%error, what, "audio dropout"),
		_ => tracing::error!(%error, what, "audio error"),
	}
}

fn open_output(
	config: &EngineConfig,
	mixer: Arc<Mutex<Mixer>>,
	reopen: std_mpsc::Sender<Control>,
) -> Result<Opened> {
	let device = find_output(config.output_device.as_deref())?;
	let (rate, channels) = current_format(device.default_output_config(), 2);
	tracing::info!(device = ?crate::devices::device_name(&device), rate, channels, "opening output");
	let stream_config =
		StreamConfig { channels, sample_rate: rate, buffer_size: BufferSize::Default };
	let direct = rate == SAMPLE_RATE && channels == 2;
	// Mixed in 10 ms blocks at 48 kHz stereo, converted, and handed out as the device asks.
	let mut resampler = Resampler::new(SAMPLE_RATE, rate, 2);
	let mut block = vec![0.0f32; SAMPLE_RATE as usize / 100 * 2];
	let mut converted = Vec::new();
	let mut pending: VecDeque<f32> = VecDeque::new();
	let stream = device
		.build_output_stream(
			stream_config,
			move |buf: &mut [f32], _| {
				if direct {
					mixer.lock().unwrap().fill(buf);
					return;
				}
				while pending.len() < buf.len() {
					mixer.lock().unwrap().fill(&mut block);
					converted.clear();
					resampler.process(&block, &mut converted);
					let before = pending.len();
					let mut mapped = Vec::with_capacity(converted.len() / 2 * channels as usize);
					stereo_to(channels as usize, &converted, &mut mapped);
					pending.extend(mapped);
					if pending.len() == before {
						break;
					}
				}
				for s in buf.iter_mut() {
					*s = pending.pop_front().unwrap_or(0.0);
				}
			},
			on_stream_error("playback", reopen),
			Some(Duration::from_secs(5)),
		)
		.map_err(device_err)?;
	stream.play().map_err(device_err)?;
	Ok(Opened { _stream: stream, device: device.id().ok() })
}

fn open_input(
	config: &EngineConfig,
	capture: Arc<Mutex<CaptureProcessor>>,
	packets: mpsc::Sender<OutPacket>,
	activity: Arc<InputActivity>,
	reopen: std_mpsc::Sender<Control>,
) -> Result<Opened> {
	let device = find_input(config.input_device.as_deref())?;
	// The device's own rate and channels; mixed down to mono and converted to 48 kHz here.
	let (rate, channels) = current_format(device.default_input_config(), 1);
	tracing::info!(device = ?crate::devices::device_name(&device), rate, channels, "opening input");
	let stream_config =
		StreamConfig { channels, sample_rate: rate, buffer_size: BufferSize::Default };
	let mut mono = Vec::new();
	let mut resampler = Resampler::new(rate, SAMPLE_RATE, 1);
	let mut at_48k = Vec::new();
	let stream = device
		.build_input_stream(
			stream_config,
			move |buf: &[f32], _| {
				activity.blocks.fetch_add(1, Ordering::Relaxed);
				if buf.iter().any(|s| *s != 0.0) {
					activity.sounding.fetch_add(1, Ordering::Relaxed);
				}
				let samples: &[f32] = if channels == 1 {
					buf
				} else {
					mono.clear();
					mono.extend(
						buf.chunks(channels as usize)
							.map(|f| f.iter().sum::<f32>() / f.len() as f32),
					);
					&mono
				};
				let samples: &[f32] = if resampler.is_identity() {
					samples
				} else {
					at_48k.clear();
					resampler.process(samples, &mut at_48k);
					&at_48k
				};
				capture.lock().unwrap().push(samples, |packet| {
					// Dropping a packet beats blocking the audio thread.
					let _ = packets.try_send(packet);
				});
			},
			on_stream_error("capture", reopen),
			Some(Duration::from_secs(5)),
		)
		.map_err(device_err)?;
	stream.play().map_err(device_err)?;
	Ok(Opened { _stream: stream, device: device.id().ok() })
}
