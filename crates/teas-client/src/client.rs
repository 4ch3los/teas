//! The [`Client`] handle front ends hold.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use teas_audio::{OutPacket, TalkerId};
use teas_store::Database;
use tokio::runtime::Handle;
use tokio::sync::{broadcast, mpsc};

use crate::action::{Action, ConnectParams, LifecycleEvent};
use crate::bans::BanCommand;
use crate::chat::{ChatBuffers, ChatKey};
use crate::connection::{self, Command, Shared};
use crate::files::FileCommand;
use crate::notify::Notification;
use crate::permissions::PermCommand;
use crate::replay::{self, Recording, ReplayError};
use crate::state::{ConnectionId, ConnectionStatus, ServerState};
use crate::voice::{VoiceIo, VoiceState};

/// What the client is built from. All parts are optional so tests and tools can run
/// without audio devices or a database.
#[derive(Default)]
pub struct ClientConfig {
	pub audio: Option<Arc<dyn VoiceIo>>,
	/// Packets produced by the capture pipeline; routed to the voice connection.
	pub audio_packets: Option<mpsc::Receiver<OutPacket>>,
	pub store: Option<Arc<Mutex<Database>>>,
}

struct ConnHandle {
	tx: mpsc::UnboundedSender<Command>,
	shared: Arc<RwLock<Shared>>,
}

pub(crate) struct Inner {
	pub audio: Option<Arc<dyn VoiceIo>>,
	pub store: Option<Arc<Mutex<Database>>>,
	notify: broadcast::Sender<Notification>,
	conns: Mutex<HashMap<ConnectionId, ConnHandle>>,
	voice: Mutex<VoiceState>,
}

impl Inner {
	pub fn publish(&self, n: Notification) {
		// No subscribers is fine.
		let _ = self.notify.send(n);
	}

	pub fn voice(&self) -> VoiceState {
		*self.voice.lock().unwrap()
	}

	fn update_voice(&self, f: impl FnOnce(&mut VoiceState)) {
		let v = {
			let mut v = self.voice.lock().unwrap();
			f(&mut v);
			*v
		};
		if let Some(audio) = &self.audio {
			audio.set_capture_muted(v.input_muted || v.phase != crate::voice::VoicePhase::Active);
			audio.set_output_muted(!v.plays_from(ConnectionId(0)));
		}
		self.publish(Notification::Voice(v));
	}

	pub fn connection_closed(&self, id: ConnectionId) {
		self.conns.lock().unwrap().remove(&id);
		let had_voice = self.voice().connection == Some(id);
		if had_voice {
			self.update_voice(|v| v.connection_closed(id));
		}
	}

	/// For tasks that outlive the call that started them, such as downloads.
	pub fn notifier(&self) -> broadcast::Sender<Notification> {
		self.notify.clone()
	}

	fn send(&self, id: ConnectionId, cmd: Command) -> bool {
		self.conns.lock().unwrap().get(&id).is_some_and(|c| c.tx.send(cmd).is_ok())
	}

	fn send_all(&self, mut make: impl FnMut() -> Command) {
		for c in self.conns.lock().unwrap().values() {
			let _ = c.tx.send(make());
		}
	}
}

/// Images bigger than this are not downloaded.
const MAX_IMAGE_BYTES: usize = 4 << 20;

async fn fetch_image(url: &str) -> Result<Vec<u8>, String> {
	if !(url.starts_with("https://") || url.starts_with("http://")) {
		return Err("not a web address".into());
	}
	let http = reqwest::Client::builder()
		.timeout(std::time::Duration::from_secs(15))
		.build()
		.map_err(|e| e.to_string())?;
	let mut response =
		http.get(url).send().await.and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?;
	let mut data = Vec::new();
	while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
		data.extend_from_slice(&chunk);
		if data.len() > MAX_IMAGE_BYTES {
			return Err("image too large".into());
		}
	}
	Ok(data)
}

/// The headless client: all server connections, the voice session and notifications.
///
/// Cheap to clone. All methods are non-blocking and may be called from any thread,
/// including the UI thread.
#[derive(Clone)]
pub struct Client {
	inner: Arc<Inner>,
	runtime: Handle,
	next_id: Arc<AtomicU64>,
}

