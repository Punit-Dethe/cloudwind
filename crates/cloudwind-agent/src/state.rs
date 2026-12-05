use std::{fs, path::{Path, PathBuf}};

/// Resumable LAN transfers and their idempotency receipts share this state directory.
pub struct State {
    pub(crate) lan_dir: PathBuf,
}

impl State {
    pub fn load(dir: &Path) -> std::io::Result<Self> {
        let lan_dir = dir.join("lan");
        fs::create_dir_all(&lan_dir)?;
        Ok(Self { lan_dir })
    }

    pub fn lan_drop_part_path(&self, transfer_key: &str) -> PathBuf {
        self.lan_dir.join(format!("drop-{transfer_key}.part"))
    }
}
