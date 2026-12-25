//! iOS CallKit integration: models the active voice connection as a system call.
//!
//! Registering an active TeamSpeak voice session with CallKit gives Teas native call
//! controls on the Lock Screen, Dynamic Island, Bluetooth headsets and CarPlay (display
//! name, live talker updates, custom Teas icon, Recents redial via `INStartCallIntent`,
//! mute, hold/resume, hang-up, and car mic/speaker routing) without requiring a CarPlay
//! app entitlement.

#![expect(
	unsafe_code,
	reason = "CallKit, AVAudioSession and UISceneDelegate are only reachable through objc2's unsafe bindings"
)]

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject};
use objc2::{
	AnyThread, ClassType as _, DefinedClass, MainThreadMarker, MainThreadOnly, define_class,
	msg_send, sel,
};
use objc2_avf_audio::{
	AVAudioSession, AVAudioSessionCategoryOptions, AVAudioSessionCategoryPlayAndRecord,
	AVAudioSessionModeVoiceChat,
};
use objc2_call_kit::{
	CXAction, CXCallController, CXCallEndedReason, CXCallUpdate, CXEndCallAction, CXHandle,
	CXHandleType, CXProvider, CXProviderConfiguration, CXProviderDelegate, CXSetHeldCallAction,
	CXSetMutedCallAction, CXStartCallAction,
};
use objc2_foundation::{
	NSArray, NSData, NSError, NSNumber, NSObject, NSSet, NSString, NSUUID, NSUserActivity,
};
use objc2_ui_kit::{
	UIScene, UISceneConnectionOptions, UISceneDelegate, UISceneSession, UIWindowSceneDelegate,
};
use teas_client::{ConnectionId, ConnectionStatus, VoicePhase, VoiceState};

/// 40×40 pt (@3x = 120×120 px) monochrome white-on-alpha microphone mask for the CallKit
/// Lock Screen / CarPlay button.
const CALLKIT_ICON_PNG: &[u8] = include_bytes!("../../../packaging/ios/callkit-icon.png");

define_class!(
	/// Adopted in `Info.plist` (`UISceneDelegateClassName`) so iOS 27 accepts the UIScene
	/// lifecycle (Slint attaches winit's window via `UISceneWillConnectNotification`) AND
	/// forwards `INStartCallIntent` user activities when the user taps a recent Teas server
	/// in CarPlay / Phone Recents or asks Siri to call a server with Teas.
	#[unsafe(super = NSObject)]
	#[thread_kind = MainThreadOnly]
	#[name = "TeasWindowSceneDelegate"]
	struct TeasWindowSceneDelegate;

	unsafe impl NSObjectProtocol for TeasWindowSceneDelegate {}

	unsafe impl UISceneDelegate for TeasWindowSceneDelegate {
		#[unsafe(method(scene:willConnectToSession:options:))]
		fn will_connect(
			&self,
			_scene: &UIScene,
			_session: &UISceneSession,
			options: &UISceneConnectionOptions,
		) {
			let activities = options.userActivities();
			for activity in activities.iter() {
				handle_user_activity(&activity);
			}
		}

		#[unsafe(method(scene:continueUserActivity:))]
		fn continue_user_activity(&self, _scene: &UIScene, user_activity: &NSUserActivity) {
			handle_user_activity(user_activity);
		}
	}

	unsafe impl UIWindowSceneDelegate for TeasWindowSceneDelegate {}
);

/// Register `TeasWindowSceneDelegate` with the Objective-C runtime before `UIApplicationMain`.
pub(crate) fn register_scene_delegate() {
	let _ = TeasWindowSceneDelegate::class();
}

