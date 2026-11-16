//! Building WebRTC connections that speak H.264 and nothing else.

use std::sync::Arc;

use rtc::peer_connection::configuration::media_engine::MIME_TYPE_H264;
use rtc::rtp_transceiver::rtp_sender::{
	RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind,
};
use tokio::sync::mpsc;
use webrtc::media_stream::track_remote::TrackRemote;
use webrtc::peer_connection::{
	MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
	RTCConfigurationBuilder, RTCIceCandidateInit, RTCIceServer, RTCPeerConnectionIceEvent,
	RTCPeerConnectionState, Registry, register_default_interceptors,
};

use std::collections::VecDeque;
use std::time::Instant;

use rtc::interceptor::{Attribute, Interceptor, Packet, Slot, StreamInfo, TaggedPacket};
use rtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::sansio::Protocol;

use crate::signal::IceServer;

/// H.264 profiles we accept, as browsers offer them; an offer matches on the profile and its
/// constraints (the first two bytes), not the level. Only packetization mode 1 (fragmented
/// NAL units): browsers send screens in it. No RTX: without it, lost packets are resent on
/// the stream itself, which the track sees.
const PROFILES: [(&str, u8); 5] = [
	("42e01f", 125), // constrained baseline: what browsers send by default
	("42001f", 102), // baseline
	("4d001f", 106), // main
	("640032", 123), // high (Chrome)
	("640c1f", 108), // constrained high (Safari)
];

pub(crate) fn h264_codec(profile: &str, payload_type: u8) -> RTCRtpCodecParameters {
	let feedback = |typ: &str, parameter: &str| RTCPFeedback {
		typ: typ.to_owned(),
		parameter: parameter.to_owned(),
	};
	RTCRtpCodecParameters {
		rtp_codec: RTCRtpCodec {
			mime_type: MIME_TYPE_H264.to_owned(),
			clock_rate: 90_000,
			channels: 0,
			sdp_fmtp_line: format!(
				"level-asymmetry-allowed=1;packetization-mode=1;profile-level-id={profile}"
			),
			rtcp_feedback: vec![
				feedback("goog-remb", ""),
				feedback("ccm", "fir"),
				feedback("nack", ""),
				feedback("nack", "pli"),
			],
		},
		payload_type,
	}
}

fn media_engine() -> anyhow::Result<MediaEngine> {
	let mut engine = MediaEngine::default();
	for (profile, payload_type) in PROFILES {
		engine.register_codec(h264_codec(profile, payload_type), RtpCodecKind::Video)?;
	}
	Ok(engine)
}

/// A connection using the session's STUN and TURN servers, on every local interface.
/// `key_requests`: pass viewers' key frame requests (PLI, FIR) to our tracks' `poll`, for
/// connections we send on.
pub(crate) async fn build(
	ice_servers: &[IceServer],
	handler: Arc<dyn PeerConnectionEventHandler>,
	key_requests: bool,
) -> anyhow::Result<Arc<dyn PeerConnection>> {
	let mut engine = media_engine()?;
	let mut registry = register_default_interceptors(Registry::new(), &mut engine)?;
	if key_requests {
		// Last in the chain, after every interceptor that reads RTCP.
		registry = registry.with(Slot::from(14_000), KeyRequestForwarder::default());
	}
	let servers = ice_servers
		.iter()
		.map(|s| RTCIceServer {
			urls: s.urls.clone(),
			username: s.username.clone(),
			credential: s.credential.clone(),
		})
		.collect();
	let config = RTCConfigurationBuilder::new().with_ice_servers(servers).build();
	let connection = PeerConnectionBuilder::new()
		.with_configuration(config)
		.with_media_engine(engine)
		.with_interceptor_registry(registry)
		.with_handler(handler)
		.with_udp_addrs(vec!["0.0.0.0:0".to_string(), "[::]:0".to_string()])
		.build()
		.await?;
	Ok(Arc::new(connection))
}

/// What a connection's handler tells the loop that owns it, by session id.
pub(crate) enum PeerEvent {
	Candidate(String, RTCIceCandidateInit),
	State(String, RTCPeerConnectionState),
	Track(String, Arc<dyn TrackRemote>),
}

pub(crate) struct SessionHandler {
	pub session: String,
	pub events: mpsc::UnboundedSender<PeerEvent>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for SessionHandler {
	async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
		match event.candidate.to_json() {
			Ok(init) => {
				let _ = self.events.send(PeerEvent::Candidate(self.session.clone(), init));
			}
			Err(e) => tracing::debug!(%e, "local candidate not sent"),
		}
	}

	async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
		let _ = self.events.send(PeerEvent::State(self.session.clone(), state));
	}

	async fn on_track(&self, track: Arc<dyn TrackRemote>) {
		let _ = self.events.send(PeerEvent::Track(self.session.clone(), track));
	}
}

/// Hands inbound key frame requests (PLI, FIR) on to the application, where they show up as
/// `TrackLocalEvent::OnRtcpPacket`; the rest of the inbound RTCP is only for the interceptors
/// before it (reports, NACK). From webrtc-rs's `rtcp-processing` example.
#[derive(Default)]
struct KeyRequestForwarder {
	read: VecDeque<TaggedPacket>,
	write: VecDeque<TaggedPacket>,
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for KeyRequestForwarder {
	type Rout = TaggedPacket;
	type Wout = TaggedPacket;
	type Eout = ();
	type Error = rtc::shared::error::Error;
	type Time = Instant;

	fn handle_read(&mut self, mut msg: TaggedPacket) -> Result<(), Self::Error> {
		if let Packet::Rtcp(packets) = &msg.message.packet {
			let requests: Vec<_> = packets
				.iter()
				.filter(|p| {
					let any = p.as_any();
					any.is::<PictureLossIndication>() || any.is::<FullIntraRequest>()
				})
				.cloned()
				.collect();
			if requests.is_empty() {
				return Ok(());
			}
			msg.message.packet = Packet::Rtcp(requests);
			msg.message.add(Attribute::DeliverToApplication);
		}
		self.read.push_back(msg);
		Ok(())
	}

	fn poll_read(&mut self) -> Option<Self::Rout> {
		self.read.pop_front()
	}

	fn handle_write(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
		self.write.push_back(msg);
		Ok(())
	}

	fn poll_write(&mut self) -> Option<Self::Wout> {
		self.write.pop_front()
	}
}

impl Interceptor for KeyRequestForwarder {
	fn bind_local_stream(&mut self, _info: &StreamInfo) {}
	fn unbind_local_stream(&mut self, _info: &StreamInfo) {}
	fn bind_remote_stream(&mut self, _info: &StreamInfo) {}
	fn unbind_remote_stream(&mut self, _info: &StreamInfo) {}
}
