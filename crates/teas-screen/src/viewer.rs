//! Watching a Screego room: join it, take every shared screen offered, decode it.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::{Duration, Instant};

use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use tokio::sync::{mpsc, oneshot};
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::{
	PeerConnection, RTCIceCandidateInit, RTCPeerConnectionState, RTCSessionDescription,
};

use crate::decode::{AccessUnit, Decoder, Frame, Reassembler};
use crate::peer::{self, PeerEvent, SessionHandler};
use crate::signal::{Incoming, Outgoing, P2P, Received, RoomAddress, RoomUser, Signal};

/// What a viewer reports. `session` names one shared screen; `peer` is the Screego user who
/// shares it (see [`ViewerEvent::Room`] for their names).
#[derive(Debug)]
pub enum ViewerEvent {
	/// Who is in the room, sent on joining and whenever it changes.
	Room(Vec<RoomUser>),
	/// A screen is coming in; frames follow once it is connected and decoding.
	StreamStarted {
		session: String,
		peer: String,
	},
	Frame {
		session: String,
		frame: Frame,
	},
	/// The screen went away: its owner stopped, or the connection failed (`reason`).
	StreamEnded {
		session: String,
		reason: Option<String>,
	},
	/// The viewer stopped for good, with why. Not sent when it was dropped.
	Closed(String),
}

pub type EventSink = Arc<dyn Fn(ViewerEvent) + Send + Sync>;

/// A running viewer. Dropping it leaves the room.
pub struct Viewer {
	stop: Option<oneshot::Sender<()>>,
}

impl Drop for Viewer {
	fn drop(&mut self) {
		if let Some(stop) = self.stop.take() {
			let _ = stop.send(());
		}
	}
}

/// Join the room of `link` (a Screego room link) as `username` and report what happens.
/// `on_event` is called from background threads, and for frames often: keep it quick.
pub fn watch(
	runtime: &tokio::runtime::Handle,
	link: &str,
	username: &str,
	on_event: impl Fn(ViewerEvent) + Send + Sync + 'static,
) -> anyhow::Result<Viewer> {
	let address =
		RoomAddress::parse(link).ok_or_else(|| anyhow::anyhow!("not a Screego room link"))?;
	let (stop, stopped) = oneshot::channel();
	let username = username.to_string();
	runtime.spawn(run(address, username, Arc::new(on_event), stopped));
	Ok(Viewer { stop: Some(stop) })
}

struct Session {
	connection: Arc<dyn PeerConnection>,
	peer: String,
	/// Candidates that came before the offer.
	early: Vec<RTCIceCandidateInit>,
	described: bool,
}

async fn run(
	address: RoomAddress,
	username: String,
	sink: EventSink,
	mut stopped: oneshot::Receiver<()>,
) {
	let mut signal = match Signal::connect(&address).await {
		Ok(s) => s,
		Err(e) => {
			sink(ViewerEvent::Closed(format!("Could not reach the Screego server: {e}")));
			return;
		}
	};
	if let Err(e) = signal.send(&Outgoing::Join { id: address.room.clone(), username }).await {
		sink(ViewerEvent::Closed(format!("Could not join the room: {e}")));
		return;
	}
	let (events_tx, mut events) = mpsc::unbounded_channel();
	let mut sessions: HashMap<String, Session> = HashMap::new();
	let ended = loop {
		tokio::select! {
			_ = &mut stopped => break None,
			received = signal.recv() => match received {
				Received::Closed(reason) => break Some(closed_reason(&reason)),
				Received::Message(message) => {
					if let Err(e) =
						on_message(message, &mut signal, &mut sessions, &events_tx, &sink).await
					{
						tracing::warn!(%e, "Screego message failed");
					}
				}
			},
			Some(event) = events.recv() => {
				on_peer_event(event, &mut signal, &mut sessions, &sink).await;
			}
		}
	};
	for (_, session) in sessions.drain() {
		let _ = session.connection.close().await;
	}
	signal.close().await;
	if let Some(reason) = ended {
		sink(ViewerEvent::Closed(reason));
	}
}

fn closed_reason(reason: &str) -> String {
	if reason.contains("does not exist") {
		"The screen share has ended.".into()
	} else if reason.is_empty() {
		"The Screego server closed the connection.".into()
	} else {
		format!("The Screego server closed the connection: {reason}")
	}
}

async fn on_message(
	message: Incoming,
	signal: &mut Signal,
	sessions: &mut HashMap<String, Session>,
	events: &mpsc::UnboundedSender<PeerEvent>,
	sink: &EventSink,
) -> anyhow::Result<()> {
	match message {
		Incoming::Room(room) => sink(ViewerEvent::Room(room.users)),
		Incoming::ClientSession(s) => {
			let handler =
				Arc::new(SessionHandler { session: s.id.clone(), events: events.clone() });
			let connection = peer::build(&s.ice_servers, handler, false).await?;
			sessions.insert(
				s.id,
				Session { connection, peer: s.peer, early: Vec::new(), described: false },
			);
		}
		Incoming::HostOffer(P2P { sid, value }) => {
			let Some(session) = sessions.get_mut(&sid) else { return Ok(()) };
			let offer: RTCSessionDescription = serde_json::from_value(value)?;
			session.connection.set_remote_description(offer).await?;
			let answer = session.connection.create_answer(None).await?;
			session.connection.set_local_description(answer.clone()).await?;
			session.described = true;
			for candidate in std::mem::take(&mut session.early) {
				session.connection.add_ice_candidate(candidate).await?;
			}
			let value = serde_json::to_value(answer)?;
			signal.send(&Outgoing::ClientAnswer(P2P { sid, value })).await?;
		}
		Incoming::HostIce(P2P { sid, value }) => {
			let Some(session) = sessions.get_mut(&sid) else { return Ok(()) };
			let candidate: RTCIceCandidateInit = serde_json::from_value(value)?;
			if session.described {
				session.connection.add_ice_candidate(candidate).await?;
			} else {
				session.early.push(candidate);
			}
		}
		Incoming::EndShare(sid) => {
			if let Some(session) = sessions.remove(&sid) {
				let _ = session.connection.close().await;
				sink(ViewerEvent::StreamEnded { session: sid, reason: None });
			}
		}
		// We only watch.
		Incoming::HostSession(_) | Incoming::ClientAnswer(_) | Incoming::ClientIce(_) => {}
	}
	Ok(())
}

