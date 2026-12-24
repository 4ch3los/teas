//! Desktop auto-updater UI: background check on start, Settings → General controls,
//! dismissible update banner, download progress, and clean disconnect + relaunch.

use std::time::{Duration, Instant};

use slint::{SharedString, Timer};
use teas_client::Action;
use teas_client::update::{self, CurrentBuild, UpdateError, UpdateInfo};

use crate::{AppWindow, Backend, Ui, UpdateState, open_url, with_ui};

/// Live updater state kept on the UI thread.
#[derive(Default)]
pub(crate) struct UpdateView {
	pub available: Option<UpdateInfo>,
	pub dismissed: bool,
	pub busy: bool,
	pub status: String,
	pub failed: bool,
	/// 0.0..=1.0 while downloading, negative otherwise.
	pub progress: f32,
	/// Bumped whenever channel changes or a new check starts so stale results are ignored.
	generation: u64,
}

impl Ui {
	pub(crate) fn connect_update_callbacks(&self, w: &AppWindow) {
		w.on_update_check(|| with_ui(|ui| ui.check_for_updates(false)));
		w.on_update_install(|| with_ui(|ui| ui.install_update()));
		w.on_update_dismiss(|| with_ui(|ui| ui.dismiss_update_banner()));
		w.on_update_open_release(|| with_ui(|ui| ui.open_update_release()));
	}

	/// Live mode start-up: push initial state and schedule a silent background check if on.
	pub(crate) fn init_updates(&self) {
		self.refresh_update_state();
		if !update::is_supported() || !self.settings.borrow().updates.check_on_start {
			return;
		}
		Timer::single_shot(Duration::from_secs(3), || {
			with_ui(|ui| ui.check_for_updates(true));
		});
	}

	/// Channel changed in Settings: drop the old result and check the new channel.
	pub(crate) fn on_update_channel_changed(&self) {
		{
			let mut v = self.update.borrow_mut();
			if v.busy {
				return;
			}
			v.available = None;
			v.dismissed = false;
			v.status.clear();
			v.failed = false;
			v.progress = -1.0;
		}
		self.refresh_update_state();
		if update::is_supported() {
			self.check_for_updates(false);
		}
	}

	pub(crate) fn refresh_update_state(&self) {
		let Some(w) = self.window() else { return };
		let v = self.update.borrow();
		let supported = update::is_supported() && cfg!(feature = "desktop");
		let available = v.available.as_ref();
		let show_banner =
			supported && !v.dismissed && (available.is_some() || (v.busy && v.progress >= 0.0));
		w.set_update(UpdateState {
			available: available.is_some(),
			show_banner,
			version: available.map(|u| SharedString::from(u.version.as_str())).unwrap_or_default(),
			status: v.status.as_str().into(),
			failed: v.failed,
			busy: v.busy,
			progress: v.progress,
			has_link: available.is_some_and(|u| !u.html_url.is_empty()),
			supported,
		});
	}

	fn update_runtime(&self) -> Option<tokio::runtime::Handle> {
		match &*self.backend.borrow() {
			Backend::Live { _runtime, .. } => Some(_runtime.handle().clone()),
			Backend::Demo { .. } => None,
		}
	}

	pub(crate) fn check_for_updates(&self, silent: bool) {
		if !update::is_supported() || !cfg!(feature = "desktop") {
			return;
		}
		let Some(runtime) = self.update_runtime() else { return };
		let generation = {
			let mut v = self.update.borrow_mut();
			if v.busy {
				return;
			}
			v.generation += 1;
			v.busy = true;
			v.progress = -1.0;
			if !silent {
				v.failed = false;
				v.status = "Checking for updates…".into();
			}
			v.generation
		};
		self.refresh_update_state();

		let channel = self.settings.borrow().updates.channel;
		let current =
			CurrentBuild { version: crate::VERSION.to_string(), commit: crate::COMMIT.to_string() };
		let repo = crate::UPDATE_REPO.to_string();

		runtime.spawn(async move {
			let result = update::check(&repo, channel, &current).await;
			let _ = slint::invoke_from_event_loop(move || {
				with_ui(|ui| ui.on_update_checked(generation, silent, result));
			});
		});
	}