impl Client {
	/// Create the client on a tokio runtime.
	pub fn new(runtime: Handle, config: ClientConfig) -> Self {
		let (notify, _) = broadcast::channel(1024);
		let inner = Arc::new(Inner {
			audio: config.audio,
			store: config.store,
			notify,
			conns: Mutex::new(HashMap::new()),
			voice: Mutex::new(VoiceState::default()),
		});

		if let Some(mut packets) = config.audio_packets {
			let inner = inner.clone();
			runtime.spawn(async move {
				while let Some(packet) = packets.recv().await {
					let v = inner.voice();
					if let Some(conn) = v.connection
						&& v.sends_to(conn)
					{
						inner.send(conn, Command::Audio(packet));
					}
				}
			});
		}

		Self { inner, runtime, next_id: Arc::new(AtomicU64::new(1)) }
	}

	/// Receive all future notifications.
	pub fn subscribe(&self) -> broadcast::Receiver<Notification> {
		self.inner.notify.subscribe()
	}

	/// Open a server tab. The first connection also becomes the voice connection.
	/// A fresh id for [`Action::Download`] and [`Action::Upload`].
	pub fn new_transfer_id(&self) -> crate::files::TransferId {
		crate::files::TransferId(self.next_id.fetch_add(1, Ordering::Relaxed))
	}

	pub fn connect(&self, params: ConnectParams) -> ConnectionId {
		let id = ConnectionId(self.next_id.fetch_add(1, Ordering::Relaxed));
		let (tx, rx) = mpsc::unbounded_channel();
		let shared = Arc::new(RwLock::new(Shared { params, ..Default::default() }));
		self.inner.conns.lock().unwrap().insert(id, ConnHandle { tx, shared: shared.clone() });
		if self.inner.voice().connection.is_none() {
			self.inner.update_voice(|v| v.start(id));
		}
		self.runtime.spawn(connection::run(id, rx, shared, self.inner.clone()));
		id
	}

