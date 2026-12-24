//! Desktop auto-updater backed by GitHub Releases.
//!
//! Two channels match `.github/workflows/package.yml`:
//! - [`UpdateChannel::Stable`]: the latest non-prerelease GitHub release (`releases/latest`).
//! - [`UpdateChannel::Preview`]: the rolling `preview` pre-release published on every push to
//!   `main` (`releases/tags/preview`).
//!
//! Every download is checked against its SHA-256 digest (from the GitHub asset `digest` field
//! or the release's `SHA256SUMS` file) before replacing the running app.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};
pub use teas_store::UpdateChannel;
use tokio::io::AsyncWriteExt;

/// Default GitHub repository (`owner/name`) queried for updates.
pub const DEFAULT_REPO: &str = "4ch3los/teas";
const DEFAULT_API_BASE: &str = "https://api.github.com";

const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Errors checking, downloading or installing an update.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
	#[error("no stable release has been published yet; switch to the Preview channel for builds")]
	NoStableRelease,
	#[error("no preview build is published right now")]
	NoPreviewRelease,
	#[error("automatic updates are not supported on this platform")]
	UnsupportedPlatform,
	#[error("the release has no package for this platform ({0})")]
	NoMatchingAsset(String),
	#[error("the release did not publish a SHA-256 checksum for this download")]
	MissingChecksum,
	#[error("download checksum mismatch (expected {expected}, got {actual})")]
	ChecksumMismatch { expected: String, actual: String },
	#[error("not running from Teas.app; open the release page to download manually")]
	NotInstalledBundle,
	#[error("could not reach GitHub: {0}")]
	Http(String),
	#[error("file error: {0}")]
	Io(#[from] std::io::Error),
	#[error("could not install the update: {0}")]
	Install(String),
}

/// What is running right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurrentBuild {
	/// Build label from `TEAS_BUILD_LABEL` (or `CARGO_PKG_VERSION`), e.g.
	/// `0.1.0` or `0.0.1-SNAPSHOT-preview.46-00ce0299`.
	pub version: String,
	/// Full git commit SHA from `TEAS_BUILD_COMMIT`, or empty for local builds.
	pub commit: String,
}

/// Which package format a platform installs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetKind {
	MacosDmg,
	LinuxAppImage,
	LinuxTarGz,
	WindowsZip,
	WindowsMsi,
}

impl AssetKind {
	fn label(self) -> &'static str {
		match self {
			Self::MacosDmg => "macOS .dmg",
			Self::LinuxAppImage => "Linux AppImage",
			Self::LinuxTarGz => "Linux .tar.gz",
			Self::WindowsZip => "Windows .zip",
			Self::WindowsMsi => "Windows .msi",
		}
	}
}

/// An available update ready to download and install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
	pub channel: UpdateChannel,
	/// Human-readable version or preview label (e.g. `0.1.0` or `0.0.1-SNAPSHOT-preview.47-a1b2c3d4`).
	pub version: String,
	/// Release commit SHA when known (preview builds).
	pub commit: Option<String>,
	/// Release page on GitHub.
	pub html_url: String,
	pub asset_name: String,
	pub download_url: String,
	pub size: u64,
	/// Expected lowercase hex SHA-256 from GitHub's asset `digest` field, if present.
	pub sha256: Option<String>,
	/// Fallback `SHA256SUMS` asset URL from the same release, if present.
	pub sums_url: Option<String>,
	pub kind: AssetKind,
}

/// What happened after [`install_and_relaunch`] succeeded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
	/// The updated app was launched and is waiting for this process to exit.
	Relaunched,
	/// An external installer (Windows MSI) was started; this process should exit now.
	InstallerStarted,
}

#[derive(Deserialize)]
struct GhRelease {
	tag_name: String,
	#[serde(default)]
	name: String,
	#[serde(default)]
	target_commitish: String,
	#[serde(default)]
	html_url: String,
	#[serde(default)]
	assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
	name: String,
	browser_download_url: String,
	#[serde(default)]
	size: u64,
	#[serde(default)]
	digest: Option<String>,
}

/// Whether this build target supports in-app updates.
pub const fn is_supported() -> bool {
	cfg!(any(target_os = "macos", target_os = "windows", target_os = "linux"))
}

