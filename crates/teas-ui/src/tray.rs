//! Menu bar extra / system tray, running next to Slint's event loop.
//!
//! `tray-icon` needs the platform event loop that Slint already runs on the main thread, so
//! the icon is created from a Slint timer after start-up and its menu events are polled.

use std::cell::RefCell;

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
	ToggleMute,
	ToggleSpeakers,
	SetAway(bool),
	Show,
	Settings,
	Quit,
}

/// What the menu shows; only changes are pushed to the native menu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayState {
	/// For example "Lagerfeuer › Lobby" or "Not connected".
	pub status: String,
	pub mic_muted: bool,
	pub speakers_muted: bool,
	pub away: bool,
}

pub struct Tray {
	_icon: TrayIcon,
	status: MenuItem,
	mute: CheckMenuItem,
	speakers: CheckMenuItem,
	away: CheckMenuItem,
	show_id: tray_icon::menu::MenuId,
	settings_id: tray_icon::menu::MenuId,
	quit_id: tray_icon::menu::MenuId,
	shown: RefCell<TrayState>,
}

impl Tray {
	pub fn install() -> anyhow::Result<Self> {
		let status = MenuItem::new("Not connected", false, None);
		let show = MenuItem::new("Open Teas", true, None);
		let mute = CheckMenuItem::new("Mute microphone", true, false, None);
		let speakers = CheckMenuItem::new("Mute speakers", true, false, None);
		let away = CheckMenuItem::new("Away", true, false, None);
		let settings = MenuItem::new("Settings…", true, None);
		let quit = MenuItem::new("Quit Teas", true, None);
		let menu = Menu::new();
		menu.append_items(&[
			&status,
			&PredefinedMenuItem::separator(),
			&mute,
			&speakers,
			&away,
			&PredefinedMenuItem::separator(),
			&show,
			&settings,
			&quit,
		])?;

		let builder = TrayIconBuilder::new().with_menu(Box::new(menu)).with_tooltip("Teas");
		// On macOS a template icon follows the menu bar's light/dark look.
		#[cfg(target_os = "macos")]
		let builder = builder.with_icon_templated(icon()?);
		#[cfg(not(target_os = "macos"))]
		let builder = builder.with_icon(icon()?);
		let icon = builder.build()?;
		Ok(Self {
			_icon: icon,
			status,
			mute,
			speakers,
			away,
			show_id: show.id().clone(),
			settings_id: settings.id().clone(),
			quit_id: quit.id().clone(),
			shown: RefCell::new(TrayState { status: "Not connected".into(), ..Default::default() }),
		})
	}

	/// Drain pending menu clicks.
	pub fn poll(&self) -> Vec<TrayCommand> {
		let mut out = Vec::new();
		while let Ok(ev) = MenuEvent::receiver().try_recv() {
			let id = ev.id();
			if id == self.mute.id() {
				out.push(TrayCommand::ToggleMute);
			} else if id == self.speakers.id() {
				out.push(TrayCommand::ToggleSpeakers);
			} else if id == &self.settings_id {
				out.push(TrayCommand::Settings);
			} else if id == self.away.id() {
				out.push(TrayCommand::SetAway(self.away.is_checked()));
			} else if id == &self.show_id {
				out.push(TrayCommand::Show);
			} else if id == &self.quit_id {
				out.push(TrayCommand::Quit);
			}
		}
		out
	}

	/// Bring the menu in line with the app.
	pub fn sync(&self, state: TrayState) {
		let mut shown = self.shown.borrow_mut();
		if *shown == state {
			return;
		}
		self.status.set_text(&state.status);
		self.mute.set_checked(state.mic_muted);
		self.speakers.set_checked(state.speakers_muted);
		self.away.set_checked(state.away);
		*shown = state;
	}
}

/// A simple microphone-like glyph drawn in code; replaced by real artwork later.
fn icon() -> anyhow::Result<Icon> {
	const S: u32 = 32;
	let mut rgba = vec![0u8; (S * S * 4) as usize];
	for y in 0..S {
		for x in 0..S {
			let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
			// Capsule body
			let in_body = {
				let cx = 16.0;
				let (top, bottom, r) = (8.0, 17.0, 5.0);
				let dy = if fy < top {
					top - fy
				} else if fy > bottom {
					fy - bottom
				} else {
					0.0
				};
				((fx - cx).powi(2) + dy.powi(2)).sqrt() <= r
			};
			// Holder arc and stand
			let d = ((fx - 16.0).powi(2) + (fy - 15.0).powi(2)).sqrt();
			let in_arc = fy > 15.0 && (8.0..=9.6).contains(&d);
			let in_stand = (15.2..=16.8).contains(&fx) && (24.0..=28.0).contains(&fy)
				|| (11.0..=21.0).contains(&fx) && (27.0..=28.6).contains(&fy);
			if in_body || in_arc || in_stand {
				let i = ((y * S + x) * 4) as usize;
				rgba[i..i + 4].copy_from_slice(&[0, 0, 0, 255]);
			}
		}
	}
	Ok(Icon::from_rgba(rgba, S, S)?)
}
