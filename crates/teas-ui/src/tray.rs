//! Menu bar extra / system tray, running next to Slint's event loop.
//!
//! `tray-icon` needs the platform event loop that Slint already runs on the main thread, so
//! the icon is created from a Slint timer after start-up and its menu events are polled.

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
	ToggleMute,
	SetAway(bool),
	Show,
	Quit,
}

pub struct Tray {
	_icon: TrayIcon,
	mute: CheckMenuItem,
	away: CheckMenuItem,
	show_id: tray_icon::menu::MenuId,
	quit_id: tray_icon::menu::MenuId,
}

impl Tray {
	pub fn install() -> anyhow::Result<Self> {
		let show = MenuItem::new("Show Teas", true, None);
		let mute = CheckMenuItem::new("Mute microphone", true, false, None);
		let away = CheckMenuItem::new("Away", true, false, None);
		let quit = MenuItem::new("Quit Teas", true, None);
		let menu = Menu::new();
		menu.append_items(&[
			&show,
			&PredefinedMenuItem::separator(),
			&mute,
			&away,
			&PredefinedMenuItem::separator(),
			&quit,
		])?;

		let builder = TrayIconBuilder::new().with_menu(Box::new(menu)).with_tooltip("Teas");
		// On macOS a template icon follows the menu bar's light/dark look.
		#[cfg(target_os = "macos")]
		let builder = builder.with_icon_templated(icon()?);
		#[cfg(not(target_os = "macos"))]
		let builder = builder.with_icon(icon()?);
		let icon = builder.build()?;
		Ok(Self { _icon: icon, show_id: show.id().clone(), quit_id: quit.id().clone(), mute, away })
	}

	/// Drain pending menu clicks.
	pub fn poll(&self) -> Vec<TrayCommand> {
		let mut out = Vec::new();
		while let Ok(ev) = MenuEvent::receiver().try_recv() {
			let id = ev.id();
			if id == self.mute.id() {
				out.push(TrayCommand::ToggleMute);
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

	pub fn set_muted(&self, muted: bool) {
		self.mute.set_checked(muted);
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