/// Package format appropriate for the running desktop binary.
pub fn current_asset_kind() -> Option<AssetKind> {
	#[cfg(target_os = "macos")]
	{
		Some(AssetKind::MacosDmg)
	}
	#[cfg(target_os = "linux")]
	{
		if std::env::var_os("APPIMAGE").is_some() {
			Some(AssetKind::LinuxAppImage)
		} else {
			Some(AssetKind::LinuxTarGz)
		}
	}
	#[cfg(target_os = "windows")]
	{
		let writable = current_exe_resolved()
			.ok()
			.and_then(|p| p.parent().map(can_write_in_dir))
			.unwrap_or(false);
		if writable { Some(AssetKind::WindowsZip) } else { Some(AssetKind::WindowsMsi) }
	}
	#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
	{
		None
	}
}

/// Check GitHub Releases for an update on `channel`. Returns `Ok(None)` when up to date.
pub async fn check(
	repo: &str,
	channel: UpdateChannel,
	current: &CurrentBuild,
) -> Result<Option<UpdateInfo>, UpdateError> {
	let kind = current_asset_kind().ok_or(UpdateError::UnsupportedPlatform)?;
	check_at(DEFAULT_API_BASE, repo, channel, current, kind).await
}

async fn check_at(
	api_base: &str,
	repo: &str,
	channel: UpdateChannel,
	current: &CurrentBuild,
	kind: AssetKind,
) -> Result<Option<UpdateInfo>, UpdateError> {
	let endpoint = match channel {
		UpdateChannel::Stable => format!("{api_base}/repos/{repo}/releases/latest"),
		UpdateChannel::Preview => format!("{api_base}/repos/{repo}/releases/tags/preview"),
	};
	let http = http_client(CHECK_TIMEOUT)?;
	let response = http
		.get(&endpoint)
		.header(reqwest::header::ACCEPT, "application/vnd.github+json")
		.header("X-GitHub-Api-Version", "2022-11-28")
		.send()
		.await
		.map_err(|e| UpdateError::Http(e.to_string()))?;

	if response.status() == reqwest::StatusCode::NOT_FOUND {
		return Err(match channel {
			UpdateChannel::Stable => UpdateError::NoStableRelease,
			UpdateChannel::Preview => UpdateError::NoPreviewRelease,
		});
	}
	if !response.status().is_success() {
		return Err(UpdateError::Http(format!("GitHub answered {}", response.status())));
	}
	let release: GhRelease = response.json_bytes_or_err().await.map_err(UpdateError::Http)?;

	let Some(asset) = pick_asset(&release.assets, kind) else {
		return Err(UpdateError::NoMatchingAsset(kind.label().into()));
	};
	let sums_url = release
		.assets
		.iter()
		.find(|a| a.name == "SHA256SUMS")
		.map(|a| a.browser_download_url.clone());

	let asset_label = extract_asset_label(&asset.name);
	let remote_commit =
		is_hex_sha(&release.target_commitish).then(|| release.target_commitish.clone());

	let newer = match channel {
		UpdateChannel::Stable => {
			let Some(latest) = parse_stable_semver(&release.tag_name) else {
				return Err(UpdateError::Http(format!(
					"latest release tag {:?} is not a version",
					release.tag_name
				)));
			};
			// A preview or local build counts as older so switching to Stable installs the release.
			match parse_stable_semver(&current.version) {
				Some(have) => have < latest,
				None => true,
			}
		}
		UpdateChannel::Preview => {
			let local_sha = local_commit(current);
			let target_sha = remote_commit
				.as_deref()
				.or_else(|| asset_label.as_deref().and_then(extract_preview_sha));
			match (local_sha, target_sha) {
				(Some(a), Some(b)) => !commits_match(a, b),
				_ => asset_label.as_deref().is_none_or(|label| label != current.version),
			}
		}
	};

	if !newer {
		return Ok(None);
	}

	let version = match channel {
		UpdateChannel::Stable => release.tag_name.trim_start_matches('v').to_string(),
		UpdateChannel::Preview => asset_label
			.or_else(|| (!release.name.is_empty()).then(|| release.name.clone()))
			.unwrap_or_else(|| release.tag_name.clone()),
	};

	let sha256 = asset.digest.as_deref().and_then(parse_sha256_digest);
	Ok(Some(UpdateInfo {
		channel,
		version,
		commit: remote_commit,
		html_url: release.html_url,
		asset_name: asset.name.clone(),
		download_url: asset.browser_download_url.clone(),
		size: asset.size,
		sha256,
		sums_url,
		kind,
	}))
}

