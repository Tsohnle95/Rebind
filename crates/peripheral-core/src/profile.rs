//! Versioned portable profiles.
//!
//! Portable values (colors, DPI presets, bindings) are deliberately separate
//! from local device identity and OS grants: a profile can move between
//! machines, while the mapping "this physical device uses that profile" is
//! local state stored elsewhere. Profiles are schema-versioned and validated
//! before use; unknown future fields are preserved by serde's default
//! behaviour only where explicitly marked.

use serde::{Deserialize, Serialize};

use crate::codec::{CodecError, Rgb};
use crate::ids::Model;

/// Bumped only for breaking changes; a loader must refuse an unknown newer
/// schema instead of guessing.
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProfileStore {
    pub schema_version: u32,
    #[serde(default)]
    pub profiles: Vec<Profile>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub model: Model,
    pub name: String,
    pub settings: Settings,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "model", content = "values", rename_all = "kebab-case")]
pub enum Settings {
    Sensei310(SenseiSettings),
    K95Platinum(K95Settings),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SenseiSettings {
    pub logo: Rgb,
    pub wheel: Rgb,
    pub dpi_preset_1: u16,
    pub dpi_preset_2: u16,
    #[serde(default)]
    pub dpi_preset_3: Option<u16>,
    #[serde(default)]
    pub dpi_preset_4: Option<u16>,
}

impl Default for SenseiSettings {
    fn default() -> Self {
        Self {
            logo: Rgb::BLACK,
            wheel: Rgb::BLACK,
            dpi_preset_1: 800,
            dpi_preset_2: 1600,
            dpi_preset_3: None,
            dpi_preset_4: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct K95Settings {
    pub static_color: Rgb,
}

impl Default for K95Settings {
    fn default() -> Self {
        Self {
            static_color: Rgb::BLACK,
        }
    }
}

impl Settings {
    pub const fn model(&self) -> Model {
        match self {
            Self::Sensei310(_) => Model::Sensei310,
            Self::K95Platinum(_) => Model::K95Platinum,
        }
    }
}

impl Profile {
    pub fn new(id: impl Into<String>, name: impl Into<String>, settings: Settings) -> Self {
        Self {
            id: id.into(),
            model: settings.model(),
            name: name.into(),
            settings,
        }
    }

    /// Validate every portable value. Ranges mirror the device codecs so a
    /// profile can never hold a value we would refuse to encode.
    pub fn validate(&self) -> Result<(), CodecError> {
        if self.id.trim().is_empty() {
            return Err(CodecError::Invalid("profile id is empty".into()));
        }
        if self.name.trim().is_empty() {
            return Err(CodecError::Invalid("profile name is empty".into()));
        }
        if self.settings.model() != self.model {
            return Err(CodecError::Invalid(format!(
                "profile model {} does not match its settings ({})",
                self.model,
                self.settings.model()
            )));
        }
        match &self.settings {
            Settings::Sensei310(sensei) => {
                for (label, dpi) in [
                    ("dpi_preset_1", sensei.dpi_preset_1),
                    ("dpi_preset_2", sensei.dpi_preset_2),
                ] {
                    if !(100..=12_000).contains(&dpi) {
                        return Err(CodecError::OutOfRange {
                            field: label,
                            value: i64::from(dpi),
                            min: 100,
                            max: 12_000,
                        });
                    }
                    if dpi % 100 != 0 {
                        return Err(CodecError::NotStepped {
                            field: label,
                            value: u32::from(dpi),
                            step: 100,
                        });
                    }
                }
                for (label, dpi) in [
                    ("dpi_preset_3", sensei.dpi_preset_3),
                    ("dpi_preset_4", sensei.dpi_preset_4),
                ] {
                    if let Some(dpi) = dpi
                        && !(100..=12_000).contains(&dpi)
                    {
                        return Err(CodecError::OutOfRange {
                            field: label,
                            value: i64::from(dpi),
                            min: 100,
                            max: 12_000,
                        });
                    }
                }
            }
            Settings::K95Platinum(_) => {}
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("profile store schema {found} is newer than the supported schema {supported}")]
    UnsupportedSchema { found: u32, supported: u32 },
    #[error("profile store is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
}

impl ProfileStore {
    pub fn new() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            profiles: Vec::new(),
        }
    }

    pub fn from_json(text: &str) -> Result<Self, StoreError> {
        let store: Self = serde_json::from_str(text)?;
        if store.schema_version > SCHEMA_VERSION {
            return Err(StoreError::UnsupportedSchema {
                found: store.schema_version,
                supported: SCHEMA_VERSION,
            });
        }
        Ok(store)
    }

    pub fn to_json(&self) -> Result<String, StoreError> {
        let mut text = serde_json::to_string_pretty(self)?;
        text.push('\n');
        Ok(text)
    }

    /// Insert or replace by id. The profile is validated first.
    pub fn upsert(&mut self, profile: Profile) -> Result<(), CodecError> {
        profile.validate()?;
        match self.profiles.iter_mut().find(|p| p.id == profile.id) {
            Some(existing) => *existing = profile,
            None => self.profiles.push(profile),
        }
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|profile| profile.id == id)
    }

    /// Find a profile by the user-visible name for a specific model
    /// (case-insensitive).
    pub fn find_named(&self, model: Model, name: &str) -> Option<&Profile> {
        self.profiles_for(model)
            .find(|profile| profile.name.eq_ignore_ascii_case(name.trim()))
    }

    /// Names of stored profiles for a model, in insertion order.
    pub fn names_for(&self, model: Model) -> Vec<String> {
        self.profiles_for(model)
            .map(|profile| profile.name.clone())
            .collect()
    }

    pub fn profiles_for(&self, model: Model) -> impl Iterator<Item = &Profile> {
        self.profiles.iter().filter(move |p| p.model == model)
    }

    pub fn validate(&self) -> Vec<(String, CodecError)> {
        self.profiles
            .iter()
            .filter_map(|profile| {
                profile
                    .validate()
                    .err()
                    .map(|error| (profile.id.clone(), error))
            })
            .collect()
    }
}

impl Default for ProfileStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sensei_profile(dpi1: u16, dpi2: u16) -> Profile {
        Profile::new(
            "p1",
            "Daily",
            Settings::Sensei310(SenseiSettings {
                logo: Rgb::RED,
                wheel: Rgb::BLUE,
                dpi_preset_1: dpi1,
                dpi_preset_2: dpi2,
                dpi_preset_3: None,
                dpi_preset_4: None,
            }),
        )
    }

