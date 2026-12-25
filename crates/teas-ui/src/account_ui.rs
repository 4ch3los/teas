//! The myTeamSpeak account as the window shows it: signing in and out in settings, and the
//! sync state on the start screen. Signing in and syncing talk to the network and the
//! keychain, so they run on worker threads (`Ui::store_in_background`).

use teas_client::{AccountError, SyncReport};

use crate::{AccountState, AppWindow, Ui};

/// What the window shows about the account besides the settings: whether work is running
/// and how the last attempt went.
#[derive(Clone, Debug, Default)]
pub(crate) struct AccountView {
	pub busy: bool,
	/// The last sync's result this session, or why signing in or syncing failed.
	pub message: Option<String>,
	pub failed: bool,
	/// Last e-mail tried in the native iOS sign-in sheet, so a failed attempt stays filled in.
	pub last_email: String,
}

impl Ui {
	pub(crate) fn connect_account_callbacks(&self, w: &AppWindow) {
		w.set_native_account_sign_in(cfg!(target_os = "ios"));
		w.on_account_sign_in(|email, password| {
			crate::with_ui(|ui| ui.account_sign_in(email.trim().to_string(), password.to_string()));
		});
		w.on_account_sign_in_native(|| {
			#[cfg(target_os = "ios")]
			crate::with_ui(|ui| {
				if let Some(w) = ui.window() {
					let email = ui.account_view.borrow().last_email.clone();
					crate::ios::present_myteamspeak_sign_in(&w, email);
				}
			});
		});
		w.on_account_sync(|| crate::with_ui(|ui| ui.account_sync()));
		w.on_account_sign_out(|| crate::with_ui(|ui| ui.account_sign_out()));
		w.on_account_sync_on_start(|on| {
			crate::with_ui(|ui| {
				let mut settings = ui.settings.borrow().clone();
				settings.account.sync_on_start = on;
				ui.save_settings(settings);
				ui.refresh_account();
			});
		});
	}

	/// Live mode start-up: show the account and sync if it asks for that.
	pub(crate) fn init_account(&self) {
		self.refresh_account();
		let account = self.settings.borrow().account.clone();
		if account.signed_in() && account.sync_on_start {
			self.account_sync();
		}
	}

	/// Show the account in settings and on the start screen.
	pub(crate) fn refresh_account(&self) {
		let Some(w) = self.window() else { return };
		let settings = self.settings.borrow().account.clone();
		let view = self.account_view.borrow().clone();
		let status = match (&view.message, settings.last_sync) {
			(Some(m), _) => m.clone(),
			(None, Some(at)) if settings.signed_in() => {
				format!("Last synced {}", ago(at, now_ms()))
			}
			_ => String::new(),
		};
		w.set_account(AccountState {
			signed_in: settings.signed_in(),
			email: settings.email.into(),
			username: settings.username.into(),
			status: status.into(),
			failed: view.failed,
			busy: view.busy,
			sync_on_start: settings.sync_on_start,
		});
	}

	fn set_account_view(&self, f: impl FnOnce(&mut AccountView)) {
		f(&mut self.account_view.borrow_mut());
		self.refresh_account();
	}

	pub(crate) fn account_sign_in(&self, email: String, password: String) {
		if self.account_view.borrow().busy || email.is_empty() || password.is_empty() {
			return;
		}
		self.set_account_view(|v| {
			v.busy = true;
			v.message = Some("Signing in…".into());
			v.failed = false;
			v.last_email = email.clone();
		});
		let mail = email.clone();
		self.store_in_background(
			move |s| s.account.sign_in_blocking(&mail, &password),
			move |ui, result| match result {
				Ok(info) => {
					let mut settings = ui.settings.borrow().clone();
					settings.account.email = email;
					settings.account.username = info.username;
					settings.account.last_sync = None;
					ui.save_settings(settings);
					ui.account_view.borrow_mut().busy = false;
					ui.account_sync();
				}
				Err(e) => {
					tracing::warn!(%e, "cannot sign in to myTeamSpeak");
					ui.set_account_view(|v| {
						v.busy = false;
						v.message = Some(format!("Could not sign in: {e}"));
						v.failed = true;
					});
				}
			},
		);
	}