/// Directory where the downloaded package should be staged before installation (on the same
/// filesystem as the installed app when replacing in place, so rename is atomic).
pub fn staging_dir(kind: AssetKind) -> Result<PathBuf, UpdateError> {
	match kind {
		AssetKind::MacosDmg => {
			#[cfg(target_os = "macos")]
			{
				let app = macos_app_bundle()?;
				app.parent()
					.map(Path::to_path_buf)
					.ok_or_else(|| UpdateError::Install("cannot locate Applications folder".into()))
			}
			#[cfg(not(target_os = "macos"))]
			{
				Err(UpdateError::UnsupportedPlatform)
			}
		}
		AssetKind::LinuxAppImage => {
			let path = std::env::var_os("APPIMAGE")
				.map(PathBuf::from)
				.ok_or_else(|| UpdateError::Install("APPIMAGE is not set".into()))?;
			path.parent()
				.map(Path::to_path_buf)
				.ok_or_else(|| UpdateError::Install("cannot locate AppImage folder".into()))
		}
		AssetKind::LinuxTarGz | AssetKind::WindowsZip => {
			let exe = current_exe_resolved()?;
			exe.parent()
				.map(Path::to_path_buf)
				.ok_or_else(|| UpdateError::Install("cannot locate executable folder".into()))
		}
		AssetKind::WindowsMsi => Ok(std::env::temp_dir()),
	}
}

/// Download `info` into `dest_dir` and verify its SHA-256 checksum. `on_progress` receives
/// `(downloaded_bytes, total_bytes)`.
pub async fn download_and_verify(
	info: &UpdateInfo,
	dest_dir: &Path,
	mut on_progress: impl FnMut(u64, u64),
) -> Result<PathBuf, UpdateError> {
	let http = http_client(DOWNLOAD_TIMEOUT)?;
	let expected = match &info.sha256 {
		Some(hex) => hex.clone(),
		None => {
			let Some(sums_url) = &info.sums_url else {
				return Err(UpdateError::MissingChecksum);
			};
			fetch_checksum(&http, sums_url, &info.asset_name).await?
		}
	};

	let mut response =
		http.get(&info.download_url).send().await.map_err(|e| UpdateError::Http(e.to_string()))?;
	if !response.status().is_success() {
		return Err(UpdateError::Http(format!("download failed ({})", response.status())));
	}

	let total = response.content_length().unwrap_or(info.size);
	let safe_name: String = info
		.asset_name
		.chars()
		.map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
		.collect();
	let part_path = dest_dir.join(format!(".teas-update-{}-{safe_name}.part", std::process::id()));
	let mut file = tokio::fs::File::create(&part_path).await?;
	let mut hasher = Sha256::new();
	let mut downloaded = 0u64;

	let download_result: Result<(), UpdateError> = async {
		while let Some(chunk) =
			response.chunk().await.map_err(|e| UpdateError::Http(e.to_string()))?
		{
			file.write_all(&chunk).await?;
			hasher.update(&chunk);
			downloaded += chunk.len() as u64;
			on_progress(downloaded, total);
		}
		file.flush().await?;
		Ok(())
	}
	.await;

	drop(file);
	if let Err(e) = download_result {
		let _ = tokio::fs::remove_file(&part_path).await;
		return Err(e);
	}

	let actual = hex_lower(&hasher.finalize());
	if actual != expected {
		let _ = tokio::fs::remove_file(&part_path).await;
		return Err(UpdateError::ChecksumMismatch { expected, actual });
	}
	Ok(part_path)
}

/// Install a verified package downloaded by [`download_and_verify`] and launch the new app.
/// Always removes `downloaded` when no longer needed (kept for Windows MSI while it runs).
pub fn install_and_relaunch(
	info: &UpdateInfo,
	downloaded: &Path,
) -> Result<InstallOutcome, UpdateError> {
	#[cfg(target_os = "macos")]
	{
		let _ = info;
		install_macos_dmg(downloaded)
	}
	#[cfg(target_os = "linux")]
	{
		install_linux(info.kind, downloaded)
	}
	#[cfg(target_os = "windows")]
	{
		install_windows(info.kind, downloaded)
	}
	#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
	{
		let _ = (info, downloaded);
		Err(UpdateError::UnsupportedPlatform)
	}
}

