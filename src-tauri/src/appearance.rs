use std::{collections::BTreeMap, fs, io, path::Path};
use serde::{Deserialize, Serialize};
use crate::monitors::Monitor;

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

/// What this island does while another app is fullscreen on its own monitor.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FullscreenMode {
    #[default]
    Hide,
    Strip,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Activation {
    #[default]
    Hover,
    Click,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Appearance {
    pub width: u32,
    pub height: u32,
    pub color: u32,
    pub blur: bool,
    pub font: FontId,
    /// Hide the resting capsule; activation still follows this profile's policy.
    pub auto_hide: bool,
    pub fullscreen: FullscreenMode,
    pub activation: Activation,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            width: 380, height: 42, color: 0, blur: false, font: FontId::Nunito,
            auto_hide: false, fullscreen: FullscreenMode::Hide, activation: Activation::Hover,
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
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct MonitorProfile {
    pub enabled: bool,
    pub appearance: Appearance,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Profiles {
    /// Immutable migration template: enabling another monitor never copies a
    /// different monitor's later edits into that new profile.
    pub default: Appearance,
    pub profiles: BTreeMap<String, MonitorProfile>,
}

#[derive(Deserialize)]
struct LegacyAppearance {
    #[serde(flatten)]
    appearance: Appearance,
    #[serde(default)]
    monitor: u32,
}

fn primary(monitors: &[Monitor]) -> Option<&Monitor> {
    monitors.iter().find(|monitor| monitor.primary).or_else(|| monitors.first())
}

impl Profiles {
    fn migrate(legacy: LegacyAppearance, monitors: &[Monitor]) -> Self {
        let selected = if legacy.monitor == 0 { None } else {
            monitors.iter().find(|monitor| monitor.device_name.rsplit("DISPLAY").next()
                .and_then(|number| number.parse::<u32>().ok()) == Some(legacy.monitor))
        }.or_else(|| primary(monitors));
        let profiles = monitors.iter().map(|monitor| (monitor.id.clone(), MonitorProfile {
            enabled: selected.is_some_and(|selected| selected.id == monitor.id),
            appearance: legacy.appearance,
        })).collect();
        Self { default: legacy.appearance, profiles }
    }

    pub fn load(path: &Path, legacy_path: &Path, monitors: &[Monitor]) -> io::Result<Self> {
        let mut profiles = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice::<Self>(&bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let legacy = match fs::read(legacy_path) {
                    Ok(bytes) => serde_json::from_slice::<LegacyAppearance>(&bytes)
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => LegacyAppearance {
                        appearance: Appearance::default(), monitor: 0,
                    },
                    Err(error) => return Err(error),
                };
                Self::migrate(legacy, monitors)
            }
            Err(error) => return Err(error),
        };
        profiles.default.validate().map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        for profile in profiles.profiles.values() {
            profile.appearance.validate().map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        }
        profiles.connect(monitors);
        profiles.save(path)?;
        Ok(profiles)
    }

    /// Keep absent profiles intact. If every enabled screen was unplugged, open
    /// the connected primary's own profile rather than moving an absent island.
    pub fn connect(&mut self, monitors: &[Monitor]) -> bool {
        let mut changed = false;
        for monitor in monitors {
            if !self.profiles.contains_key(&monitor.id) {
                self.profiles.insert(monitor.id.clone(), MonitorProfile { enabled: false, appearance: self.default });
                changed = true;
            }
        }
        if !monitors.iter().any(|monitor| self.profiles.get(&monitor.id).is_some_and(|profile| profile.enabled)) {
            if let Some(monitor) = primary(monitors) {
                self.profiles.get_mut(&monitor.id).expect("El perfil conectado existe").enabled = true;
                changed = true;
            }
        }
        changed
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool, connected: &[Monitor]) -> Result<(), String> {
        if !connected.iter().any(|monitor| monitor.id == id) {
            return Err("La pantalla seleccionada ya no está conectada.".into());
        }
        if !enabled && !connected.iter().any(|monitor| monitor.id != id
            && self.profiles.get(&monitor.id).is_some_and(|profile| profile.enabled)) {
            return Err("Debe permanecer al menos una isla activa en las pantallas conectadas.".into());
        }
        let profile = self.profiles.entry(id.into()).or_insert(MonitorProfile { enabled: false, appearance: self.default });
        profile.enabled = enabled;
        Ok(())
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(directory) = path.parent() { fs::create_dir_all(directory)?; }
        let bytes = serde_json::to_vec(self)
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
    use super::{Activation, Appearance, FontId, LegacyAppearance, Profiles};
    use crate::monitors::Monitor;

    fn monitor(id: &str, number: u32, primary: bool) -> Monitor {
        Monitor { id: id.into(), name: id.into(), device_name: format!(r"\\.\DISPLAY{number}"),
            primary, x: if primary { 0 } else { -1920 }, y: 0, width: 1920, height: 1080, dpi: 96 }
    }

    #[test]
    fn legacy_dimensions_keep_default_appearance() {
        let appearance: Appearance = serde_json::from_str(r#"{"width":512,"height":56}"#).unwrap();
        assert_eq!(appearance, Appearance { width: 512, height: 56, ..Appearance::default() });
        assert_eq!(appearance.activation, Activation::Hover);
    }

    #[test]
    fn appearance_validates_color_and_font_whitelist() {
        assert!(Appearance { color: 0xFF_FFFF, ..Appearance::default() }.validate().is_ok());
        assert!(Appearance { color: 0x100_0000, ..Appearance::default() }.validate().is_err());
        assert_eq!(serde_json::from_str::<FontId>(r#""trebuchet""#).unwrap(), FontId::Trebuchet);
        assert!(serde_json::from_str::<FontId>(r#""untrusted font""#).is_err());
    }

    #[test]
    fn migration_routes_legacy_display_and_removes_numeric_monitor() {
        let monitors = [monitor("physical-a", 1, true), monitor("physical-b", 4, false)];
        let legacy = serde_json::from_str::<LegacyAppearance>(r#"{"monitor":4,"width":512}"#).unwrap();
        let profiles = Profiles::migrate(legacy, &monitors);
        assert!(!profiles.profiles["physical-a"].enabled);
        assert!(profiles.profiles["physical-b"].enabled);
        assert_eq!(profiles.profiles["physical-b"].appearance.width, 512);
        assert!(serde_json::to_value(profiles).unwrap()["default"].get("monitor").is_none());
    }

    #[test]
    fn fresh_install_enables_primary_only() {
        let monitors = [monitor("secondary", 1, false), monitor("primary", 2, true)];
        let profiles = Profiles::migrate(LegacyAppearance { appearance: Appearance::default(), monitor: 0 }, &monitors);
        assert!(!profiles.profiles["secondary"].enabled);
        assert!(profiles.profiles["primary"].enabled);
    }

    #[test]
    fn profiles_survive_reordering_disconnect_and_new_profile_creation() {
        let a = monitor("a", 1, true);
        let b = monitor("b", 2, false);
        let mut profiles = Profiles::migrate(LegacyAppearance { appearance: Appearance::default(), monitor: 0 }, &[a.clone(), b.clone()]);
        profiles.profiles.get_mut("a").unwrap().appearance.width = 500;
        profiles.set_enabled("b", true, &[a.clone(), b.clone()]).unwrap();
        profiles.profiles.get_mut("b").unwrap().appearance.activation = Activation::Click;
        profiles.connect(&[b.clone(), monitor("c", 3, true)]);
        assert!(profiles.profiles["a"].enabled);
        assert_eq!(profiles.profiles["a"].appearance.width, 500);
        assert_eq!(profiles.profiles["b"].appearance.width, 380);
        assert_eq!(profiles.profiles["c"].appearance, Appearance::default());
        profiles.connect(&[b.clone(), a.clone()]);
        assert_eq!(profiles.profiles["b"].appearance.activation, Activation::Click);
        profiles.set_enabled("a", false, &[a.clone(), b.clone()]).unwrap();
        assert!(profiles.set_enabled("b", false, &[a, b]).is_err());
    }

    #[test]
    fn unplugged_legacy_display_uses_primary_without_duplicate_profiles() {
        let monitors = [monitor("current-primary", 2, true), monitor("other", 3, false)];
        let legacy = serde_json::from_str::<LegacyAppearance>(r#"{"monitor":9,"blur":true,"font":"inter","auto_hide":true}"#).unwrap();
        let profiles = Profiles::migrate(legacy, &monitors);
        assert!(profiles.profiles["current-primary"].enabled);
        assert!(!profiles.profiles["other"].enabled);
        assert_eq!(profiles.profiles.len(), 2);
        assert!(profiles.profiles["current-primary"].appearance.blur);
        assert_eq!(profiles.profiles["current-primary"].appearance.font, FontId::Inter);
        assert!(profiles.profiles["current-primary"].appearance.auto_hide);
    }

    #[test]
    fn disconnected_profiles_roundtrip_without_becoming_primary_aliases() {
        let absent = monitor("unplugged", 5, true);
        let connected = monitor("new-primary", 1, true);
        let mut profiles = Profiles::migrate(LegacyAppearance { appearance: Appearance::default(), monitor: 0 }, &[absent.clone()]);
        profiles.profiles.get_mut("unplugged").unwrap().appearance.color = 0x123456;
        profiles.connect(&[connected.clone()]);
        assert!(profiles.profiles["unplugged"].enabled);
        assert!(profiles.profiles["new-primary"].enabled);
        assert_eq!(profiles.profiles["new-primary"].appearance.color, 0);
        let restored: Profiles = serde_json::from_slice(&serde_json::to_vec(&profiles).unwrap()).unwrap();
        assert_eq!(restored, profiles);
        profiles.connect(&[connected, absent]);
        assert_eq!(profiles.profiles["unplugged"].appearance.color, 0x123456);
        assert!(profiles.set_enabled("not-connected", true, &[]).is_err());
    }

    #[test]
    fn explicitly_enabling_new_screen_does_not_change_other_profiles() {
        let a = monitor("absent-enabled", 1, true);
        let b = monitor("connected-disabled", 2, false);
        let c = monitor("new-screen", 3, true);
        let mut profiles = Profiles::migrate(LegacyAppearance { appearance: Appearance::default(), monitor: 0 }, &[a, b.clone()]);
        let untouched = profiles.profiles["connected-disabled"].clone();
        profiles.set_enabled("new-screen", true, &[b, c]).unwrap();
        assert_eq!(profiles.profiles["connected-disabled"], untouched);
        assert!(profiles.profiles["absent-enabled"].enabled);
        assert!(profiles.profiles["new-screen"].enabled);
        assert_eq!(profiles.profiles["new-screen"].appearance, profiles.default);
    }
}
