//! The identity manager in settings: create, rename, set the nickname and default, raise the
//! level, export, delete, and import from the official TeamSpeak client, files or pasted
//! text.

use std::rc::Rc;

use slint::{Model, ModelRc, SharedString, VecModel};
use teas_client::teamspeak::{self, FoundIdentity};
use teas_client::{Identities, IdentityError, ImportCandidate};
use teas_store::IdentityId;

use crate::{ImportItem, Ui, start};

impl Ui {
	/// Fill the identity list in settings and the bookmark editor's choices.
	pub(crate) fn refresh_identities(&self) {
		let Some(w) = self.window() else { return };
		let raising = self.raising.borrow().clone();
		let Some(items) = self.with_store(|s| s.identity_items(&|id| raising.get(&id).copied()))
		else {
			return;
		};
		let default_name = items.iter().find(|i| i.is_default).map(|i| i.name.clone());
		let mut choices = vec![SharedString::from(match &default_name {
			Some(n) => format!("Default ({n})"),
			None => "Default".to_string(),
		})];
		let mut ids = vec![-1];
		for i in &items {
			choices.push(i.name.clone());
			ids.push(i.id);
		}
		w.set_identities(ModelRc::new(VecModel::from(items)));
		w.set_identity_choices(ModelRc::new(VecModel::from(choices)));
		w.set_identity_ids(ModelRc::new(VecModel::from(ids)));
	}

	/// Store the levels of identities saved before levels were kept in the database. Their
	/// keys are read on a worker thread: the keychain may ask the user for each.
	pub(crate) fn fill_identity_levels(&self) {
		let Some(identities) = self.with_store(|s| s.identities.clone()) else { return };
		let unknown = identities.list().is_ok_and(|l| l.iter().any(|i| i.level.is_none()));
		if !unknown {
			return;
		}
		std::thread::Builder::new()
			.name("identity-levels".into())
			.spawn(move || match identities.fill_levels() {
				Ok(0) => {}
				Ok(_) => {
					let _ = slint::invoke_from_event_loop(|| {
						crate::with_ui(|ui| ui.refresh_identities());
					});
				}
				Err(e) => tracing::warn!(%e, "cannot read the identities' levels"),
			})
			.expect("spawn a thread");
	}

	/// Point the bookmark editor's identity choice at `identity_id` (-1 for the default).
	pub(crate) fn select_draft_identity(&self, identity_id: i32) {
		let Some(w) = self.window() else { return };
		let index = w.get_identity_ids().iter().position(|i| i == identity_id && i > 0);
		w.set_draft_identity_index(index.unwrap_or(0) as i32);
	}

