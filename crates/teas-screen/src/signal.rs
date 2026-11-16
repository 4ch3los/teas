//! Screego's signalling: JSON messages over a WebSocket at `<server>/stream`.
//!
//! Every message is `{"type": "...", "payload": ...}`. The server pairs each person sharing
//! with each viewer in a *session*; the two ends trade an SDP offer and answer and ICE
//! candidates through it. Errors close the socket with the reason as the close message.
//! Written against Screego 1.12 (`ws/` and `ws/outgoing/` in its source).

use std::sync::Arc;

use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio_tungstenite::Connector;
use tokio_tungstenite::tungstenite::{self, Message, client::IntoClientRequest};
use url::Url;

/// A Screego room link, split into where to connect and which room.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomAddress {
	/// `wss://host/stream` (or `ws://` for plain http servers).
	pub socket: String,
	/// `https://host`, sent as `Origin`: the server only accepts its own.
	pub origin: String,
	pub room: String,
}

impl RoomAddress {
	/// From a room link like `https://host/?room=teas-…` (a path below the host is kept).
	pub fn parse(link: &str) -> Option<Self> {
		let url = Url::parse(link).ok()?;
		let socket_scheme = match url.scheme() {
			"https" => "wss",
			"http" => "ws",
			_ => return None,
		};
		let room = url.query_pairs().find(|(k, _)| k == "room").map(|(_, v)| v.into_owned())?;
		if room.is_empty() {
			return None;
		}
		let host = url.host_str()?;
		let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
		let path = url.path();
		let base = path.rsplit_once('/').map_or("", |(dir, _)| dir);
		Some(Self {
			socket: format!("{socket_scheme}://{host}{port}{base}/stream"),
			origin: format!("{}://{host}{port}", url.scheme()),
			room,
		})
	}
}

/// A STUN or TURN server for one session.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct IceServer {
	pub urls: Vec<String>,
	#[serde(default)]
	pub credential: String,
	#[serde(default)]
	pub username: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RoomUser {
	pub id: String,
	pub name: String,
	pub streaming: bool,
	/// This is us.
	pub you: bool,
	pub owner: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RoomInfo {
	pub id: String,
	pub mode: String,
	pub users: Vec<RoomUser>,
}

/// A pairing of one person sharing and one viewer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Session {
	pub id: String,
	/// The other end's user id.
	pub peer: String,
	#[serde(rename = "iceServers", default)]
	pub ice_servers: Vec<IceServer>,
}

/// An SDP description or ICE candidate for a session, as the browser's JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct P2P {
	pub sid: String,
	pub value: serde_json::Value,
}

/// What the server sends.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "lowercase")]
pub enum Incoming {
	/// Who is in the room; sent whenever that changes.
	Room(RoomInfo),
	/// Someone shares: we are the viewer of this session.
	ClientSession(Session),
	/// We share: someone wants to watch.
	HostSession(Session),
	HostOffer(P2P),
	ClientAnswer(P2P),
	HostIce(P2P),
	ClientIce(P2P),
	/// A session ended; the payload is its id.
	EndShare(String),
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Empty {}

/// How a room connects people: directly on a network, through STUN, or relayed by TURN.
/// TURN rooms need a Screego login on servers in `turn` auth mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
	Local,
	Stun,
	Turn,
}

/// What we send.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", content = "payload", rename_all = "lowercase")]
pub enum Outgoing {
	Join {
		id: String,
		username: String,
	},
	Create {
		id: String,
		mode: Mode,
		#[serde(rename = "closeOnOwnerLeave")]
		close_on_owner_leave: bool,
		username: String,
		#[serde(rename = "joinIfExist")]
		join_if_exist: bool,
	},
	/// Go's decoder needs a payload, even an empty one.
	Share(Empty),
	StopShare(Empty),
	HostOffer(P2P),
	ClientAnswer(P2P),
	HostIce(P2P),
	ClientIce(P2P),
}

/// What the WebSocket gave us.
#[derive(Debug)]
pub enum Received {
	Message(Incoming),
	/// The server closed the connection; Screego puts its error here, like "room with id
	/// teas-… does not exist".
	Closed(String),
}

/// rustls has two crypto providers compiled in (aws-lc-rs for reqwest, ring for WebRTC), so
/// it cannot pick one by itself: use aws-lc-rs, like reqwest, and the system's certificates.
fn tls_config() -> anyhow::Result<Arc<rustls::ClientConfig>> {
	use rustls_platform_verifier::BuilderVerifierExt;
	let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
	let config = rustls::ClientConfig::builder_with_provider(provider)
		.with_safe_default_protocol_versions()?
		.with_platform_verifier()?
		.with_no_client_auth();
	Ok(Arc::new(config))
}

