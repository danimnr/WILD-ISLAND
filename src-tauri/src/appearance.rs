use std::{fs, io, path::Path};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FontId {
    #[default]
    Nunito,
    Segoe,
    Inter,
    Jetbrains,
    Arial,
    Georgia,
    Trebuchet,
    Consolas,
}

/// What the island does while another app is fullscreen on the primary monitor.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FullscreenMode {
    #[default]
    Hide,
    Strip,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Appearance {
    pub width: u32,
    pub height: u32,
    pub color: u32,
    pub blur: bool,
    pub font: FontId,
    /// Hide the capsule entirely until the pointer rests on the top-edge hot zone.
    pub auto_hide: bool,
    pub fullscreen: FullscreenMode,
    /// Windows display number (`\\.\DISPLAYn`) hosting the island; 0 = primary monitor.
    pub monitor: u32,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            width: 380, height: 42, color: 0, blur: false, font: FontId::Nunito,
            auto_hide: false, fullscreen: FullscreenMode::Hide, monitor: 0,
        }
    }
}

impl Appearance {
    pub fn validate(self) -> Result<Self, String> {
        if !(280..=560).contains(&self.width) || !(32..=64).contains(&self.height) {
            return Err("El ancho debe estar entre 280 y 560 px y el alto entre 32 y 64 px.".into());
        }
        if self.color > 0xFF_FFFF {
            return Err("El color debe estar entre #000000 y #FFFFFF.".into());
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

#[cfg(test)]
mod tests {
    use super::{Appearance, FontId};

    #[test]
    fn legacy_dimensions_keep_default_appearance() {
        let appearance: Appearance = serde_json::from_str(r#"{"width":512,"height":56}"#).unwrap();
        assert_eq!(appearance, Appearance { width: 512, height: 56, ..Appearance::default() });
    }

    #[test]
    fn appearance_validates_color_and_font_whitelist() {
        assert!(Appearance { color: 0xFF_FFFF, ..Appearance::default() }.validate().is_ok());
        assert!(Appearance { color: 0x100_0000, ..Appearance::default() }.validate().is_err());
        assert_eq!(serde_json::from_str::<FontId>(r#""trebuchet""#).unwrap(), FontId::Trebuchet);
        assert!(serde_json::from_str::<FontId>(r#""untrusted font""#).is_err());
    }
}