/// Wait until the previous process (`--wait-pid`) has exited (at most 15 seconds) so the
/// relaunched instance does not race for audio devices or the database.
pub fn wait_for_pid_exit(pid: u32) {
	if pid == 0 || pid == std::process::id() {
		return;
	}
	let deadline = std::time::Instant::now() + Duration::from_secs(15);
	#[cfg(unix)]
	{
		let pid_arg = pid.to_string();
		while std::time::Instant::now() < deadline {
			let alive = std::process::Command::new("/bin/kill")
				.args(["-0", &pid_arg])
				.stdin(std::process::Stdio::null())
				.stdout(std::process::Stdio::null())
				.stderr(std::process::Stdio::null())
				.status()
				.is_ok_and(|s| s.success());
			if !alive {
				break;
			}
			std::thread::sleep(Duration::from_millis(100));
		}
	}
	#[cfg(windows)]
	{
		let old = current_exe_resolved().ok().map(old_exe_path);
		while std::time::Instant::now() < deadline {
			if let Some(ref p) = old {
				if !p.exists() || std::fs::remove_file(p).is_ok() {
					break;
				}
			} else {
				break;
			}
			std::thread::sleep(Duration::from_millis(100));
		}
	}
	#[cfg(not(any(unix, windows)))]
	let _ = deadline;
}

/// Remove any leftover `.old` executable left behind by a previous Windows update.
pub fn cleanup_old_binary() {
	#[cfg(windows)]
	if let Ok(exe) = current_exe_resolved() {
		let _ = std::fs::remove_file(old_exe_path(exe));
	}
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn current_exe_resolved() -> Result<PathBuf, UpdateError> {
	let exe = std::env::current_exe()?;
	Ok(std::fs::canonicalize(&exe).unwrap_or(exe))
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn current_exe_resolved() -> Result<PathBuf, UpdateError> {
	Err(UpdateError::UnsupportedPlatform)
}

#[cfg(windows)]
fn old_exe_path(exe: PathBuf) -> PathBuf {
	let mut os = exe.into_os_string();
	os.push(".old");
	PathBuf::from(os)
}

#[cfg(windows)]
fn can_write_in_dir(dir: &Path) -> bool {
	let probe = dir.join(format!(".teas-write-test-{}", std::process::id()));
	match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
		Ok(f) => {
			drop(f);
			let _ = std::fs::remove_file(probe);
			true
		}
		Err(_) => false,
	}
}

#[cfg(target_os = "macos")]
fn macos_app_bundle() -> Result<PathBuf, UpdateError> {
	let exe = current_exe_resolved()?;
	// …/Teas.app/Contents/MacOS/teas -> …/Teas.app
	let app = exe
		.parent()
		.and_then(Path::parent)
		.and_then(Path::parent)
		.ok_or(UpdateError::NotInstalledBundle)?;
	if app.extension().and_then(|e| e.to_str()) != Some("app") {
		return Err(UpdateError::NotInstalledBundle);
	}
	Ok(app.to_path_buf())
}

#[cfg(target_os = "macos")]
fn install_macos_dmg(dmg: &Path) -> Result<InstallOutcome, UpdateError> {
	struct RemoveFile<'a>(&'a Path);
	impl Drop for RemoveFile<'_> {
		fn drop(&mut self) {
			let _ = std::fs::remove_file(self.0);
		}
	}
	struct RemoveDir(PathBuf);
	impl Drop for RemoveDir {
		fn drop(&mut self) {
			let _ = std::fs::remove_dir_all(&self.0);
		}
	}
	struct DetachMount(PathBuf);
	impl Drop for DetachMount {
		fn drop(&mut self) {
			let _ = std::process::Command::new("/usr/bin/hdiutil")
				.args(["detach", "-quiet", "-force"])
				.arg(&self.0)
				.status();
		}
	}

	let _cleanup_dmg = RemoveFile(dmg);
	let app = macos_app_bundle()?;
	let parent =
		app.parent().ok_or_else(|| UpdateError::Install("cannot find parent folder".into()))?;
	let stamp = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map_or(0, |d| d.as_nanos());
	let work = parent.join(format!(".teas-update-{}-{stamp}", std::process::id()));
	let mount = work.join("mnt");
	let staged = work.join("Teas.app");
	std::fs::create_dir_all(&mount)?;
	let _cleanup_work = RemoveDir(work);

	let status = std::process::Command::new("/usr/bin/hdiutil")
		.args(["attach", "-nobrowse", "-readonly", "-quiet", "-mountpoint"])
		.arg(&mount)
		.arg(dmg)
		.status()?;
	if !status.success() {
		return Err(UpdateError::Install("could not mount the downloaded disk image".into()));
	}
	let _detach = DetachMount(mount.clone());

	let src_app = mount.join("Teas.app");
	if !src_app.join("Contents/MacOS/teas").is_file() {
		return Err(UpdateError::Install("the disk image does not contain Teas.app".into()));
	}
	let copy = std::process::Command::new("/usr/bin/ditto").arg(&src_app).arg(&staged).status()?;
	if !copy.success() || !staged.join("Contents/MacOS/teas").is_file() {
		return Err(UpdateError::Install("could not copy Teas.app from the disk image".into()));
	}
	drop(_detach);

	let backup = parent.join(format!(".Teas-old-{stamp}.app"));
	std::fs::rename(&app, &backup)
		.map_err(|e| UpdateError::Install(format!("cannot replace {}: {e}", app.display())))?;
	if let Err(e) = std::fs::rename(&staged, &app) {
		let _ = std::fs::rename(&backup, &app);
		return Err(UpdateError::Install(format!("cannot install {}: {e}", app.display())));
	}
	let _ = std::fs::remove_dir_all(&backup);

	std::process::Command::new("/usr/bin/open")
		.arg("-n")
		.arg(&app)
		.args(["--args", "--wait-pid", &std::process::id().to_string()])
		.spawn()
		.map_err(|e| UpdateError::Install(format!("installed, but could not relaunch: {e}")))?;
	Ok(InstallOutcome::Relaunched)
}

