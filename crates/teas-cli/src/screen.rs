//! `screen-watch` and `screen-share`: the Screego viewer and the test-pattern host, without
//! the UI (see `scripts/e2e-screen.sh`).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use teas_screen::{Frame, HostEvent, HostOptions, Mode, Source, ViewerEvent};

#[derive(Default)]
struct Watched {
	frames: u64,
	streams: u64,
	last: Option<Frame>,
	closed: Option<String>,
}

/// Watch a room for `seconds`; fails when no picture arrived. `save` gets the last picture
/// as a PPM file.
pub fn watch(link: &str, name: &str, seconds: u64, save: Option<&std::path::Path>) -> Result<()> {
	let runtime = tokio::runtime::Runtime::new()?;
	let watched = Arc::new(Mutex::new(Watched::default()));
	let seen = watched.clone();
	let viewer = teas_screen::watch(runtime.handle(), link, name, move |event| {
		let mut w = seen.lock().unwrap();
		match event {
			ViewerEvent::Frame { frame, .. } => {
				w.frames += 1;
				if w.frames == 1 {
					println!("first picture: {}×{}", frame.width, frame.height);
				}
				w.last = Some(frame);
			}
			ViewerEvent::Room(users) => {
				let list: Vec<String> = users
					.iter()
					.map(|u| format!("{}{}", u.name, if u.streaming { " (sharing)" } else { "" }))
					.collect();
				println!("room: {}", list.join(", "));
			}
			ViewerEvent::StreamStarted { session, peer } => {
				w.streams += 1;
				println!("stream {session} from {peer}");
			}
			ViewerEvent::StreamEnded { session, reason } => {
				println!(
					"stream {session} ended{}",
					reason.map(|r| format!(": {r}")).unwrap_or_default()
				);
			}
			ViewerEvent::Closed(reason) => {
				println!("closed: {reason}");
				w.closed = Some(reason);
			}
		}
	})?;
	let start = Instant::now();
	let mut reported = 0;
	while start.elapsed() < Duration::from_secs(seconds) {
		std::thread::sleep(Duration::from_millis(200));
		let w = watched.lock().unwrap();
		if w.closed.is_some() {
			break;
		}
		if start.elapsed().as_secs() > reported {
			reported = start.elapsed().as_secs();
			println!("[screen] {reported} s: {} pictures", w.frames);
		}
	}
	drop(viewer);
	let w = watched.lock().unwrap();
	let fps = w.frames as f64 / start.elapsed().as_secs_f64();
	println!(
		"[screen] total {} pictures from {} streams, {fps:.1} per second",
		w.frames, w.streams
	);
	if let (Some(path), Some(frame)) = (save, &w.last) {
		std::fs::write(path, ppm(frame))?;
		println!("saved the last picture to {}", path.display());
	}
	if w.frames == 0 {
		bail!("no picture arrived");
	}
	Ok(())
}

fn ppm(frame: &Frame) -> Vec<u8> {
	let mut out = format!("P6\n{} {}\n255\n", frame.width, frame.height).into_bytes();
	for px in frame.rgba.as_chunks::<4>().0 {
		out.extend_from_slice(&px[..3]);
	}
	out
}

/// Share the screen or a test pattern in a room for `seconds`.
pub fn share(link: &str, name: &str, seconds: u64, mode: Mode, source: Source) -> Result<()> {
	let runtime = tokio::runtime::Runtime::new()?;
	let closed = Arc::new(Mutex::new(None::<String>));
	let seen = closed.clone();
	let options = HostOptions { mode, source, ..HostOptions::default() };
	let host =
		teas_screen::share(runtime.handle(), link, name, options, move |event| match event {
			HostEvent::Room(users) => {
				let names: Vec<&str> = users.iter().map(|u| u.name.as_str()).collect();
				println!("room: {}", names.join(", "));
			}
			HostEvent::ViewerJoined { session, peer } => println!("viewer {peer} ({session})"),
			HostEvent::ViewerLeft { session } => println!("viewer left ({session})"),
			HostEvent::Closed(reason) => {
				println!("closed: {reason}");
				*seen.lock().unwrap() = Some(reason);
			}
		})?;
	let start = Instant::now();
	while start.elapsed() < Duration::from_secs(seconds) && closed.lock().unwrap().is_none() {
		std::thread::sleep(Duration::from_millis(200));
	}
	drop(host);
	// Let the stop reach the server.
	std::thread::sleep(Duration::from_millis(300));
	if let Some(reason) = closed.lock().unwrap().take() {
		bail!(reason);
	}
	Ok(())
}