	/// Carry out an action. Failures are reported as [`Notification::CommandFailed`].
	pub fn dispatch(&self, action: Action) {
		let inner = &self.inner;
		match action {
			Action::Disconnect { connection, message } => {
				inner.send(connection, Command::Disconnect(message));
			}
			Action::Reconnect { connection } => {
				inner.send(connection, Command::Reconnect);
			}
			Action::SwitchChannel { connection, channel, password } => {
				inner.send(connection, Command::SwitchChannel { channel, password });
			}
			Action::MoveClient { connection, client, channel } => {
				inner.send(connection, Command::MoveClient { client, channel });
			}
			Action::SendMessage { connection, target, text } => {
				inner.send(connection, Command::SendMessage { target, text });
			}
			Action::Poke { connection, client, text } => {
				inner.send(connection, Command::Poke { client, text });
			}
			Action::Kick { connection, client, from_server, reason } => {
				inner.send(connection, Command::Kick { client, from_server, reason });
			}
			Action::Ban { connection, client, duration, reason } => {
				inner.send(connection, Command::Ban { client, duration, reason });
			}
			Action::SetAway { connection, message } => {
				inner.send(connection, Command::SetAway(message));
			}
			Action::CreateChannel { connection, parent, after, properties } => {
				inner.send(connection, Command::CreateChannel { parent, after, properties });
			}
			Action::EditChannel { connection, channel, properties } => {
				inner.send(connection, Command::EditChannel { channel, properties });
			}
			Action::DeleteChannel { connection, channel, force } => {
				inner.send(connection, Command::DeleteChannel { channel, force });
			}
			Action::SetDescription { connection, client, description } => {
				inner.send(connection, Command::SetDescription { client, description });
			}
			Action::ListPermissionDefinitions { connection } => {
				inner.send(connection, Command::Perms(PermCommand::Definitions));
			}
			Action::ListPermissions { connection, target } => {
				inner.send(connection, Command::Perms(PermCommand::List(target)));
			}
			Action::SetPermission { connection, target, value } => {
				inner.send(connection, Command::Perms(PermCommand::Set { target, value }));
			}
			Action::RemovePermission { connection, target, id } => {
				inner.send(connection, Command::Perms(PermCommand::Remove { target, id }));
			}
			Action::ListGroupMembers { connection, kind, group } => {
				inner.send(connection, Command::Perms(PermCommand::Members { kind, group }));
			}
			Action::CreateGroup { connection, kind, name, copy_from } => {
				let cmd = PermCommand::CreateGroup { kind, name, copy_from };
				inner.send(connection, Command::Perms(cmd));
			}
			Action::RenameGroup { connection, kind, group, name } => {
				let cmd = PermCommand::RenameGroup { kind, group, name };
				inner.send(connection, Command::Perms(cmd));
			}
			Action::DeleteGroup { connection, kind, group, force } => {
				let cmd = PermCommand::DeleteGroup { kind, group, force };
				inner.send(connection, Command::Perms(cmd));
			}
			Action::AddToServerGroup { connection, group, client } => {
				let cmd = PermCommand::AddToServerGroup { group, client };
				inner.send(connection, Command::Perms(cmd));
			}
			Action::RemoveFromServerGroup { connection, group, client } => {
				let cmd = PermCommand::RemoveFromServerGroup { group, client };
				inner.send(connection, Command::Perms(cmd));
			}
			Action::SetChannelGroup { connection, group, channel, client } => {
				let cmd = PermCommand::SetChannelGroup { group, channel, client };
				inner.send(connection, Command::Perms(cmd));
			}
			Action::ListBans { connection } => {
				inner.send(connection, Command::Bans(BanCommand::List));
			}
			Action::RemoveBan { connection, ban } => {
				inner.send(connection, Command::Bans(BanCommand::Remove(ban)));
			}
			Action::RemoveAllBans { connection } => {
				inner.send(connection, Command::Bans(BanCommand::RemoveAll));
			}
			Action::SetAvatar { connection, image } => {
				inner.send(connection, Command::SetAvatar(image));
			}
			Action::ListFiles { connection, channel, path, password } => {
				inner.send(
					connection,
					Command::Files(FileCommand::List { channel, path, password }),
				);
			}
			Action::CreateFolder { connection, channel, path, password } => {
				let cmd = FileCommand::CreateFolder { channel, path, password };
				inner.send(connection, Command::Files(cmd));
			}
			Action::RenameFile { connection, channel, from, to, password } => {
				let cmd = FileCommand::Rename { channel, from, to, password };
				inner.send(connection, Command::Files(cmd));
			}
			Action::DeleteFile { connection, channel, path, password } => {
				let cmd = FileCommand::Delete { channel, path, password };
				inner.send(connection, Command::Files(cmd));
			}
			Action::Download { connection, id, channel, path, password, to, size } => {
				let cmd = FileCommand::Download { id, channel, path, password, to, size };
				inner.send(connection, Command::Files(cmd));
			}
			Action::Upload { connection, id, channel, path, password, from, overwrite } => {
				let cmd = FileCommand::Upload { id, channel, path, password, from, overwrite };
				inner.send(connection, Command::Files(cmd));
			}
			Action::PauseTransfer { connection, id } => {
				inner.send(connection, Command::Files(FileCommand::Pause(id)));
			}
			Action::ResumeTransfer { connection, id } => {
				inner.send(connection, Command::Files(FileCommand::Resume(id)));
			}
			Action::CancelTransfer { connection, id } => {
				inner.send(connection, Command::Files(FileCommand::Cancel(id)));
			}
			Action::SetInputMuted(m) => {
				inner.update_voice(|v| v.input_muted = m);
				let v = inner.voice();
				inner.send_all(|| Command::SetMuted {
					input: v.input_muted,
					output: v.output_muted,
				});
			}
			Action::SetOutputMuted(m) => {
				inner.update_voice(|v| v.output_muted = m);
				let v = inner.voice();
				inner.send_all(|| Command::SetMuted {
					input: v.input_muted,
					output: v.output_muted,
				});
			}
			Action::SetPushToTalk(pressed) => {
				if let Some(a) = &inner.audio {
					a.set_push_to_talk(pressed);
				}
			}
			Action::RequestClientDetails { connection, client } => {
				inner.send(connection, Command::ClientDetails(client));
			}
			Action::RequestConnectionInfo { connection, client } => {
				inner.send(connection, Command::ConnectionInfo(client));
			}
			Action::RequestChannelDescription { connection, channel } => {
				inner.send(connection, Command::ChannelDescription(channel));
			}
			Action::FetchAvatar { connection, client } => {
				inner.send(connection, Command::FetchAvatar(client));
			}
			Action::FetchLinkPreview { url } => {
				let notify = inner.notifier();
				self.runtime.spawn(async move {
					let preview = crate::preview::fetch(&url).await;
					if let Err(e) = &preview {
						tracing::debug!(%url, %e, "no link preview");
					}
					let _ = notify.send(Notification::LinkPreview { url, preview });
				});
			}
			Action::FetchIcon { connection, icon } => {
				inner.send(connection, Command::FetchIcon(icon));
			}
			Action::FetchImage { url } => {
				let notify = inner.notifier();
				self.runtime.spawn(async move {
					match fetch_image(&url).await {
						Ok(data) => {
							let _ = notify.send(Notification::Image { url, data: data.into() });
						}
						Err(e) => tracing::debug!(%url, %e, "image download failed"),
					}
				});
			}
			Action::SetUserVolume { connection, client, volume } => {
				if let Some(a) = &inner.audio {
					a.set_user_volume(TalkerId { connection: connection.0, client }, volume);
				}
			}
			Action::SetUserMuted { connection, client, muted } => {
				if let Some(a) = &inner.audio {
					a.set_user_muted(TalkerId { connection: connection.0, client }, muted);
				}
			}
			Action::SetWhisper(target) => {
				if let Some(a) = &inner.audio {
					a.set_whisper(target);
				}
			}
			Action::StartVoice { connection } => inner.update_voice(|v| v.start(connection)),
			Action::HoldVoice => inner.update_voice(VoiceState::hold),
			Action::ResumeVoice => inner.update_voice(VoiceState::resume),
			Action::EndVoice => inner.update_voice(VoiceState::end),
			Action::Lifecycle(event) => match event {
				LifecycleEvent::NetworkChanged => inner.send_all(|| Command::ForceReconnect),
				LifecycleEvent::AudioInterruptionBegan => inner.update_voice(VoiceState::hold),
				LifecycleEvent::AudioInterruptionEnded => inner.update_voice(VoiceState::resume),
				// Background voice is a phase 7 concern; nothing to do yet.
				LifecycleEvent::Suspend | LifecycleEvent::Resume => {
					tracing::debug!(?event, "lifecycle event");
				}
			},
		}
	}

