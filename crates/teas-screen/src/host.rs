//! Sharing into a Screego room: a screen (see [`crate::capture`]) or a moving test pattern
//! for testing without one.
//!
//! One encoder serves every viewer: each gets its own WebRTC connection and the same H.264
//! pictures. New viewers and viewers who lost a picture (PLI, FIR) get a key frame.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rtc::media::Sample;
use rtc::rtp_transceiver::rtp_sender::{
	RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use tokio::sync::{mpsc, oneshot};
use webrtc::media_stream::MediaStreamTrack;
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalEvent};
use webrtc::peer_connection::{
	PeerConnection, RTCIceCandidateInit, RTCPeerConnectionState, RTCSessionDescription,
};
use webrtc::rtp_transceiver::RtpSender;

use crate::capture::{self, Capture, CaptureOptions};
use crate::encode::{self, EncoderThread};
use crate::peer::{self, PeerEvent, SessionHandler};
use crate::picture::YuvFrame;
use crate::signal::{
	Empty, Incoming, Mode, Outgoing, P2P, Received, RoomAddress, RoomUser, Signal,
};

/// What to share.
#[derive(Clone, Copy, Debug)]
pub enum Source {
	Screen(CaptureOptions),
	/// Moving colour bars, 640×360 at 15 pictures per second.
	TestPattern,
}

#[derive(Clone, Copy, Debug)]
pub struct HostOptions {
	/// How the room connects people, when we create it. TURN needs a Screego login on
	/// servers in `turn` auth mode; `Stun` works without one.
	pub mode: Mode,
	pub source: Source,
	/// Bits per second for the video.
	pub bitrate: u32,
}

impl Default for HostOptions {
	fn default() -> Self {
		Self {
			mode: Mode::Stun,
			source: Source::Screen(CaptureOptions::default()),
			bitrate: 2_500_000,
		}
	}
}

#[derive(Debug)]
pub enum HostEvent {
	Room(Vec<RoomUser>),
	/// Someone started watching (`peer` is their Screego user id).
	ViewerJoined {
		session: String,
		peer: String,
	},
	ViewerLeft {
		session: String,
	},
	/// Sharing stopped for good, with why. Not sent when the host was dropped.
	Closed(String),
}

/// A running share. Dropping it stops capturing, stops sharing and leaves the room.
pub struct Host {
	stop: Option<oneshot::Sender<()>>,
}

impl Drop for Host {
	fn drop(&mut self) {
		if let Some(stop) = self.stop.take() {
			let _ = stop.send(());
		}
	}
}