	fn on_update_checked(
		&self,
		generation: u64,
		silent: bool,
		result: Result<Option<UpdateInfo>, UpdateError>,
	) {
		{
			let mut v = self.update.borrow_mut();
			if v.generation != generation {
				return;
			}
			v.busy = false;
			v.progress = -1.0;
			match result {
				Ok(Some(info)) => {
					v.failed = false;
					v.dismissed = false;
					v.status = format!("Teas {} is available.", info.version);
					v.available = Some(info);
				}
				Ok(None) => {
					v.available = None;
					v.failed = false;
					if !silent {
						v.status = "Teas is up to date.".into();
					}
				}
				Err(e) => {
					if silent {
						tracing::debug!(%e, "background update check failed");
					} else {
						tracing::warn!(%e, "update check failed");
						v.failed = true;
						v.status = e.to_string();
					}
				}
			}
		}
		self.refresh_update_state();
	}

	pub(crate) fn install_update(&self) {
		let Some(runtime) = self.update_runtime() else { return };
		let (info, generation) = {
			let mut v = self.update.borrow_mut();
			if v.busy {
				return;
			}
			let Some(info) = v.available.clone() else { return };
			let staging = match update::staging_dir(info.kind) {
				Ok(dir) => dir,
				Err(e) => {
					v.failed = true;
					v.status = e.to_string();
					drop(v);
					self.refresh_update_state();
					return;
				}
			};
			v.generation += 1;
			v.busy = true;
			v.failed = false;
			v.dismissed = false;
			v.progress = 0.0;
			v.status = format!("Downloading Teas {}…", info.version);
			((info, staging), v.generation)
		};
		self.refresh_update_state();

		let (info, staging) = info;
		runtime.spawn(async move {
			let mut last_tick = Instant::now() - Duration::from_secs(1);
			let downloaded = update::download_and_verify(&info, &staging, |done, total| {
				let now = Instant::now();
				if now.duration_since(last_tick) < Duration::from_millis(100) && done < total {
					return;
				}
				last_tick = now;
				let frac =
					if total > 0 { (done as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };
				let label = if total > 0 {
					format!("Downloading update… {} %", (frac * 100.0).round() as u32)
				} else {
					format!("Downloading update… {}", crate::files_ui::size_text(done))
				};
				let _ = slint::invoke_from_event_loop(move || {
					with_ui(|ui| {
						let mut v = ui.update.borrow_mut();
						if v.generation != generation {
							return;
						}
						v.progress = frac;
						v.status = label;
						drop(v);
						ui.refresh_update_state();
					});
				});
			})
			.await;

			let downloaded = match downloaded {
				Ok(path) => path,
				Err(e) => {
					let _ = slint::invoke_from_event_loop(move || {
						with_ui(|ui| ui.on_update_failed(generation, e));
					});
					return;
				}
			};

			let _ = slint::invoke_from_event_loop(move || {
				with_ui(|ui| {
					let mut v = ui.update.borrow_mut();
					if v.generation != generation {
						return;
					}
					v.progress = -1.0;
					v.status = "Installing update…".into();
					drop(v);
					ui.refresh_update_state();
				});
			});

			let installed = tokio::task::spawn_blocking(move || {
				update::install_and_relaunch(&info, &downloaded)
			})
			.await
			.unwrap_or_else(|e| Err(UpdateError::Install(e.to_string())));

			let _ = slint::invoke_from_event_loop(move || {
				with_ui(|ui| match installed {
					Ok(_) => ui.quit_for_update(),
					Err(e) => ui.on_update_failed(generation, e),
				});
			});
		});
	}

	fn on_update_failed(&self, generation: u64, err: UpdateError) {
		tracing::warn!(%err, "update install failed");
		{
			let mut v = self.update.borrow_mut();
			if v.generation != generation {
				return;
			}
			v.busy = false;
			v.progress = -1.0;
			v.failed = true;
			v.status = err.to_string();
		}
		self.refresh_update_state();
	}

	fn quit_for_update(&self) {
		if let Backend::Live { client, .. } = &*self.backend.borrow() {
			for tab in self.tabs.borrow().iter() {
				client.dispatch(Action::Disconnect { connection: tab.id, message: None });
			}
		}
		self.flush_user_audio();
		let _ = slint::quit_event_loop();
	}

	fn dismiss_update_banner(&self) {
		{
			let mut v = self.update.borrow_mut();
			if v.busy {
				return;
			}
			v.dismissed = true;
		}
		self.refresh_update_state();
	}

	fn open_update_release(&self) {
		let url = self.update.borrow().available.as_ref().map(|u| u.html_url.clone());
		if let Some(url) = url.filter(|u| !u.is_empty()) {
			open_url(&url);
		}
	}
}