/// Extract the server address from a CarPlay / Phone Recents `INStartCallIntent` (or
/// legacy `INStartAudioCallIntent`) user activity and ask the UI to connect to it.
fn handle_user_activity(activity: &NSUserActivity) {
	let activity_type = activity.activityType().to_string();
	tracing::info!(activity_type = %activity_type, "scene received NSUserActivity");
	let Some(handle) = extract_call_intent_handle(activity) else {
		return;
	};
	tracing::info!(address = %handle, "connecting from CarPlay / Phone Recents call intent");
	let _ = slint::invoke_from_event_loop(move || {
		crate::with_ui(|ui| ui.connect_from_callkit(handle));
	});
}

fn extract_call_intent_handle(activity: &NSUserActivity) -> Option<String> {
	unsafe {
		let act_obj: &AnyObject = &*(activity as *const NSUserActivity as *const AnyObject);
		let has_interaction: Bool = msg_send![act_obj, respondsToSelector: sel!(interaction)];
		if !has_interaction.as_bool() {
			return None;
		}
		let interaction: Option<Retained<AnyObject>> = msg_send![act_obj, interaction];
		let interaction = interaction?;

		let has_intent: Bool = msg_send![&*interaction, respondsToSelector: sel!(intent)];
		if !has_intent.as_bool() {
			return None;
		}
		let intent: Option<Retained<AnyObject>> = msg_send![&*interaction, intent];
		let intent = intent?;

		let has_contacts: Bool = msg_send![&*intent, respondsToSelector: sel!(contacts)];
		if !has_contacts.as_bool() {
			return None;
		}
		let contacts: Option<Retained<NSArray<AnyObject>>> = msg_send![&*intent, contacts];
		let contacts = contacts?;
		let person = contacts.firstObject()?;

		let has_handle: Bool = msg_send![&*person, respondsToSelector: sel!(personHandle)];
		if !has_handle.as_bool() {
			return None;
		}
		let person_handle: Option<Retained<AnyObject>> = msg_send![&*person, personHandle];
		let person_handle = person_handle?;

		let has_value: Bool = msg_send![&*person_handle, respondsToSelector: sel!(value)];
		if !has_value.as_bool() {
			return None;
		}
		let value: Option<Retained<NSString>> = msg_send![&*person_handle, value];
		let value = value?.to_string();
		let trimmed = value.trim();
		(!trimmed.is_empty()).then(|| trimmed.to_string())
	}
}

struct ActiveCall {
	uuid: Retained<NSUUID>,
	uuid_str: String,
	connection: ConnectionId,
	/// Stable server address stored in `CXHandle` so Recents redial reconnects properly.
	handle: String,
	/// Clean server name written right before call end so Phone / CarPlay Recents shows
	/// the server name instead of the last talker.
	server_name: String,
	/// Live display name currently shown on the CarPlay / Lock Screen call UI.
	label: String,
	muted: bool,
	held: bool,
	/// CallKit has called `performStartCallAction:` for this call.
	started_in_callkit: bool,
	/// The TeamSpeak connection reached `ConnectionStatus::Connected`.
	server_connected: bool,
	/// We already called `reportOutgoingCallWithUUID:connectedAtDate:`.
	connected_reported: bool,
}

#[derive(Default)]
struct CallState {
	active: Option<ActiveCall>,
	/// UUID strings of calls ended locally via `CXEndCallAction`, so
	/// `performEndCallAction:` does not re-dispatch a disconnect back into the UI.
	ending_locally: HashSet<String>,
}

struct DelegateIvars {
	state: Rc<RefCell<CallState>>,
}