#[cfg(target_os = "linux")]
fn install_linux(kind: AssetKind, downloaded: &Path) -> Result<InstallOutcome, UpdateError> {
	use std::os::unix::fs::PermissionsExt;

	let pid = std::process::id().to_string();
	match kind {
		AssetKind::LinuxAppImage => {
			let target = std::env::var_os("APPIMAGE")
				.map(PathBuf::from)
				.ok_or_else(|| UpdateError::Install("APPIMAGE is not set".into()))?;
			std::fs::set_permissions(downloaded, std::fs::Permissions::from_mode(0o755))?;
			std::fs::rename(downloaded, &target).map_err(|e| {
				let _ = std::fs::remove_file(downloaded);
				UpdateError::Install(format!("cannot replace {}: {e}", target.display()))
			})?;
			std::process::Command::new(&target).args(["--wait-pid", &pid]).spawn().map_err(
				|e| UpdateError::Install(format!("updated, but could not relaunch: {e}")),
			)?;
			Ok(InstallOutcome::Relaunched)
		}
		AssetKind::LinuxTarGz => {
			let target = current_exe_resolved()?;
			let parent = target
				.parent()
				.ok_or_else(|| UpdateError::Install("cannot locate executable folder".into()))?;
			let stamp = std::time::SystemTime::now()
				.duration_since(std::time::UNIX_EPOCH)
				.map_or(0, |d| d.as_nanos());
			let work = parent.join(format!(".teas-update-{}-{stamp}", std::process::id()));
			std::fs::create_dir_all(&work)?;
			let result = (|| -> Result<(), UpdateError> {
				let status = std::process::Command::new("tar")
					.args(["-xzf"])
					.arg(downloaded)
					.arg("-C")
					.arg(&work)
					.status()?;
				if !status.success() {
					return Err(UpdateError::Install("could not extract the archive".into()));
				}
				let bin = find_file_named(&work, "teas").ok_or_else(|| {
					UpdateError::Install("the archive does not contain a teas binary".into())
				})?;
				std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;
				std::fs::rename(&bin, &target).map_err(|e| {
					UpdateError::Install(format!("cannot replace {}: {e}", target.display()))
				})?;
				Ok(())
			})();
			let _ = std::fs::remove_file(downloaded);
			let _ = std::fs::remove_dir_all(&work);
			result?;
			std::process::Command::new(&target).args(["--wait-pid", &pid]).spawn().map_err(
				|e| UpdateError::Install(format!("updated, but could not relaunch: {e}")),
			)?;
			Ok(InstallOutcome::Relaunched)
		}
		_ => Err(UpdateError::UnsupportedPlatform),
	}
}

