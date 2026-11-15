use std::collections::VecDeque;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{BufferSize, StreamConfig};
use tokio::sync::mpsc;
use tsproto_packets::packets::{InAudioBuf, OutPacket};

use crate::devices::{find_input, find_output};
use crate::resample::{Resampler, stereo_to};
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
		let (ready_tx, ready_rx) = std_mpsc::channel();

		let thread = {
			let mixer = mixer.clone();
			let capture = capture.clone();
			std::thread::Builder::new()
				.name("teas-audio".into())
				.spawn(move || {
					let streams = (|| {
						session.activate()?;
						let output = open_output(&config, mixer)?;
						let input = if config.capture && session.request_microphone() {
							Some(open_input(&config, capture, packets)?)
						} else {
							None
						};
						Ok::<_, Error>((output, input))
					})();
					let streams = match streams {
						Ok(s) => {
							let _ = ready_tx.send(Ok(s.1.is_some()));
							s
						}
						Err(e) => {
							let _ = ready_tx.send(Err(e));
							session.deactivate();
							return;
						}
					};
					// Park until told to stop (or the engine is dropped); the streams run on
					// their own callbacks meanwhile.
					let (Ok(Control::Shutdown) | Err(_)) = control_rx.recv();
					drop(streams);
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

fn open_output(config: &EngineConfig, mixer: Arc<Mutex<Mixer>>) -> Result<cpal::Stream> {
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
			|error| tracing::error!(%error, "playback error"),
			Some(Duration::from_secs(5)),
		)
		.map_err(device_err)?;
	stream.play().map_err(device_err)?;
	Ok(stream)
}

fn open_input(
	config: &EngineConfig,
	capture: Arc<Mutex<CaptureProcessor>>,
	packets: mpsc::Sender<OutPacket>,
) -> Result<cpal::Stream> {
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
			|error| tracing::error!(%error, "capture error"),
			Some(Duration::from_secs(5)),
		)
		.map_err(device_err)?;
	stream.play().map_err(device_err)?;
	Ok(stream)
}
