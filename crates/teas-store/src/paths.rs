use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// The directories Teas may write to.
///
/// These always come from the platform layer. Desktop builds use [`Paths::desktop`]; the
/// iOS and Android shells construct them from the sandbox directories the OS hands out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
	/// Settings file.
	pub config_dir: PathBuf,
	/// Database and other data that must survive.
	pub data_dir: PathBuf,
	/// Avatars, icons and previews that can be thrown away.
	pub cache_dir: PathBuf,
}

impl Paths {
	pub fn new(
		config_dir: impl Into<PathBuf>,
		data_dir: impl Into<PathBuf>,
		cache_dir: impl Into<PathBuf>,
	) -> Self {
		Self {
			config_dir: config_dir.into(),
			data_dir: data_dir.into(),
			cache_dir: cache_dir.into(),
		}
	}

	/// All three directories below one root. Used by tests and portable installs.
	pub fn under(root: impl AsRef<Path>) -> Self {
		let root = root.as_ref();
		Self::new(root.join("config"), root.join("data"), root.join("cache"))
	}

	/// The standard per-user directories on macOS, Windows and Linux.
	pub fn desktop() -> Result<Self> {
		let dirs = directories::ProjectDirs::from("", "", "Teas").ok_or(Error::NoPlatformDirs)?;
		Ok(Self::new(dirs.config_dir(), dirs.data_dir(), dirs.cache_dir()))
	}

	pub fn create_all(&self) -> Result<()> {
		for dir in [&self.config_dir, &self.data_dir, &self.cache_dir] {
			std::fs::create_dir_all(dir)?;
		}
		Ok(())
	}

	pub fn settings_file(&self) -> PathBuf {
		self.config_dir.join("settings.toml")
	}

	pub fn database_file(&self) -> PathBuf {
		self.data_dir.join("teas.sqlite3")
	}
}