async fn on_peer_event(
	event: PeerEvent,
	signal: &mut Signal,
	sessions: &mut HashMap<String, Session>,
	sink: &EventSink,
) {
	match event {
		PeerEvent::Candidate(sid, candidate) => {
			if let Ok(value) = serde_json::to_value(candidate) {
				let _ = signal.send(&Outgoing::ClientIce(P2P { sid, value })).await;
			}
		}
		PeerEvent::State(sid, state) => {
			tracing::debug!(%sid, %state, "screen connection");
			if matches!(state, RTCPeerConnectionState::Failed)
				&& let Some(session) = sessions.remove(&sid)
			{
				let _ = session.connection.close().await;
				sink(ViewerEvent::StreamEnded {
					session: sid,
					reason: Some("The connection to them failed.".into()),
				});
			}
		}
		PeerEvent::Track(sid, track) => {
			let Some(session) = sessions.get(&sid) else { return };
			sink(ViewerEvent::StreamStarted { session: sid.clone(), peer: session.peer.clone() });
			tokio::spawn(receive(track, sid, sink.clone()));
		}
	}
}

/// Ask for a key frame at most this often.
const KEY_FRAME_INTERVAL: Duration = Duration::from_millis(800);
/// Access units waiting for the decoder; more and we drop and ask for a key frame.
const DECODE_QUEUE: usize = 30;

/// Read one track until it ends: reassemble access units here, decode on a thread of their
/// own, and ask for a key frame at the start and whenever pictures cannot be decoded.
async fn receive(track: Arc<dyn TrackRemote>, session: String, sink: EventSink) {
	let ssrc = track.ssrcs().await.first().copied().unwrap_or(0);
	let (units, units_rx) = std::sync::mpsc::sync_channel::<AccessUnit>(DECODE_QUEUE);
	let (want_key_tx, mut want_key_rx) = mpsc::unbounded_channel::<()>();
	{
		let session = session.clone();
		let sink = sink.clone();
		std::thread::Builder::new()
			.name("screen-decode".into())
			.spawn(move || decode_loop(units_rx, want_key_tx, session, sink))
			.ok();
	}
	let mut reassembler = Reassembler::new();
	let mut want_key = true;
	let mut last_request: Option<Instant> = None;
	loop {
		if want_key && last_request.is_none_or(|t| t.elapsed() >= KEY_FRAME_INTERVAL) {
			let pli = PictureLossIndication { sender_ssrc: 0, media_ssrc: ssrc };
			if track.write_rtcp(vec![Box::new(pli)]).await.is_ok() {
				last_request = Some(Instant::now());
				want_key = false;
			}
		}
		tokio::select! {
			event = track.poll() => match event {
				Some(TrackRemoteEvent::OnRtpPacket(packet)) => {
					for unit in reassembler.push(packet) {
						want_key |= unit.after_loss;
						if !queue(&units, unit) {
							want_key = true;
						}
					}
				}
				Some(TrackRemoteEvent::OnEnded) | None => break,
				Some(_) => {}
			},
			Some(()) = want_key_rx.recv() => want_key = true,
			// Wake up to send a key frame request that had to wait.
			_ = tokio::time::sleep(KEY_FRAME_INTERVAL), if want_key => {}
		}
	}
	tracing::debug!(%session, "screen track ended");
}

/// `false` when the decoder is behind and the unit was dropped.
fn queue(units: &SyncSender<AccessUnit>, unit: AccessUnit) -> bool {
	match units.try_send(unit) {
		Ok(()) => true,
		Err(TrySendError::Full(_)) => false,
		Err(TrySendError::Disconnected(_)) => true,
	}
}

fn decode_loop(
	units: std::sync::mpsc::Receiver<AccessUnit>,
	want_key: mpsc::UnboundedSender<()>,
	session: String,
	sink: EventSink,
) {
	let mut decoder = match Decoder::new() {
		Ok(d) => d,
		Err(e) => {
			tracing::error!(%e, "no H.264 decoder");
			return;
		}
	};
	while let Ok(unit) = units.recv() {
		match decoder.decode(&unit.data) {
			Ok(Some(frame)) => sink(ViewerEvent::Frame { session: session.clone(), frame }),
			Ok(None) => {}
			Err(e) => {
				tracing::debug!(%e, "picture not decoded");
				let _ = want_key.send(());
			}
		}
	}
}