/// Keeps the source running; dropping it stops it.
enum Running {
	Screen(#[allow(dead_code)] Capture),
	Pattern(Arc<AtomicBool>),
}

impl Drop for Running {
	fn drop(&mut self) {
		if let Running::Pattern(stop) = self {
			stop.store(true, Ordering::Relaxed);
		}
	}
}

/// Create (or join) the room of `link` and share in it. Starting the source happens here,
/// so a screen that may not be recorded fails right away, with a message for the user.
pub fn share(
	runtime: &tokio::runtime::Handle,
	link: &str,
	username: &str,
	options: HostOptions,
	on_event: impl Fn(HostEvent) + Send + Sync + 'static,
) -> anyhow::Result<Host> {
	let address =
		RoomAddress::parse(link).ok_or_else(|| anyhow::anyhow!("not a Screego room link"))?;
	let (running, frames, fps) = match options.source {
		Source::Screen(capture) => {
			let (handle, frames) = capture::start(capture)?;
			(Running::Screen(handle), frames, capture.fps.max(1))
		}
		Source::TestPattern => {
			let stop = Arc::new(AtomicBool::new(false));
			let frames = pattern(stop.clone(), 15)?;
			(Running::Pattern(stop), frames, 15)
		}
	};
	let encoder = encode::spawn(frames, fps, options.bitrate)?;
	let (stop, stopped) = oneshot::channel();
	runtime.spawn(run(
		address,
		username.to_string(),
		options.mode,
		running,
		encoder,
		Arc::new(on_event),
		stopped,
	));
	Ok(Host { stop: Some(stop) })
}

/// Share a display or window (`None`: the main display) with the default options; see
/// [`share`].
pub fn share_screen(
	runtime: &tokio::runtime::Handle,
	link: &str,
	username: &str,
	target: Option<capture::Target>,
	on_event: impl Fn(HostEvent) + Send + Sync + 'static,
) -> anyhow::Result<Host> {
	let capture = CaptureOptions { target, ..CaptureOptions::default() };
	let options = HostOptions { source: Source::Screen(capture), ..HostOptions::default() };
	share(runtime, link, username, options, on_event)
}

/// Share a test pattern; see [`share`].
pub fn share_test_pattern(
	runtime: &tokio::runtime::Handle,
	link: &str,
	username: &str,
	mode: Mode,
	on_event: impl Fn(HostEvent) + Send + Sync + 'static,
) -> anyhow::Result<Host> {
	let options = HostOptions { mode, source: Source::TestPattern, ..HostOptions::default() };
	share(runtime, link, username, options, on_event)
}

struct Session {
	connection: Arc<dyn PeerConnection>,
	track: Arc<TrackLocalStaticSample>,
	sender: Arc<dyn RtpSender>,
	ssrc: u32,
	/// Known once the viewer answered.
	payload_type: Option<u8>,
	early: Vec<RTCIceCandidateInit>,
}

async fn run(
	address: RoomAddress,
	username: String,
	mode: Mode,
	_running: Running,
	mut encoder: EncoderThread,
	sink: Arc<dyn Fn(HostEvent) + Send + Sync>,
	mut stopped: oneshot::Receiver<()>,
) {
	let mut signal = match Signal::connect(&address).await {
		Ok(s) => s,
		Err(e) => {
			sink(HostEvent::Closed(format!("Could not reach the Screego server: {e}")));
			return;
		}
	};
	let create = Outgoing::Create {
		id: address.room.clone(),
		mode,
		close_on_owner_leave: false,
		username,
		join_if_exist: true,
	};
	if let Err(e) = async {
		signal.send(&create).await?;
		signal.send(&Outgoing::Share(Empty {})).await
	}
	.await
	{
		sink(HostEvent::Closed(format!("Could not share: {e}")));
		return;
	}
	let (events_tx, mut events) = mpsc::unbounded_channel();
	let mut sessions: HashMap<String, Session> = HashMap::new();
	let mut last_sample: Option<Instant> = None;
	let ended = loop {
		tokio::select! {
			_ = &mut stopped => break None,
			unit = encoder.units.recv() => {
				let Some(data) = unit else { break Some("The encoder stopped.".to_string()) };
				// RTP time follows the clock: a still screen sends pictures seldom.
				let now = Instant::now();
				let duration = last_sample
					.map_or(Duration::from_millis(66), |t| now - t)
					.max(Duration::from_millis(1));
				last_sample = Some(now);
				let sample = Sample { data, duration, ..Sample::new(now) };
				for s in sessions.values() {
					if let Some(pt) = s.payload_type {
						let _ = s.track.sample_writer(s.ssrc, pt).write_sample(&sample).await;
					}
				}
			}
			received = signal.recv() => match received {
				Received::Closed(reason) => {
					break Some(format!("The Screego server closed the connection: {reason}"));
				}
				Received::Message(message) => {
					let result = on_message(
						message,
						&mut signal,
						&mut sessions,
						&events_tx,
						&sink,
						&encoder.want_key,
					)
					.await;
					if let Err(e) = result {
						tracing::warn!(%e, "Screego message failed");
					}
				}
			},
			Some(event) = events.recv() => match event {
				PeerEvent::Candidate(sid, candidate) => {
					if let Ok(value) = serde_json::to_value(candidate) {
						let _ = signal.send(&Outgoing::HostIce(P2P { sid, value })).await;
					}
				}
				PeerEvent::State(sid, RTCPeerConnectionState::Failed) => {
					if let Some(s) = sessions.remove(&sid) {
						let _ = s.connection.close().await;
						sink(HostEvent::ViewerLeft { session: sid });
					}
				}
				PeerEvent::State(..) | PeerEvent::Track(..) => {}
			},
		}
	};
	let _ = signal.send(&Outgoing::StopShare(Empty {})).await;
	for (_, s) in sessions.drain() {
		let _ = s.connection.close().await;
	}
	signal.close().await;
	if let Some(reason) = ended {
		sink(HostEvent::Closed(reason));
	}
}

async fn on_message(
	message: Incoming,
	signal: &mut Signal,
	sessions: &mut HashMap<String, Session>,
	events: &mpsc::UnboundedSender<PeerEvent>,
	sink: &Arc<dyn Fn(HostEvent) + Send + Sync>,
	want_key: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
	match message {
		Incoming::Room(room) => sink(HostEvent::Room(room.users)),
		Incoming::HostSession(s) => {
			let handler =
				Arc::new(SessionHandler { session: s.id.clone(), events: events.clone() });
			let connection = peer::build(&s.ice_servers, handler, true).await?;
			let ssrc = ssrc_for(&s.id);
			let codec = peer::h264_codec("42e01f", 125).rtp_codec;
			let track = Arc::new(TrackLocalStaticSample::new(
				Instant::now(),
				MediaStreamTrack::new(
					"teas-screen".into(),
					format!("teas-screen-{}", s.id),
					"screen".into(),
					RtpCodecKind::Video,
					vec![RTCRtpEncodingParameters {
						rtp_coding_parameters: RTCRtpCodingParameters {
							ssrc: Some(ssrc),
							..Default::default()
						},
						codec,
						..Default::default()
					}],
				),
			)?);
			let sender = connection.add_track(track.clone() as Arc<dyn TrackLocal>).await?;
			// Key frame requests from this viewer.
			{
				let track = track.clone();
				let want_key = want_key.clone();
				tokio::spawn(async move {
					while let Some(event) = track.poll().await {
						if let TrackLocalEvent::OnRtcpPacket(_) = event {
							want_key.store(true, Ordering::Relaxed);
						}
					}
				});
			}
			let offer = connection.create_offer(None).await?;
			connection.set_local_description(offer.clone()).await?;
			let value = serde_json::to_value(offer)?;
			signal.send(&Outgoing::HostOffer(P2P { sid: s.id.clone(), value })).await?;
			sink(HostEvent::ViewerJoined { session: s.id.clone(), peer: s.peer });
			sessions.insert(
				s.id,
				Session { connection, track, sender, ssrc, payload_type: None, early: Vec::new() },
			);
		}
		Incoming::ClientAnswer(P2P { sid, value }) => {
			let Some(s) = sessions.get_mut(&sid) else { return Ok(()) };
			let answer: RTCSessionDescription = serde_json::from_value(value)?;
			s.connection.set_remote_description(answer).await?;
			for candidate in std::mem::take(&mut s.early) {
				s.connection.add_ice_candidate(candidate).await?;
			}
			let parameters = s.sender.get_parameters().await?;
			s.payload_type = parameters.rtp_parameters.codecs.first().map(|c| c.payload_type);
			// The new viewer needs a picture to start from.
			want_key.store(true, Ordering::Relaxed);
		}
		Incoming::ClientIce(P2P { sid, value }) => {
			let Some(s) = sessions.get_mut(&sid) else { return Ok(()) };
			let candidate: RTCIceCandidateInit = serde_json::from_value(value)?;
			if s.payload_type.is_some() {
				s.connection.add_ice_candidate(candidate).await?;
			} else {
				s.early.push(candidate);
			}
		}
		Incoming::EndShare(sid) => {
			if let Some(s) = sessions.remove(&sid) {
				let _ = s.connection.close().await;
				sink(HostEvent::ViewerLeft { session: sid });
			}
		}
		Incoming::ClientSession(_) | Incoming::HostOffer(_) | Incoming::HostIce(_) => {}
	}
	Ok(())
}

/// A different SSRC per session, without a random number generator.
fn ssrc_for(session: &str) -> u32 {
	let nanos = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map_or(0, |d| d.subsec_nanos());
	session.bytes().fold(nanos ^ 0x9e37_79b9, |h, b| h.rotate_left(5) ^ u32::from(b))
}

/// Colour bars that scroll, with a bar running across: easy to see moving and to check.
fn pattern(stop: Arc<AtomicBool>, fps: u32) -> anyhow::Result<std::sync::mpsc::Receiver<YuvFrame>> {
	const BARS: [[u8; 4]; 7] = [
		[235, 235, 235, 255],
		[235, 235, 16, 255],
		[16, 235, 235, 255],
		[16, 235, 16, 255],
		[235, 16, 235, 255],
		[235, 16, 16, 255],
		[16, 16, 235, 255],
	];
	const W: usize = 640;
	const H: usize = 360;
	let (frames, rx) = std::sync::mpsc::sync_channel(2);
	std::thread::Builder::new().name("screen-pattern".into()).spawn(move || {
		let mut rgba = vec![0u8; W * H * 4];
		let interval = Duration::from_secs(1) / fps;
		let mut frame = 0usize;
		while !stop.load(Ordering::Relaxed) {
			let started = Instant::now();
			let (shift, marker) = (frame * 4, (frame * 8) % W);
			for y in 0..H {
				for x in 0..W {
					let colour = if (marker..marker + 16).contains(&x) && y > H * 3 / 4 {
						[16, 16, 16, 255]
					} else {
						BARS[((x + shift) * BARS.len() / W) % BARS.len()]
					};
					let i = (y * W + x) * 4;
					rgba[i..i + 4].copy_from_slice(&colour);
				}
			}
			frame += 1;
			if let Some(picture) = YuvFrame::from_rgba(W, H, &rgba, W * 4, (W, H))
				&& frames.send(picture).is_err()
			{
				break;
			}
			std::thread::sleep(interval.saturating_sub(started.elapsed()));
		}
	})?;
	Ok(rx)
}