define_class!(
	#[unsafe(super = NSObject)]
	#[thread_kind = MainThreadOnly]
	#[name = "TeasCallProviderDelegate"]
	#[ivars = DelegateIvars]
	struct TeasCallProviderDelegate;

	unsafe impl NSObjectProtocol for TeasCallProviderDelegate {}

	unsafe impl CXProviderDelegate for TeasCallProviderDelegate {
		#[unsafe(method(providerDidReset:))]
		fn provider_did_reset(&self, _provider: &CXProvider) {
			tracing::info!("CallKit provider reset");
			let had_active = {
				let mut st = self.ivars().state.borrow_mut();
				st.ending_locally.clear();
				st.active.take().is_some()
			};
			if had_active {
				let _ = slint::invoke_from_event_loop(|| {
					crate::with_ui(|ui| ui.callkit_reset());
				});
			}
		}

		#[unsafe(method(provider:performStartCallAction:))]
		fn perform_start_call(&self, provider: &CXProvider, action: &CXStartCallAction) {
			let uuid = unsafe { action.callUUID() };
			let uuid_str = uuid.UUIDString().to_string();
			tracing::info!(uuid = %uuid_str, "CallKit performStartCallAction");

			configure_audio_session();

			let mut update_info = None;
			let mut report_connected = false;
			let mut sync_muted = None;
			{
				let mut st = self.ivars().state.borrow_mut();
				if let Some(active) = st.active.as_mut()
					&& active.uuid_str == uuid_str
				{
					active.started_in_callkit = true;
					update_info = Some((active.handle.clone(), active.label.clone()));
					if active.server_connected && !active.connected_reported {
						active.connected_reported = true;
						report_connected = true;
					}
					if active.muted {
						sync_muted = Some(true);
					}
				}
			}

			unsafe {
				provider.reportOutgoingCallWithUUID_startedConnectingAtDate(&uuid, None);
				if let Some((handle, label)) = update_info {
					let update = make_call_update(&handle, &label);
					provider.reportCallWithUUID_updated(&uuid, &update);
				}
				if report_connected {
					provider.reportOutgoingCallWithUUID_connectedAtDate(&uuid, None);
				}
				action.fulfill();
			}

			if let Some(muted) = sync_muted {
				let _ = slint::invoke_from_event_loop(move || {
					crate::with_ui(|ui| ui.callkit_push_mute(muted));
				});
			}
		}

		#[unsafe(method(provider:performEndCallAction:))]
		fn perform_end_call(&self, _provider: &CXProvider, action: &CXEndCallAction) {
			let uuid = unsafe { action.callUUID() };
			let uuid_str = uuid.UUIDString().to_string();
			let disconnect_conn = {
				let mut st = self.ivars().state.borrow_mut();
				if st.ending_locally.remove(&uuid_str) {
					if st.active.as_ref().is_some_and(|a| a.uuid_str == uuid_str) {
						st.active = None;
					}
					None
				} else if st.active.as_ref().is_some_and(|a| a.uuid_str == uuid_str) {
					st.active.take().map(|a| a.connection)
				} else {
					None
				}
			};
			tracing::info!(
				uuid = %uuid_str,
				from_system = disconnect_conn.is_some(),
				"CallKit performEndCallAction"
			);
			unsafe { action.fulfill() };
			if let Some(conn) = disconnect_conn {
				let _ = slint::invoke_from_event_loop(move || {
					crate::with_ui(|ui| ui.callkit_end_call(conn));
				});
			}
		}

		#[unsafe(method(provider:performSetMutedCallAction:))]
		fn perform_set_muted(&self, _provider: &CXProvider, action: &CXSetMutedCallAction) {
			let uuid_str = unsafe { action.callUUID() }.UUIDString().to_string();
			let muted = unsafe { action.isMuted() };
			let changed = {
				let mut st = self.ivars().state.borrow_mut();
				if let Some(active) = st.active.as_mut()
					&& active.uuid_str == uuid_str
				{
					let diff = active.muted != muted;
					active.muted = muted;
					diff
				} else {
					false
				}
			};
			tracing::info!(uuid = %uuid_str, muted, changed, "CallKit performSetMutedCallAction");
			unsafe { action.fulfill() };
			if changed {
				let _ = slint::invoke_from_event_loop(move || {
					crate::with_ui(|ui| ui.callkit_set_muted(muted));
				});
			}
		}

		#[unsafe(method(provider:performSetHeldCallAction:))]
		fn perform_set_held(&self, _provider: &CXProvider, action: &CXSetHeldCallAction) {
			let uuid_str = unsafe { action.callUUID() }.UUIDString().to_string();
			let held = unsafe { action.isOnHold() };
			let matched = {
				let mut st = self.ivars().state.borrow_mut();
				if let Some(active) = st.active.as_mut()
					&& active.uuid_str == uuid_str
				{
					active.held = held;
					true
				} else {
					false
				}
			};
			tracing::info!(uuid = %uuid_str, held, matched, "CallKit performSetHeldCallAction");
			unsafe { action.fulfill() };
			if matched {
				let _ = slint::invoke_from_event_loop(move || {
					crate::with_ui(|ui| ui.callkit_set_held(held));
				});
			}
		}

		#[unsafe(method(provider:timedOutPerformingAction:))]
		fn timed_out(&self, _provider: &CXProvider, action: &CXAction) {
			let uuid_str = unsafe { action.UUID() }.UUIDString().to_string();
			tracing::warn!(action_uuid = %uuid_str, "CallKit action timed out");
		}

		#[unsafe(method(provider:didActivateAudioSession:))]
		fn did_activate_audio_session(
			&self,
			_provider: &CXProvider,
			audio_session: &AVAudioSession,
		) {
			unsafe {
				tracing::info!(
					sample_rate = audio_session.sampleRate(),
					category = ?audio_session.category(),
					mode = ?audio_session.mode(),
					route = ?audio_session.currentRoute(),
					"CallKit didActivateAudioSession"
				);
			}
			let _ = slint::invoke_from_event_loop(|| {
				crate::with_ui(|ui| ui.callkit_audio_activated());
			});
		}

		#[unsafe(method(provider:didDeactivateAudioSession:))]
		fn did_deactivate_audio_session(
			&self,
			_provider: &CXProvider,
			_audio_session: &AVAudioSession,
		) {
			tracing::info!("CallKit didDeactivateAudioSession");
			let _ = slint::invoke_from_event_loop(|| {
				crate::with_ui(|ui| ui.callkit_audio_deactivated());
			});
		}
	}
);