	pub fn connections(&self) -> Vec<ConnectionId> {
		let mut v: Vec<_> = self.inner.conns.lock().unwrap().keys().copied().collect();
		v.sort();
		v
	}

	pub fn status(&self, id: ConnectionId) -> Option<ConnectionStatus> {
		self.with_shared(id, |s| s.status.clone()).flatten()
	}

	pub fn state(&self, id: ConnectionId) -> Option<Arc<ServerState>> {
		self.with_shared(id, |s| s.state.clone())
	}

	/// The address the connection was opened with, as the user typed it.
	pub fn address(&self, id: ConnectionId) -> Option<String> {
		self.with_shared(id, |s| s.params.address.clone())
	}

	pub fn voice(&self) -> VoiceState {
		self.inner.voice()
	}

	/// Read the chat buffers of a connection.
	pub fn chats<R>(&self, id: ConnectionId, f: impl FnOnce(&ChatBuffers) -> R) -> Option<R> {
		self.with_shared(id, |s| f(&s.chats))
	}

	/// Mark a chat as the one on screen, clearing its unread count.
	pub fn focus_chat(&self, id: ConnectionId, chat: Option<ChatKey>) {
		if let Some(c) = self.inner.conns.lock().unwrap().get(&id) {
			c.shared.write().unwrap().chats.focus(chat);
		}
	}

