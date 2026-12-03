//! Small persistent settings, kept as JSON in the config directory.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub folders: Vec<PathBuf>,
    /// 0..1, as shown on the slider (gain is its cube).
    pub volume: f64,
    /// "spectrum" or "levels".
    pub graph: String,
    /// Look up missing album covers (and radio songs' covers) online.
    pub online_covers: bool,
    /// Play the queue in a random order.
    pub shuffle: bool,
    pub repeat: crate::queue::Repeat,
}

impl Default for Settings {
    fn default() -> Self {
        let music = gtk::glib::user_special_dir(gtk::glib::UserDirectory::Music);
        Settings {
            folders: music.into_iter().filter(|p| p.is_dir()).collect(),
            volume: 0.8,
            graph: "spectrum".into(),
            online_covers: true,
            shuffle: false,
            repeat: Default::default(),
        }
    }
}

/// Where Muzik keeps its files. MUZIK_HOME puts all of them under one
/// directory (used by tests so they never touch the real library).
pub struct Dirs {
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
}

impl Dirs {
    pub fn get() -> Dirs {
        if let Some(home) = std::env::var_os("MUZIK_HOME") {
            let home = PathBuf::from(home);
            return Dirs { config: home.join("config"), data: home.join("data"), cache: home.join("cache") };
        }
        Dirs {
            config: gtk::glib::user_config_dir().join("muzik"),
            data: gtk::glib::user_data_dir().join("muzik"),
            cache: gtk::glib::user_cache_dir().join("muzik"),
        }
    }

    pub fn library_db(&self) -> PathBuf {
        self.data.join("library.db")
    }

    pub fn art(&self) -> PathBuf {
        self.cache.join("art")
    }

    fn settings_file(&self) -> PathBuf {
        self.config.join("settings.json")
    }

    pub fn load_settings(&self) -> Settings {
        std::fs::read(self.settings_file())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save_settings(&self, s: &Settings) {
        let _ = std::fs::create_dir_all(&self.config);
        let tmp = self.settings_file().with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_vec_pretty(s).unwrap()).is_ok() {
            let _ = std::fs::rename(tmp, self.settings_file());
        }
    }
}