impl TeasCallProviderDelegate {
	fn new(mtm: MainThreadMarker, state: Rc<RefCell<CallState>>) -> Retained<Self> {
		let this = mtm.alloc().set_ivars(DelegateIvars { state });
		unsafe { msg_send![super(this), init] }
	}
}

/// Manages the iOS CallKit provider and call controller for Teas.
pub(crate) struct CallKit {
	provider: Retained<CXProvider>,
	controller: Retained<CXCallController>,
	/// Retained strongly because `CXProvider` stores its delegate weakly.
	_delegate: Retained<TeasCallProviderDelegate>,
	state: Rc<RefCell<CallState>>,
}

impl CallKit {
	pub(crate) fn new() -> Option<Self> {
		let mtm = MainThreadMarker::new()?;
		let state = Rc::new(RefCell::new(CallState::default()));
		let delegate = TeasCallProviderDelegate::new(mtm, state.clone());
		let (provider, controller) = unsafe {
			let config = CXProviderConfiguration::new();
			config.setSupportsVideo(false);
			config.setMaximumCallGroups(1);
			config.setMaximumCallsPerCallGroup(1);
			// Include recent servers in Phone / CarPlay Recents so users can reconnect
			// hands-free from CarPlay via INStartCallIntent.
			config.setIncludesCallsInRecents(true);
			let icon = NSData::with_bytes(CALLKIT_ICON_PNG);
			config.setIconTemplateImageData(Some(&icon));
			let generic = NSNumber::numberWithInteger(CXHandleType::Generic.0);
			let handles = NSSet::setWithObject(&*generic);
			config.setSupportedHandleTypes(&handles);

			let provider = CXProvider::initWithConfiguration(CXProvider::alloc(), &config);
			// Passing a nil queue delivers all delegate callbacks on the main queue.
			provider.setDelegate_queue(Some(ProtocolObject::from_ref(&*delegate)), None);
			let controller = CXCallController::new();
			(provider, controller)
		};
		tracing::info!("CallKit provider initialized");
		Some(Self { provider, controller, _delegate: delegate, state })
	}