	pub(crate) fn account_sync(&self) {
		if self.account_view.borrow().busy || !self.settings.borrow().account.signed_in() {
			return;
		}
		self.set_account_view(|v| {
			v.busy = true;
			v.failed = false;
			v.message = Some("Syncing…".into());
		});
		self.store_in_background(
			|s| s.account.sync_blocking(),
			|ui, result| {
				match result {
					Ok(report) => ui.account_synced(&report),
					Err(AccountError::NotSignedIn) => {
						// The keychain lost the account (or it was signed out elsewhere).
						let mut settings = ui.settings.borrow().clone();
						settings.account.email.clear();
						settings.account.username.clear();
						settings.account.last_sync = None;
						ui.save_settings(settings);
						ui.set_account_view(|v| {
							v.busy = false;
							v.message = Some("Signed out: sign in again to sync.".into());
							v.failed = true;
						});
					}
					Err(e) => {
						tracing::warn!(%e, "cannot sync with myTeamSpeak");
						ui.set_account_view(|v| {
							v.busy = false;
							v.message = Some(format!("Sync failed: {e}"));
							v.failed = true;
						});
					}
				}
				ui.refresh_start();
				ui.refresh_identities();
			},
		);
	}

	fn account_synced(&self, report: &SyncReport) {
		tracing::info!(summary = report.summary(), "synced with myTeamSpeak");
		let mut settings = self.settings.borrow().clone();
		settings.account.last_sync = Some(now_ms());
		if !report.username.is_empty() {
			settings.account.username = report.username.clone();
		}
		// The account's default identity becomes Teas's, unless one was chosen here.
		if settings.default_identity.is_none()
			&& let Some(id) = report.default_identity
		{
			settings.default_identity = Some(id.0);
		}
		self.save_settings(settings);
		self.set_account_view(|v| {
			v.busy = false;
			v.failed = false;
			v.message = Some(format!("Synced just now: {}", report.summary()));
		});
		// New bookmarks may have passwords.
		self.load_password_flags();
	}

	fn account_sign_out(&self) {
		if self.account_view.borrow().busy {
			return;
		}
		self.set_account_view(|v| v.busy = true);
		self.store_in_background(
			|s| s.account.sign_out(),
			|ui, result| {
				if let Err(e) = &result {
					tracing::warn!(%e, "cannot sign out of myTeamSpeak");
				}
				let mut settings = ui.settings.borrow().clone();
				settings.account.email.clear();
				settings.account.username.clear();
				settings.account.last_sync = None;
				ui.save_settings(settings);
				ui.set_account_view(|v| {
					*v = AccountView::default();
					if let Err(e) = result {
						v.message =
							Some(format!("Could not remove the account from the keychain: {e}"));
						v.failed = true;
					}
				});
				ui.refresh_start();
				ui.refresh_identities();
			},
		);
	}

	/// Keep `settings` here and on disk.
	fn save_settings(&self, settings: teas_store::Settings) {
		self.with_store(|s| s.save_settings(&settings));
		*self.settings.borrow_mut() = settings;
	}
}

pub(crate) fn now_ms() -> i64 {
	std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map_or(0, |d| d.as_millis() as i64)
}

/// "just now", "5 minutes ago", "3 hours ago", "2 days ago".
pub(crate) fn ago(then_ms: i64, now_ms: i64) -> String {
	let minutes = (now_ms - then_ms).max(0) / 60_000;
	let unit = |n: i64, one: &str| format!("{n} {one}{} ago", if n == 1 { "" } else { "s" });
	match minutes {
		0 => "just now".into(),
		m if m < 60 => unit(m, "minute"),
		m if m < 60 * 24 => unit(m / 60, "hour"),
		m => unit(m / (60 * 24), "day"),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn relative_times() {
		let now = 1_000_000_000_000;
		assert_eq!(ago(now - 10_000, now), "just now");
		assert_eq!(ago(now - 60_000, now), "1 minute ago");
		assert_eq!(ago(now - 5 * 60_000, now), "5 minutes ago");
		assert_eq!(ago(now - 3 * 3_600_000, now), "3 hours ago");
		assert_eq!(ago(now - 49 * 3_600_000, now), "2 days ago");
		assert_eq!(ago(now + 5_000, now), "just now");
	}
}