    #[test]
    fn store_round_trips_with_readable_values() {
        let mut store = ProfileStore::new();
        store.upsert(sensei_profile(800, 1600)).unwrap();
        let json = store.to_json().unwrap();
        assert!(json.contains("\"#ff0000\""));
        assert!(json.contains("\"schema_version\": 1"));
        let back = ProfileStore::from_json(&json).unwrap();
        assert_eq!(back, store);
    }

    #[test]
    fn dpi_values_outside_the_sensor_range_are_rejected() {
        assert!(sensei_profile(50, 1600).validate().is_err());
        assert!(sensei_profile(12_100, 1600).validate().is_err());
        assert!(sensei_profile(850, 1600).validate().is_err());
        assert!(sensei_profile(800, 12_000).validate().is_ok());
    }

    #[test]
    fn model_and_settings_must_agree() {
        let mut profile = sensei_profile(800, 1600);
        profile.model = Model::K95Platinum;
        assert!(profile.validate().is_err());
    }

    #[test]
    fn a_newer_schema_is_refused_instead_of_guessed() {
        let json = r#"{"schema_version": 99, "profiles": []}"#;
        assert!(matches!(
            ProfileStore::from_json(json),
            Err(StoreError::UnsupportedSchema { found: 99, .. })
        ));
    }

    #[test]
    fn upsert_replaces_by_id_and_rejects_invalid_values() {
        let mut store = ProfileStore::new();
        store.upsert(sensei_profile(800, 1600)).unwrap();
        store.upsert(sensei_profile(1200, 2400)).unwrap();
        assert_eq!(store.profiles.len(), 1);
        match &store.profiles[0].settings {
            Settings::Sensei310(settings) => assert_eq!(settings.dpi_preset_1, 1200),
            _ => panic!("wrong settings variant"),
        }
        assert!(store.upsert(sensei_profile(0, 0)).is_err());
    }

    #[test]
    fn find_named_is_case_insensitive_and_model_scoped() {
        let mut store = ProfileStore::new();
        store.upsert(sensei_profile(800, 1600)).unwrap();
        assert!(store.find_named(Model::Sensei310, "daily").is_some());
        assert!(store.find_named(Model::Sensei310, "  Daily  ").is_some());
        assert!(store.find_named(Model::K95Platinum, "Daily").is_none());
        assert_eq!(store.names_for(Model::Sensei310), vec!["Daily".to_string()]);
        assert!(store.names_for(Model::K95Platinum).is_empty());
    }

    #[test]
    fn corrupt_profiles_are_reported_per_entry() {
        let mut store = ProfileStore::new();
        store.upsert(sensei_profile(800, 1600)).unwrap();
        store.profiles[0].id = String::new();
        assert_eq!(store.validate().len(), 1);
    }
}