	/// Synchronize CallKit with the client's current [`VoiceState`].
	pub(crate) fn sync_voice(
		&self,
		voice: &VoiceState,
		handle: String,
		label: String,
		server_name: String,
		connected: bool,
	) {
		let Some(conn) = voice.connection.filter(|_| voice.phase != VoicePhase::Idle) else {
			self.end_active_call();
			return;
		};
		let muted = voice.mic_off();
		let label = normalize_label(label);
		let handle = if handle.trim().is_empty() { label.clone() } else { handle.trim().into() };
		let server_name =
			if server_name.trim().is_empty() { label.clone() } else { server_name.trim().into() };

		let start_new = self.state.borrow().active.is_none();
		if start_new {
			self.start_call(conn, handle, label, server_name, muted, connected);
			return;
		}

		let mut send_mute: Option<(Retained<NSUUID>, bool)> = None;
		let mut send_update: Option<(Retained<NSUUID>, String, String)> = None;
		let mut mark_connected: Option<Retained<NSUUID>> = None;

		{
			let mut st = self.state.borrow_mut();
			if let Some(active) = st.active.as_mut() {
				if active.connection != conn {
					active.connection = conn;
					active.handle = handle.clone();
					active.server_name = server_name.clone();
					active.server_connected = connected;
				}
				if connected && !active.server_connected {
					active.server_connected = true;
				}
				if active.server_connected
					&& active.started_in_callkit
					&& !active.connected_reported
				{
					active.connected_reported = true;
					mark_connected = Some(active.uuid.clone());
				}
				if !server_name.is_empty() {
					active.server_name = server_name;
				}
				if active.label != label || active.handle != handle {
					active.label = label.clone();
					active.handle = handle.clone();
					send_update = Some((active.uuid.clone(), handle, label));
				}
				if active.muted != muted {
					active.muted = muted;
					if active.started_in_callkit {
						send_mute = Some((active.uuid.clone(), muted));
					}
				}
			}
		}

		if let Some((uuid, handle, label)) = send_update {
			unsafe {
				let update = make_call_update(&handle, &label);
				self.provider.reportCallWithUUID_updated(&uuid, &update);
			}
		}
		if let Some(uuid) = mark_connected {
			unsafe {
				self.provider.reportOutgoingCallWithUUID_connectedAtDate(&uuid, None);
			}
		}
		if let Some((uuid, muted)) = send_mute {
			self.request_mute(&uuid, muted);
		}
	}

	/// Update CallKit when the voice connection's link status changes.
	pub(crate) fn on_status(&self, connection: ConnectionId, status: &ConnectionStatus) {
		match status {
			ConnectionStatus::Connected => {
				let report = {
					let mut st = self.state.borrow_mut();
					st.active.as_mut().and_then(|active| {
						if active.connection != connection {
							return None;
						}
						active.server_connected = true;
						if active.started_in_callkit && !active.connected_reported {
							active.connected_reported = true;
							Some(active.uuid.clone())
						} else {
							None
						}
					})
				};
				if let Some(uuid) = report {
					tracing::info!("CallKit reporting outgoing call connected");
					unsafe {
						self.provider.reportOutgoingCallWithUUID_connectedAtDate(&uuid, None);
					}
				}
			}
			ConnectionStatus::Disconnected | ConnectionStatus::Failed { .. } => {
				let matches =
					self.state.borrow().active.as_ref().is_some_and(|a| a.connection == connection);
				if matches {
					self.end_active_call();
				}
			}
			ConnectionStatus::Connecting | ConnectionStatus::Reconnecting { .. } => {}
		}
	}

