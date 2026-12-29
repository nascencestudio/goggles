//! Where things live on disk, and user settings.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::fsutil;

#[derive(Debug, Clone)]
pub struct Paths {
    /// settings.json
    pub config_dir: PathBuf,
    /// library cache, install records, wine prefixes, logs
    pub data_dir: PathBuf,
    /// cover images
    pub cache_dir: PathBuf,
}

impl Paths {
    pub fn discover() -> Result<Self> {
        let dirs = directories::ProjectDirs::from("", "", "goggles")
            .ok_or_else(|| Error::Install("cannot determine home directory".into()))?;
        let paths = Paths {
            config_dir: dirs.config_dir().to_path_buf(),
            data_dir: dirs.data_dir().to_path_buf(),
            cache_dir: dirs.cache_dir().to_path_buf(),
        };
        paths.ensure()?;
        Ok(paths)
    }

    /// For tests: everything under one directory.
    pub fn under(root: &std::path::Path) -> Result<Self> {
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
        };
        paths.ensure()?;
        Ok(paths)
    }

    fn ensure(&self) -> Result<()> {
        for d in [
            &self.config_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.covers_dir(),
            &self.logs_dir(),
        ] {
            fsutil::create_private_dir(d)?;
        }
        Ok(())
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.json")
    }
    pub fn library_file(&self) -> PathBuf {
        self.data_dir.join("library.json")
    }
    pub fn installed_file(&self) -> PathBuf {
        self.data_dir.join("installed.json")
    }
    pub fn extras_file(&self) -> PathBuf {
        self.data_dir.join("extras.json")
    }
    /// What each game's cloud saves looked like at the last sync, and the
    /// backups of saves a sync replaced.
    pub fn cloud_dir(&self) -> PathBuf {
        self.data_dir.join("cloud-saves")
    }
    pub fn protondb_file(&self) -> PathBuf {
        self.cache_dir.join("protondb.json")
    }
    pub fn covers_dir(&self) -> PathBuf {
        self.cache_dir.join("covers")
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }
    pub fn prefixes_dir(&self) -> PathBuf {
        self.data_dir.join("prefixes")
    }
    pub fn default_install_root() -> PathBuf {
        directories::UserDirs::new()
            .map(|u| u.home_dir().join("Games").join("GOG"))
            .unwrap_or_else(|| PathBuf::from("Games/GOG"))
    }
}

/// How to run Windows games on Linux. Deliberately an enum, not a free-form
/// command string: the UI can pick a runner but never inject a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Runner {
    /// umu-run if available, otherwise wine.
    #[default]
    Auto,
    Umu,
    Wine,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub install_root: PathBuf,
    /// Parallel installer-file downloads per game (1..=8).
    pub parallel_files: u8,
    /// Games downloading at the same time (1..=4).
    pub parallel_games: u8,
    /// Preferred installer language code, e.g. "en".
    pub language: String,
    /// Keep downloaded installers after a successful install.
    pub keep_installers: bool,
    /// Refuse to install files GOG publishes no checksum for.
    pub require_checksums: bool,
    pub runner: Runner,
    /// Show ProtonDB ratings for games that need Proton (asks
    /// protondb.com about each such game opened).
    pub protondb: bool,
    /// Closing the window leaves Goggles running in the tray (if there is
    /// one); otherwise it quits.
    pub close_to_tray: bool,
    /// Ask GitHub whether there's a newer Goggles.
    pub check_updates: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            install_root: Paths::default_install_root(),
            parallel_files: 4,
            parallel_games: 2,
            language: "en".into(),
            keep_installers: false,
            require_checksums: false,
            runner: Runner::Auto,
            protondb: true,
            close_to_tray: true,
            check_updates: true,
        }
    }
}

impl Settings {
    pub fn load(paths: &Paths) -> Self {
        let mut s: Settings = fsutil::load_json_or_default(&paths.settings_file());
        s.clamp();
        s
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        fsutil::save_json(&paths.settings_file(), self)
    }

    pub fn clamp(&mut self) {
        self.parallel_files = self.parallel_files.clamp(1, 8);
        self.parallel_games = self.parallel_games.clamp(1, 4);
        if !self.install_root.is_absolute() {
            self.install_root = Paths::default_install_root();
        }
        let lang_ok = (2..=5).contains(&self.language.len())
            && self
                .language
                .chars()
                .all(|c| c.is_ascii_alphabetic() || c == '-');
        if !lang_ok {
            self.language = "en".into();
        }
    }
}

/// The part of settings the UI may change directly. The install root is not
/// here: it only changes through a native folder picker.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SettingsPatch {
    pub parallel_files: Option<u8>,
    pub parallel_games: Option<u8>,
    pub language: Option<String>,
    pub keep_installers: Option<bool>,
    pub require_checksums: Option<bool>,
    pub runner: Option<Runner>,
    pub protondb: Option<bool>,
    pub close_to_tray: Option<bool>,
    pub check_updates: Option<bool>,
}

impl Settings {
    pub fn apply(&mut self, p: SettingsPatch) {
        if let Some(v) = p.parallel_files {
            self.parallel_files = v;
        }
        if let Some(v) = p.parallel_games {
            self.parallel_games = v;
        }
        if let Some(v) = p.language {
            self.language = v;
        }
        if let Some(v) = p.keep_installers {
            self.keep_installers = v;
        }
        if let Some(v) = p.require_checksums {
            self.require_checksums = v;
        }
        if let Some(v) = p.runner {
            self.runner = v;
        }
        if let Some(v) = p.protondb {
            self.protondb = v;
        }
        if let Some(v) = p.close_to_tray {
            self.close_to_tray = v;
        }
        if let Some(v) = p.check_updates {
            self.check_updates = v;
        }
        self.clamp();
    }
}