	/// Run `work` on a worker thread, then `done` on the UI thread. Everything that touches
	/// keys goes through here: the keychain can wait for the user (a permission prompt, a
	/// locked keychain), and the window must not freeze meanwhile. Settings show a note
	/// while work is running.
	fn in_background<T: Send + 'static>(
		&self,
		work: impl FnOnce(&Identities) -> T + Send + 'static,
		done: impl FnOnce(&Ui, T) + Send + 'static,
	) {
		if self.with_store(|_| ()).is_none() {
			return;
		}
		self.identity_jobs.set(self.identity_jobs.get() + 1);
		if let Some(w) = self.window() {
			w.set_identity_busy(true);
		}
		self.store_in_background(
			move |s| work(&s.identities),
			|ui, result| {
				let left = ui.identity_jobs.get().saturating_sub(1);
				ui.identity_jobs.set(left);
				if let Some(w) = ui.window() {
					w.set_identity_busy(left > 0);
				}
				done(ui, result);
			},
		);
	}

	fn identity_create(&self) {
		self.in_background(
			|ids| {
				let taken: Vec<String> = ids.list()?.into_iter().map(|i| i.name).collect();
				ids.create(&start::unique_name("New identity", &taken))
			},
			|ui, result| {
				if let Err(e) = result {
					tracing::warn!(%e, "cannot create an identity");
				}
				ui.refresh_identities();
			},
		);
	}

	fn identity_save(&self, id: i32, name: &str, nickname: &str) {
		let id = IdentityId(i64::from(id));
		let result = self.with_store(|s| -> Result<(), IdentityError> {
			let name = name.trim();
			if !name.is_empty() && s.identities.get(id)?.name != name {
				s.identities.rename(id, name)?;
			}
			s.identities.set_nickname(id, nickname)
		});
		if let Some(Err(e)) = result {
			tracing::warn!(%e, "cannot save the identity");
		}
		self.refresh_identities();
	}

	fn identity_default(&self, id: i32) {
		let mut settings = self.settings.borrow().clone();
		settings.default_identity = Some(i64::from(id));
		self.with_store(|s| s.save_settings(&settings));
		*self.settings.borrow_mut() = settings;
		self.refresh_identities();
	}

	/// Raise the level on a worker thread; the list shows it meanwhile.
	fn identity_raise(&self, id: i32, level: i32) {
		let id = IdentityId(i64::from(id));
		let Ok(level) = u8::try_from(level) else { return };
		if self.raising.borrow().contains_key(&id) {
			return;
		}
		let Some(identities) = self.with_store(|s| s.identities.clone()) else { return };
		self.raising.borrow_mut().insert(id, level);
		self.refresh_identities();
		std::thread::Builder::new()
			.name("identity-level".into())
			.spawn(move || {
				let result = identities.raise_level(id, level);
				let _ = slint::invoke_from_event_loop(move || {
					crate::with_ui(|ui| {
						ui.raising.borrow_mut().remove(&id);
						if let Err(e) = result {
							tracing::warn!(%e, "cannot raise the security level");
						}
						ui.refresh_identities();
					});
				});
			})
			.expect("spawn a thread");
	}

	fn identity_export(&self, id: i32) {
		let id = IdentityId(i64::from(id));
		self.in_background(
			move |ids| Ok::<_, IdentityError>((ids.get(id)?, ids.export_teamspeak(id)?)),
			|ui, result| {
				let Some(w) = ui.window() else { return };
				match result {
					Ok((info, text)) => {
						w.set_export_id(info.id.0 as i32);
						w.set_export_name(info.name.into());
						w.set_export_text(text.into());
						w.set_export_message(SharedString::new());
						w.set_exporting(true);
					}
					Err(e) => tracing::warn!(%e, "cannot export the identity"),
				}
			},
		);
	}

	fn identity_delete(&self, id: i32) {
		let id = IdentityId(i64::from(id));
		self.in_background(
			move |ids| ids.delete(id),
			move |ui, result| {
				if let Err(e) = result {
					tracing::warn!(%e, "cannot delete the identity");
				}
				if ui.settings.borrow().default_identity == Some(id.0) {
					let mut settings = ui.settings.borrow().clone();
					settings.default_identity = None;
					ui.with_store(|s| s.save_settings(&settings));
					*ui.settings.borrow_mut() = settings;
				}
				ui.refresh_identities();
			},
		);
	}

	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	fn export_save(&self, id: i32) {
		let Some(w) = self.window() else { return };
		// The sheet already holds the text; reading the key again could wait on the keychain.
		if w.get_export_id() != id {
			return;
		}
		let text = w.get_export_text().to_string();
		let name = w.get_export_name().to_string();
		let file_name: String = name
			.chars()
			.map(|c| if c.is_alphanumeric() || " -_()".contains(c) { c } else { '_' })
			.collect();
		let Some(path) = rfd::FileDialog::new()
			.set_title("Save identity")
			.set_file_name(format!("{}.ini", file_name.trim()))
			.add_filter("TeamSpeak identity", &["ini"])
			.save_file()
		else {
			return;
		};
		let message = match write_private(&path, &text) {
			Ok(()) => format!("Saved to {}.", path.display()),
			Err(e) => format!("Cannot save: {e}"),
		};
		w.set_export_message(message.into());
	}

	#[cfg(not(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	)))]
	fn export_save(&self, _id: i32) {}

	// ---- Import -----------------------------------------------------------------------

	fn import_open(&self) {
		let Some(w) = self.window() else { return };
		self.show_candidates(Vec::new(), String::new(), false);
		w.set_importing(true);
		if w.get_can_pick_files() {
			// Reading the client's files only; nothing is saved until confirmed.
			self.import_teamspeak();
		}
	}

	fn import_teamspeak(&self) {
		let (found, errors) = teamspeak::find_installed();
		for e in &errors {
			tracing::warn!(%e, "cannot read the TeamSpeak client's identities");
		}
		if found.is_empty() {
			let message = match errors.first() {
				Some(e) => format!("{e}"),
				None => "No TeamSpeak 3 identities found on this computer. Choose an exported \
					file or paste a key."
					.to_string(),
			};
			self.show_candidates(Vec::new(), message, !errors.is_empty());
			return;
		}
		self.scan(&found, "the TeamSpeak 3 client");
	}

	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	fn import_file(&self) {
		let mut dialog = rfd::FileDialog::new()
			.set_title("Import identities")
			.add_filter("TeamSpeak identities", &["ini", "db", "conf", "txt"])
			.add_filter("All files", &["*"]);
		if let Some(dir) = teamspeak::known_locations().first().and_then(|p| p.parent())
			&& dir.is_dir()
		{
			dialog = dialog.set_directory(dir);
		}
		let Some(path) = dialog.pick_file() else { return };
		match teamspeak::read_file(&path) {
			Ok(found) => {
				let label = path.file_name().map_or_else(
					|| path.display().to_string(),
					|n| n.to_string_lossy().into_owned(),
				);
				self.scan(&found, &label);
			}
			Err(e) => self.show_candidates(Vec::new(), e.to_string(), true),
		}
	}

	#[cfg(not(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	)))]
	fn import_file(&self) {}

	fn import_text(&self, text: &str) {
		self.scan(&teamspeak::parse_text(text), "the pasted text");
	}

	/// Check what was found and offer it, the new ones selected.
	fn scan(&self, found: &[FoundIdentity], source: &str) {
		let result = self.with_store(|s| s.identities.candidates(found));
		let (candidates, invalid) = match result {
			Some(Ok(r)) => r,
			Some(Err(e)) => {
				self.show_candidates(Vec::new(), e.to_string(), true);
				return;
			}
			None => return,
		};
		let saved = candidates.iter().filter(|c| c.existing.is_some()).count();
		let mut message = match candidates.len() {
			0 => format!("No identities in {source}."),
			1 => format!("Found 1 identity in {source}."),
			n => format!("Found {n} identities in {source}."),
		};
		if saved > 0 && saved == candidates.len() {
			message.push_str(" All are saved already.");
		} else if saved > 0 {
			message.push_str(&format!(" {saved} saved already."));
		}
		if invalid > 0 {
			message.push_str(&format!(" {invalid} could not be read."));
		}
		let is_error = candidates.is_empty();
		self.show_candidates(candidates, message, is_error);
	}

	fn show_candidates(&self, candidates: Vec<ImportCandidate>, message: String, is_error: bool) {
		let Some(w) = self.window() else { return };
		let items: Vec<ImportItem> = candidates
			.iter()
			.map(|c| ImportItem {
				name: c.name.as_str().into(),
				nickname: c.nickname.as_str().into(),
				uid: c.uid.as_str().into(),
				level: i32::from(c.level),
				existing: c.existing.as_deref().unwrap_or_default().into(),
				default_there: c.default,
				selected: c.existing.is_none(),
			})
			.collect();
		let model = Rc::new(VecModel::from(items));
		w.set_import_items(ModelRc::from(model.clone()));
		*self.import.borrow_mut() = (candidates, model);
		w.set_import_message(message.into());
		w.set_import_message_is_error(is_error);
		self.count_import();
	}

	fn import_toggle(&self, index: i32, on: bool) {
		let import = self.import.borrow();
		if let Some(mut item) = import.1.row_data(index as usize) {
			item.selected = on && item.existing.is_empty();
			import.1.set_row_data(index as usize, item);
		}
		drop(import);
		self.count_import();
	}

	fn count_import(&self) {
		let Some(w) = self.window() else { return };
		let n = self.import.borrow().1.iter().filter(|i| i.selected).count();
		w.set_import_count(n as i32);
	}

	fn import_confirm(&self) {
		if self.window().is_none_or(|w| w.get_identity_busy()) {
			return;
		}
		let (candidates, model) = self.import.borrow().clone();
		let chosen: Vec<ImportCandidate> = candidates
			.into_iter()
			.zip(model.iter())
			.filter(|(_, item)| item.selected)
			.map(|(c, _)| c)
			.collect();
		self.in_background(
			move |ids| {
				let had_none = ids.list().map(|l| l.is_empty()).unwrap_or(false);
				let results: Vec<_> = chosen
					.into_iter()
					.map(|c| {
						let r = ids.add(&c);
						(c, r)
					})
					.collect();
				(had_none, results)
			},
			|ui, (had_none, results)| {
				let failed: Vec<String> = results
					.iter()
					.filter_map(|(c, r)| r.as_ref().err().map(|e| format!("{}: {e}", c.name)))
					.collect();
				// Starting fresh: keep the TeamSpeak client's default as ours.
				if had_none
					&& let Some(info) =
						results.iter().find(|(c, _)| c.default).and_then(|(_, r)| r.as_ref().ok())
				{
					ui.identity_default(info.id.0 as i32);
				}
				ui.refresh_identities();
				if failed.is_empty() {
					if let Some(w) = ui.window() {
						w.set_importing(false);
					}
				} else {
					ui.show_candidates(
						Vec::new(),
						format!("Some identities were not imported:\n{}", failed.join("\n")),
						true,
					);
				}
			},
		);
	}

	/// Development aid for `TEAS_SNAPSHOT`: show the identities page (`identities`, or
	/// `identity` with the first opened), the import sheet (`import`, or `imported` after
	/// importing all it found), the export sheet of the first identity (`export`), the
	/// myTeamSpeak account page (`account`) or nothing (`start`).
	pub(crate) fn snapshot_open(&self, what: &str) {
		let Some(w) = self.window() else { return };
		if what == "start" {
			return;
		}
		// palette or palette:<query>
		// groups, groups:channel, groups:permissions (of the first server group)
		if let Some(rest) = what.strip_prefix("groups") {
			if rest.contains("channel") {
				w.set_groups_tab(1);
			}
			self.open_groups();
			// Phones open a group only when tapped: open the first.
			if (rest.contains("open") || rest.contains("permissions"))
				&& let Some(first) = w.get_groups().row_data(0)
			{
				self.group_select(first.id);
				w.set_group_open(true);
			}
			if rest.contains("permissions") {
				self.open_group_permissions();
				if rest.contains("all") {
					w.set_perm_show_all(true);
					self.refresh_permissions();
				}
			}
			return;
		}
		// share-chooser: the chooser with made-up screens and windows.
		if what == "share-chooser" {
			self.demo_share_chooser();
			return;
		}
		// watch:<room link> opens the screen viewer on that room.
		if let Some(link) = what.strip_prefix("watch:") {
			self.watch_screen(link);
			return;
		}
		// share: someone else's share and our own, as stream cards.
		if what == "share" {
			let watch = teas_client::screen_share::watch_url(
				"https://screen.example.org/",
				&teas_client::screen_share::room_id("demo", 1),
			);
			self.push_local("Ann", teas_client::screen_share::announcement(&watch));
			self.toggle_screen_share();
			return;
		}
		// finder, finder:<query> (links) or finder-messages:<query>
		if let Some(rest) = what.strip_prefix("finder") {
			let (tab, query) = match rest.strip_prefix("-messages") {
				Some(q) => (1, q.trim_start_matches(':')),
				None => (0, rest.trim_start_matches(':')),
			};
			let finder = slint::ComponentHandle::global::<crate::FinderState>(&w);
			finder.set_query(query.into());
			self.open_finder(tab);
			return;
		}
		if let Some(rest) = what.strip_prefix("palette") {
			self.open_palette();
			let query = rest.trim_start_matches(':');
			w.set_palette_query(query.into());
			self.palette_filter(query);
			return;
		}
		self.open_settings();
		w.set_settings_page(match what {
			"account" => 5,
			"privacy" => 6,
			"notifications" => 3,
			_ => 4,
		});
		match what {
			"import" => self.import_open(),
			// Imports everything the import sheet finds.
			"imported" => {
				self.import_open();
				self.import_confirm();
			}
			"identity" => {
				if let Some(first) = w.get_identities().row_data(0) {
					w.set_identity_open_id(first.id);
				}
			}
			"export" => {
				if let Some(first) = w.get_identities().row_data(0) {
					self.identity_export(first.id);
				}
			}
			_ => {}
		}
	}

	pub(crate) fn connect_identity_callbacks(self: &Rc<Self>, w: &crate::AppWindow) {
		macro_rules! cb {
			(|$ui:ident $(, $arg:ident)*| $body:expr) => {{
				let weak = Rc::downgrade(self);
				move |$($arg),*| {
					if let Some($ui) = weak.upgrade() {
						$body
					}
				}
			}};
		}
		w.set_sound_packs_are_copied(cfg!(target_os = "ios"));
		w.set_can_pick_files(cfg!(all(
			feature = "desktop",
			any(target_os = "macos", target_os = "windows", target_os = "linux")
		)));
		w.on_identity_create(cb!(|ui| ui.identity_create()));
		w.on_identity_save(cb!(|ui, id, name, nickname| ui.identity_save(id, &name, &nickname)));
		w.on_identity_default(cb!(|ui, id| ui.identity_default(id)));
		w.on_identity_raise(cb!(|ui, id, level| ui.identity_raise(id, level)));
		w.on_identity_export(cb!(|ui, id| ui.identity_export(id)));
		w.on_identity_delete(cb!(|ui, id| ui.identity_delete(id)));
		w.on_export_save(cb!(|ui, id| ui.export_save(id)));
		w.on_import_open(cb!(|ui| ui.import_open()));
		w.on_import_teamspeak(cb!(|ui| ui.import_teamspeak()));
		w.on_import_file(cb!(|ui| ui.import_file()));
		w.on_import_text(cb!(|ui, text| ui.import_text(&text)));
		w.on_import_toggle(cb!(|ui, index, on| ui.import_toggle(index, on)));
		w.on_import_confirm(cb!(|ui| ui.import_confirm()));
	}
}

/// Write a file only its owner can read: it holds a private key.
#[cfg(all(
	feature = "desktop",
	any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
	use std::io::Write;
	let mut options = std::fs::OpenOptions::new();
	options.write(true).create(true).truncate(true);
	#[cfg(unix)]
	std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
	options.open(path)?.write_all(text.as_bytes())
}