	/// Update the displayed name in CarPlay / Lock Screen (channel, server, or active
	/// talker) while keeping the stable server address in `CXHandle`.
	pub(crate) fn on_metadata(
		&self,
		connection: ConnectionId,
		label: String,
		server_name: Option<String>,
	) {
		let label = normalize_label(label);
		let update_info = {
			let mut st = self.state.borrow_mut();
			st.active.as_mut().and_then(|active| {
				if active.connection != connection {
					return None;
				}
				if let Some(srv) = server_name.filter(|s| !s.trim().is_empty()) {
					active.server_name = srv.trim().to_string();
				}
				if active.label == label {
					return None;
				}
				active.label = label.clone();
				Some((active.uuid.clone(), active.handle.clone()))
			})
		};
		if let Some((uuid, handle)) = update_info {
			tracing::debug!(%label, "CallKit updating call display name");
			unsafe {
				let update = make_call_update(&handle, &label);
				self.provider.reportCallWithUUID_updated(&uuid, &update);
			}
		}
	}

	/// Push the current mute flag to CallKit (used after `performStartCallAction:` if the
	/// user was already muted before the call started).
	pub(crate) fn push_mute(&self, muted: bool) {
		let uuid = self.state.borrow().active.as_ref().map(|a| a.uuid.clone());
		if let Some(uuid) = uuid {
			self.request_mute(&uuid, muted);
		}
	}

	/// Fallback when a local `CXEndCallAction` transaction failed before CallKit started
	/// the call.
	pub(crate) fn report_ended_fallback(&self, uuid_str: &str) {
		self.state.borrow_mut().ending_locally.remove(uuid_str);
		let ns = NSString::from_str(uuid_str);
		if let Some(uuid) = NSUUID::initWithUUIDString(NSUUID::alloc(), &ns) {
			unsafe {
				self.provider.reportCallWithUUID_endedAtDate_reason(
					&uuid,
					None,
					CXCallEndedReason::RemoteEnded,
				);
			}
		}
	}

	fn start_call(
		&self,
		connection: ConnectionId,
		handle: String,
		label: String,
		server_name: String,
		muted: bool,
		connected: bool,
	) {
		let uuid = NSUUID::new();
		let uuid_str = uuid.UUIDString().to_string();
		tracing::info!(
			uuid = %uuid_str,
			handle = %handle,
			label = %label,
			muted,
			connected,
			"CallKit starting call"
		);
		{
			let mut st = self.state.borrow_mut();
			st.active = Some(ActiveCall {
				uuid: uuid.clone(),
				uuid_str,
				connection,
				handle: handle.clone(),
				server_name,
				label,
				muted,
				held: false,
				started_in_callkit: false,
				server_connected: connected,
				connected_reported: false,
			});
		}
		unsafe {
			let cx_handle = CXHandle::initWithType_value(
				CXHandle::alloc(),
				CXHandleType::Generic,
				&NSString::from_str(&handle),
			);
			let action = CXStartCallAction::initWithCallUUID_handle(
				CXStartCallAction::alloc(),
				&uuid,
				&cx_handle,
			);
			action.setVideo(false);
			let block = block2::RcBlock::new(move |err: *mut NSError| {
				if !err.is_null() {
					let desc = (&*err).localizedDescription().to_string();
					tracing::warn!(action = "start", error = %desc, "CallKit transaction failed");
					let _ = slint::invoke_from_event_loop(|| {
						crate::with_ui(|ui| ui.callkit_start_failed());
					});
				} else {
					tracing::debug!(action = "start", "CallKit transaction succeeded");
				}
			});
			self.controller.requestTransactionWithAction_completion(&action, &block);
		}
	}