#[cfg(target_os = "windows")]
fn install_windows(kind: AssetKind, downloaded: &Path) -> Result<InstallOutcome, UpdateError> {
	match kind {
		AssetKind::WindowsMsi => {
			// Give the file a .msi extension so msiexec accepts it cleanly.
			let msi_path = downloaded.with_extension("msi");
			std::fs::rename(downloaded, &msi_path)?;
			std::process::Command::new("msiexec")
				.arg("/i")
				.arg(&msi_path)
				.spawn()
				.map_err(|e| UpdateError::Install(format!("could not start the installer: {e}")))?;
			Ok(InstallOutcome::InstallerStarted)
		}
		AssetKind::WindowsZip => {
			let target = current_exe_resolved()?;
			let parent = target
				.parent()
				.ok_or_else(|| UpdateError::Install("cannot locate executable folder".into()))?;
			let stamp = std::time::SystemTime::now()
				.duration_since(std::time::UNIX_EPOCH)
				.map_or(0, |d| d.as_nanos());
			let work = parent.join(format!(".teas-update-{}-{stamp}", std::process::id()));
			std::fs::create_dir_all(&work)?;
			let zip_path = work.join("update.zip");
			std::fs::rename(downloaded, &zip_path)?;
			let result = (|| -> Result<(), UpdateError> {
				let status = std::process::Command::new("powershell")
					.args([
						"-NoProfile",
						"-NonInteractive",
						"-Command",
						&format!(
							"Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
							zip_path.display().to_string().replace('\'', "''"),
							work.display().to_string().replace('\'', "''"),
						),
					])
					.status()?;
				if !status.success() {
					return Err(UpdateError::Install("could not extract the zip archive".into()));
				}
				let bin = find_file_named(&work, "teas.exe").ok_or_else(|| {
					UpdateError::Install("the archive does not contain teas.exe".into())
				})?;
				let backup = old_exe_path(target.clone());
				let _ = std::fs::remove_file(&backup);
				std::fs::rename(&target, &backup).map_err(|e| {
					UpdateError::Install(format!("cannot replace {}: {e}", target.display()))
				})?;
				if let Err(e) = std::fs::rename(&bin, &target) {
					let _ = std::fs::rename(&backup, &target);
					return Err(UpdateError::Install(format!(
						"cannot install {}: {e}",
						target.display()
					)));
				}
				Ok(())
			})();
			let _ = std::fs::remove_dir_all(&work);
			result?;
			std::process::Command::new(&target)
				.args(["--wait-pid", &std::process::id().to_string()])
				.spawn()
				.map_err(|e| {
					UpdateError::Install(format!("updated, but could not relaunch: {e}"))
				})?;
			Ok(InstallOutcome::Relaunched)
		}
		_ => Err(UpdateError::UnsupportedPlatform),
	}
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn find_file_named(dir: &Path, wanted: &str) -> Option<PathBuf> {
	for entry in std::fs::read_dir(dir).ok()?.flatten() {
		let path = entry.path();
		if path.is_file() && path.file_name().and_then(|n| n.to_str()) == Some(wanted) {
			return Some(path);
		}
		if path.is_dir()
			&& let Some(found) = find_file_named(&path, wanted)
		{
			return Some(found);
		}
	}
	None
}

trait JsonExt {
	async fn json_bytes_or_err<T: serde::de::DeserializeOwned>(self) -> Result<T, String>;
}

impl JsonExt for reqwest::Response {
	async fn json_bytes_or_err<T: serde::de::DeserializeOwned>(self) -> Result<T, String> {
		let bytes = self.bytes().await.map_err(|e| e.to_string())?;
		serde_json::from_slice(&bytes).map_err(|e| format!("unexpected GitHub response: {e}"))
	}
}

fn http_client(timeout: Duration) -> Result<reqwest::Client, UpdateError> {
	reqwest::Client::builder()
		.timeout(timeout)
		.user_agent("Teas")
		.build()
		.map_err(|e| UpdateError::Http(e.to_string()))
}

fn pick_asset(assets: &[GhAsset], kind: AssetKind) -> Option<&GhAsset> {
	let suffixes: &[&str] = match kind {
		AssetKind::MacosDmg => &["-macos-universal.dmg", "-macos-aarch64.dmg", "-macos-x86_64.dmg"],
		AssetKind::LinuxAppImage => &["-linux-x86_64.AppImage"],
		AssetKind::LinuxTarGz => &["-linux-x86_64.tar.gz"],
		AssetKind::WindowsZip => &["-windows-x64.zip"],
		AssetKind::WindowsMsi => &["-windows-x64.msi"],
	};
	for suffix in suffixes {
		if let Some(a) = assets.iter().find(|a| a.name.ends_with(suffix)) {
			return Some(a);
		}
	}
	None
}

/// Extract `<LABEL>` from `Teas-<LABEL>-<platform>.<ext>`.
fn extract_asset_label(name: &str) -> Option<String> {
	let rest = name.strip_prefix("Teas-")?;
	for marker in ["-macos-", "-linux-", "-windows-"] {
		if let Some(pos) = rest.rfind(marker) {
			let label = &rest[..pos];
			if !label.is_empty() {
				return Some(label.to_string());
			}
		}
	}
	None
}

/// Strict `MAJOR.MINOR.PATCH` (optional leading `v`), rejecting pre-release suffixes.
fn parse_stable_semver(s: &str) -> Option<(u64, u64, u64)> {
	let s = s.trim().strip_prefix('v').unwrap_or(s.trim());
	let mut parts = s.split('.');
	let major = parts.next()?.parse().ok()?;
	let minor = parts.next()?.parse().ok()?;
	let patch = parts.next()?.parse().ok()?;
	if parts.next().is_some() {
		return None;
	}
	Some((major, minor, patch))
}

/// Extract the short commit SHA from `<version>-preview.<build>-<sha>`.
fn extract_preview_sha(version: &str) -> Option<&str> {
	let (_, rest) = version.rsplit_once("-preview.")?;
	let (_, sha) = rest.split_once('-')?;
	is_hex_sha(sha).then_some(sha)
}

fn local_commit(current: &CurrentBuild) -> Option<&str> {
	if is_hex_sha(&current.commit) {
		Some(current.commit.as_str())
	} else {
		extract_preview_sha(&current.version)
	}
}

fn is_hex_sha(s: &str) -> bool {
	s.len() >= 7 && s.len() <= 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn commits_match(a: &str, b: &str) -> bool {
	let (a, b) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
	a.starts_with(&b) || b.starts_with(&a)
}

fn parse_sha256_digest(digest: &str) -> Option<String> {
	let hex = digest.trim().strip_prefix("sha256:")?;
	(hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
		.then(|| hex.to_ascii_lowercase())
}

fn parse_sha256sums(text: &str, asset_name: &str) -> Option<String> {
	for line in text.lines() {
		let line = line.trim();
		if line.is_empty() {
			continue;
		}
		let mut parts = line.split_whitespace();
		let Some(sum) = parts.next() else { continue };
		let Some(name) = parts.next() else { continue };
		let name = name.trim_start_matches('*');
		let base = name.rsplit('/').next().unwrap_or(name);
		if base == asset_name && sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()) {
			return Some(sum.to_ascii_lowercase());
		}
	}
	None
}

async fn fetch_checksum(
	http: &reqwest::Client,
	sums_url: &str,
	asset_name: &str,
) -> Result<String, UpdateError> {
	let response = http.get(sums_url).send().await.map_err(|e| UpdateError::Http(e.to_string()))?;
	if !response.status().is_success() {
		return Err(UpdateError::MissingChecksum);
	}
	let text = response.text().await.map_err(|e| UpdateError::Http(e.to_string()))?;
	parse_sha256sums(&text, asset_name).ok_or(UpdateError::MissingChecksum)
}

fn hex_lower(bytes: &[u8]) -> String {
	let mut out = String::with_capacity(bytes.len() * 2);
	for b in bytes {
		let _ = write!(&mut out, "{b:02x}");
	}
	out
}

#[cfg(test)]
mod tests {
	use tokio::io::{AsyncReadExt, AsyncWriteExt};
	use tokio::net::TcpListener;

	use super::*;

	#[test]
	fn version_and_commit_helpers() {
		assert_eq!(parse_stable_semver("v1.2.3"), Some((1, 2, 3)));
		assert_eq!(parse_stable_semver("0.1.0"), Some((0, 1, 0)));
		assert_eq!(parse_stable_semver("0.0.1-SNAPSHOT"), None);
		assert_eq!(parse_stable_semver("0.1.0-preview.46-00ce0299"), None);

		assert_eq!(extract_preview_sha("0.0.1-SNAPSHOT-preview.46-00ce0299"), Some("00ce0299"));
		assert_eq!(extract_preview_sha("0.1.0"), None);
		assert!(commits_match("00ce0299", "00ce029909179a0ed2ec0daee34de7a13cf6f24c"));
		assert!(!commits_match("00ce0299", "1111111109179a0ed2ec0daee34de7a13cf6f24c"));

		assert_eq!(
			extract_asset_label("Teas-0.0.1-SNAPSHOT-preview.46-00ce0299-macos-universal.dmg")
				.as_deref(),
			Some("0.0.1-SNAPSHOT-preview.46-00ce0299")
		);
		assert_eq!(extract_asset_label("Teas-0.2.0-windows-x64.zip").as_deref(), Some("0.2.0"));
	}

	#[test]
	fn checksum_parsing() {
		let sum = "b8fe171c10e4f4b03461b9ec381df072b1b94af6494779076ea5ebcf695d5710";
		assert_eq!(parse_sha256_digest(&format!("sha256:{sum}")).as_deref(), Some(sum));
		assert_eq!(parse_sha256_digest("sha256:short"), None);

		let text = format!("{sum}  Teas-0.1.0-macos-universal.dmg\n");
		assert_eq!(parse_sha256sums(&text, "Teas-0.1.0-macos-universal.dmg").as_deref(), Some(sum));
		assert_eq!(parse_sha256sums(&text, "other.dmg"), None);
	}

	async fn serve_http(body: Vec<u8>, status: &'static str) -> String {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		tokio::spawn(async move {
			let (mut sock, _) = listener.accept().await.unwrap();
			let mut buf = [0u8; 2048];
			let _ = sock.read(&mut buf).await;
			let header = format!(
				"HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
				body.len()
			);
			sock.write_all(header.as_bytes()).await.unwrap();
			sock.write_all(&body).await.unwrap();
			sock.shutdown().await.unwrap();
		});
		format!("http://{addr}")
	}

	#[tokio::test]
	async fn preview_check_detects_new_and_current_commits() {
		let json = r#"{
			"tag_name": "preview",
			"name": "Preview (00ce0299)",
			"target_commitish": "00ce029909179a0ed2ec0daee34de7a13cf6f24c",
			"html_url": "https://github.com/4ch3los/teas/releases/tag/preview",
			"assets": [
				{
					"name": "Teas-0.0.1-SNAPSHOT-preview.46-00ce0299-macos-universal.dmg",
					"browser_download_url": "https://example.test/teas.dmg",
					"size": 1234,
					"digest": "sha256:b8fe171c10e4f4b03461b9ec381df072b1b94af6494779076ea5ebcf695d5710"
				}
			]
		}"#;

		let api = serve_http(json.as_bytes().to_vec(), "200 OK").await;
		let up_to_date = CurrentBuild {
			version: "0.0.1-SNAPSHOT-preview.46-00ce0299".into(),
			commit: String::new(),
		};
		assert_eq!(
			check_at(&api, DEFAULT_REPO, UpdateChannel::Preview, &up_to_date, AssetKind::MacosDmg)
				.await
				.unwrap(),
			None
		);

		let api = serve_http(json.as_bytes().to_vec(), "200 OK").await;
		let older = CurrentBuild {
			version: "0.0.1-SNAPSHOT-preview.45-deadbeef".into(),
			commit: String::new(),
		};
		let found =
			check_at(&api, DEFAULT_REPO, UpdateChannel::Preview, &older, AssetKind::MacosDmg)
				.await
				.unwrap()
				.expect("update should be found");
		assert_eq!(found.version, "0.0.1-SNAPSHOT-preview.46-00ce0299");
		assert_eq!(
			found.sha256.as_deref(),
			Some("b8fe171c10e4f4b03461b9ec381df072b1b94af6494779076ea5ebcf695d5710")
		);
	}

	#[tokio::test]
	async fn download_verifies_sha256() {
		let payload = b"teas-update-payload".to_vec();
		let expected = hex_lower(&Sha256::digest(&payload));
		let dir = tempfile::tempdir().unwrap();

		let url = serve_http(payload.clone(), "200 OK").await;
		let info = UpdateInfo {
			channel: UpdateChannel::Preview,
			version: "0.1.0".into(),
			commit: None,
			html_url: String::new(),
			asset_name: "Teas-0.1.0-macos-universal.dmg".into(),
			download_url: url,
			size: payload.len() as u64,
			sha256: Some(expected),
			sums_url: None,
			kind: AssetKind::MacosDmg,
		};
		let mut last_done = 0;
		let path =
			download_and_verify(&info, dir.path(), |done, _| last_done = done).await.unwrap();
		assert_eq!(last_done, payload.len() as u64);
		assert_eq!(std::fs::read(&path).unwrap(), payload);

		// Mismatched digest removes the partial file and fails.
		let url = serve_http(payload, "200 OK").await;
		let bad = UpdateInfo { download_url: url, sha256: Some("0".repeat(64)), ..info };
		assert!(matches!(
			download_and_verify(&bad, dir.path(), |_, _| {}).await,
			Err(UpdateError::ChecksumMismatch { .. })
		));
	}
}