	/// Replay a recorded session (see [`Recording`]) as a new connection.
	///
	/// Runs synchronously through the same event handling as a live connection: the
	/// connection then shows the recorded server's state and chats, and all notifications
	/// were published. The connection keeps its final status: disconnected if the recording
	/// ends with our own disconnect, failed if we were kicked, otherwise connected. Its state
	/// and chats stay readable until it is closed; actions sent to it are ignored.
	pub fn replay(&self, recording: &Recording) -> Result<ConnectionId, ReplayError> {
		let id = ConnectionId(self.next_id.fetch_add(1, Ordering::Relaxed));
		// Nobody reads commands for a replayed connection; Disconnect just drops it.
		let (tx, _rx) = mpsc::unbounded_channel();
		let shared = Arc::new(RwLock::new(Shared::default()));
		self.inner.conns.lock().unwrap().insert(id, ConnHandle { tx, shared: shared.clone() });
		let result = replay::run(id, recording, &shared, &self.inner);
		if result.is_err() {
			self.inner.conns.lock().unwrap().remove(&id);
		}
		result.map(|()| id)
	}

	fn with_shared<R>(&self, id: ConnectionId, f: impl FnOnce(&Shared) -> R) -> Option<R> {
		let conns = self.inner.conns.lock().unwrap();
		let c = conns.get(&id)?;
		let shared = c.shared.read().unwrap();
		Some(f(&shared))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::action::MessageTarget;
	use crate::voice::VoicePhase;

	#[tokio::test]
	async fn voice_session_follows_actions() {
		let client = Client::new(Handle::current(), ClientConfig::default());
		let mut rx = client.subscribe();
		client.dispatch(Action::StartVoice { connection: ConnectionId(7) });
		client.dispatch(Action::SetInputMuted(true));
		client.dispatch(Action::Lifecycle(LifecycleEvent::AudioInterruptionBegan));
		assert_eq!(client.voice().phase, VoicePhase::Held);
		client.dispatch(Action::Lifecycle(LifecycleEvent::AudioInterruptionEnded));
		let v = client.voice();
		assert_eq!(v.phase, VoicePhase::Active);
		assert!(v.input_muted);
		assert!(matches!(rx.recv().await.unwrap(), Notification::Voice(_)));
	}

	#[tokio::test]
	async fn unreachable_server_reports_reconnecting() {
		let client = Client::new(Handle::current(), ClientConfig::default());
		let mut rx = client.subscribe();
		// Port 9 (discard) on localhost: nothing answers the TeamSpeak handshake.
		let id = client.connect(ConnectParams {
			address: "127.0.0.1:9".into(),
			nickname: "test".into(),
			// A fixed identity avoids computing a new one in the test.
			identity: Some(TEST_IDENTITY.into()),
			..Default::default()
		});
		assert_eq!(client.connections(), vec![id]);

		let mut saw_connecting = false;
		let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
		loop {
			let n = tokio::time::timeout_at(deadline, rx.recv()).await.expect("no status").unwrap();
			if let Notification::Status { status, .. } = n {
				match status {
					ConnectionStatus::Connecting => saw_connecting = true,
					ConnectionStatus::Reconnecting { attempt: 1, .. } => break,
					ConnectionStatus::Failed { .. } => break,
					_ => {}
				}
			}
		}
		assert!(saw_connecting);

		// Commands to a connection that is not up yet must not panic.
		client.dispatch(Action::SendMessage {
			connection: id,
			target: MessageTarget::Channel,
			text: "x".into(),
		});
		client.dispatch(Action::Disconnect { connection: id, message: None });
		loop {
			match tokio::time::timeout_at(deadline, rx.recv()).await.expect("no disconnect") {
				Ok(Notification::Status { status: ConnectionStatus::Disconnected, .. }) => break,
				Ok(_) => {}
				Err(e) => panic!("{e}"),
			}
		}
	}

	/// Identity from tsclientlib's examples; only used against a local closed port.
	const TEST_IDENTITY: &str = "MG0DAgeAAgEgAiAIXJBlj1hQbaH0Eq0DuLlCmH8bl+veTAO2+\
		k9EQjEYSgIgNnImcmKo7ls5mExb6skfK2Tw+u54aeDr0OP1ITs\
		C/50CIA8M5nmDBnmDM/gZ//4AAAAAAAAAAAAAAAAAAAAZRzOI";
}