	fn end_active_call(&self) {
		let ended = {
			let mut st = self.state.borrow_mut();
			let Some(active) = st.active.take() else { return };
			st.ending_locally.insert(active.uuid_str.clone());
			active
		};
		tracing::info!(uuid = %ended.uuid_str, "CallKit ending active call");
		unsafe {
			// Restore the clean server name right before ending so Phone / CarPlay Recents
			// records the server name rather than whoever spoke last.
			if !ended.server_name.is_empty() && ended.label != ended.server_name {
				let update = make_call_update(&ended.handle, &ended.server_name);
				self.provider.reportCallWithUUID_updated(&ended.uuid, &update);
			}
			let action = CXEndCallAction::initWithCallUUID(CXEndCallAction::alloc(), &ended.uuid);
			let fallback_uuid = ended.uuid_str.clone();
			let block = block2::RcBlock::new(move |err: *mut NSError| {
				if !err.is_null() {
					let desc = (&*err).localizedDescription().to_string();
					tracing::warn!(
						uuid = %fallback_uuid,
						error = %desc,
						"CallKit end transaction failed, reporting RemoteEnded fallback"
					);
					let u = fallback_uuid.clone();
					let _ = slint::invoke_from_event_loop(move || {
						crate::with_ui(|ui| ui.callkit_end_fallback(&u));
					});
				}
			});
			self.controller.requestTransactionWithAction_completion(&action, &block);
		}
	}

	fn request_mute(&self, uuid: &NSUUID, muted: bool) {
		unsafe {
			let action = CXSetMutedCallAction::initWithCallUUID_muted(
				CXSetMutedCallAction::alloc(),
				uuid,
				muted,
			);
			let what = if muted { "mute" } else { "unmute" };
			let block = block2::RcBlock::new(move |err: *mut NSError| {
				if !err.is_null() {
					let desc = (&*err).localizedDescription().to_string();
					tracing::warn!(action = what, error = %desc, "CallKit transaction failed");
				} else {
					tracing::debug!(action = what, "CallKit transaction succeeded");
				}
			});
			self.controller.requestTransactionWithAction_completion(&action, &block);
		}
	}
}

impl Drop for CallKit {
	fn drop(&mut self) {
		unsafe {
			self.provider.invalidate();
		}
	}
}

fn normalize_label(label: String) -> String {
	let trimmed = label.trim();
	if trimmed.is_empty() { "Teas".into() } else { trimmed.to_string() }
}

/// Configure `AVAudioSession` for voice chat without calling `setActive(true)`;
/// CallKit activates the session itself and notifies `didActivateAudioSession:`.
fn configure_audio_session() {
	unsafe {
		let session = AVAudioSession::sharedInstance();
		let (Some(category), Some(mode)) =
			(AVAudioSessionCategoryPlayAndRecord, AVAudioSessionModeVoiceChat)
		else {
			return;
		};
		if let Err(e) = session.setCategory_mode_options_error(
			category,
			mode,
			AVAudioSessionCategoryOptions::DefaultToSpeaker
				| AVAudioSessionCategoryOptions::AllowBluetoothHFP,
		) {
			tracing::warn!(?e, "CallKit: cannot set AVAudioSession category/mode");
		}
		if let Err(e) = session.setPreferredSampleRate_error(teas_audio::SAMPLE_RATE as f64) {
			tracing::warn!(?e, "CallKit: cannot prefer 48 kHz");
		}
	}
}

unsafe fn make_call_update(handle_value: &str, display_name: &str) -> Retained<CXCallUpdate> {
	unsafe {
		let handle = CXHandle::initWithType_value(
			CXHandle::alloc(),
			CXHandleType::Generic,
			&NSString::from_str(handle_value),
		);
		let update = CXCallUpdate::new();
		update.setRemoteHandle(Some(&handle));
		update.setLocalizedCallerName(Some(&NSString::from_str(display_name)));
		update.setSupportsHolding(true);
		update.setSupportsGrouping(false);
		update.setSupportsUngrouping(false);
		update.setSupportsDTMF(false);
		update.setHasVideo(false);
		update
	}
}