type Socket =
	tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// An open signalling connection.
pub struct Signal {
	socket: Socket,
}

impl Signal {
	pub async fn connect(address: &RoomAddress) -> anyhow::Result<Self> {
		let mut request = address.socket.as_str().into_client_request()?;
		request.headers_mut().insert("Origin", address.origin.parse()?);
		let (socket, _) = tokio_tungstenite::connect_async_tls_with_config(
			request,
			None,
			false,
			Some(Connector::Rustls(tls_config()?)),
		)
		.await?;
		Ok(Self { socket })
	}

	pub async fn send(&mut self, message: &Outgoing) -> anyhow::Result<()> {
		let text = serde_json::to_string(message)?;
		self.socket.send(Message::text(text)).await?;
		Ok(())
	}

	/// The next message. Messages we do not understand are skipped.
	pub async fn recv(&mut self) -> Received {
		loop {
			match self.socket.next().await {
				Some(Ok(Message::Text(text))) => match serde_json::from_str(&text) {
					Ok(message) => return Received::Message(message),
					Err(e) => tracing::debug!(%e, %text, "unknown Screego message"),
				},
				Some(Ok(Message::Close(frame))) => {
					return Received::Closed(
						frame.map(|f| f.reason.to_string()).unwrap_or_default(),
					);
				}
				Some(Ok(_)) => {}
				Some(Err(tungstenite::Error::ConnectionClosed)) | None => {
					return Received::Closed(String::new());
				}
				Some(Err(e)) => return Received::Closed(e.to_string()),
			}
		}
	}

	pub async fn close(mut self) {
		let _ = self.socket.close(None).await;
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn addresses() {
		let a = RoomAddress::parse("https://screen.example.org/?room=teas-ab").unwrap();
		assert_eq!(a.socket, "wss://screen.example.org/stream");
		assert_eq!(a.origin, "https://screen.example.org");
		assert_eq!(a.room, "teas-ab");
		let b = RoomAddress::parse("http://host:5050/screego/?room=x&create=true").unwrap();
		assert_eq!(b.socket, "ws://host:5050/screego/stream");
		assert_eq!(b.origin, "http://host:5050");
		assert_eq!(RoomAddress::parse("https://host/"), None);
		assert_eq!(RoomAddress::parse("ftp://host/?room=x"), None);
	}

	#[test]
	fn messages_match_screego() {
		let join = Outgoing::Join { id: "r".into(), username: "Kai".into() };
		assert_eq!(
			serde_json::to_string(&join).unwrap(),
			r#"{"type":"join","payload":{"id":"r","username":"Kai"}}"#
		);
		assert_eq!(
			serde_json::to_string(&Outgoing::Share(Empty {})).unwrap(),
			r#"{"type":"share","payload":{}}"#
		);
		let answer = Outgoing::ClientAnswer(P2P {
			sid: "s".into(),
			value: serde_json::json!({"type": "answer"}),
		});
		assert_eq!(
			serde_json::to_string(&answer).unwrap(),
			r#"{"type":"clientanswer","payload":{"sid":"s","value":{"type":"answer"}}}"#
		);

		let room: Incoming = serde_json::from_str(
			r#"{"type":"room","payload":{"id":"r","mode":"stun","users":[{"id":"u1","name":"Ann","streaming":true,"you":false,"owner":true}]}}"#,
		)
		.unwrap();
		let Incoming::Room(room) = room else { panic!() };
		assert!(room.users[0].streaming);
		let session: Incoming = serde_json::from_str(
			r#"{"type":"clientsession","payload":{"id":"s1","peer":"u1","iceServers":[{"urls":["stun:h:3478"],"credential":"","username":""}]}}"#,
		)
		.unwrap();
		assert_eq!(
			session,
			Incoming::ClientSession(Session {
				id: "s1".into(),
				peer: "u1".into(),
				ice_servers: vec![IceServer {
					urls: vec!["stun:h:3478".into()],
					credential: String::new(),
					username: String::new()
				}],
			})
		);
		let end: Incoming = serde_json::from_str(r#"{"type":"endshare","payload":"s1"}"#).unwrap();
		assert_eq!(end, Incoming::EndShare("s1".into()));
	}
}
