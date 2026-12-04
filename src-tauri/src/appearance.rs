use std::{fs, io, path::Path};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Appearance {
    pub width: u32,
    pub height: u32,
}

impl Default for Appearance {
    fn default() -> Self { Self { width: 380, height: 42 } }
}

impl Appearance {
    pub fn validate(self) -> Result<Self, String> {
        if !(280..=560).contains(&self.width) || !(32..=64).contains(&self.height) {
            return Err("El ancho debe estar entre 280 y 560 px y el alto entre 32 y 64 px.".into());
        }
        Ok(self)
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let appearance: Self = serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        appearance.validate().map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    pub fn save(self, path: &Path) -> io::Result<()> {
        if let Some(directory) = path.parent() { fs::create_dir_all(directory)?; }
        let bytes = serde_json::to_vec(&self)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let temporary = path.with_extension("json.tmp");
        fs::write(&temporary, bytes)?;
        if let Err(error) = fs::rename(&temporary, path) {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        Ok(())
    }
}
