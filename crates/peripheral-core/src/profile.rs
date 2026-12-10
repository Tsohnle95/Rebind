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

/// Maximum number of quick-palette colours saved per device.
pub const MAX_PALETTE_COLORS: usize = 10;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProfileStore {
    pub schema_version: u32,
    #[serde(default)]
    pub profiles: Vec<Profile>,
    /// User-saved quick-palette colours per device. Additive in schema 1:
    /// files written before it existed simply omit the key (see
    /// [`ProfileStore::palette`]).
    #[serde(default)]
    pub palettes: Vec<DevicePalette>,
}

/// The quick-palette colours saved for one device, in insertion order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DevicePalette {
    pub model: Model,
    #[serde(default)]
    pub colors: Vec<Rgb>,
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

/// The stored colour is preserved when the lights are off, so the default for
/// a store written before this field existed is "enabled": an older profile
/// must keep lighting the mouse exactly as it did.
fn lighting_enabled_by_default() -> bool {
    true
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
    /// Per-profile lighting switch. When false the stored `logo`/`wheel`
    /// colours are kept for when it is turned back on, but Apply sends black.
    #[serde(default = "lighting_enabled_by_default")]
    pub lighting_enabled: bool,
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
            lighting_enabled: lighting_enabled_by_default(),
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

#[derive(Debug, thiserror::Error)]
pub enum PaletteError {
    #[error("quick palette for {model} already holds the maximum of {max} colors")]
    Full { model: Model, max: usize },
}

impl ProfileStore {
    pub fn new() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            profiles: Vec::new(),
            palettes: Vec::new(),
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

    /// Forget every stored profile of `model` named `name`.
    ///
    /// The name is matched the way [`ProfileStore::find_named`] matches it:
    /// case-insensitively, around surrounding whitespace, and only within
    /// `model`. Profiles of other models that happen to share the name, and
    /// other names of the same model, are left exactly as they were.
    ///
    /// Returns the first removed profile, or `None` when nothing matched (in
    /// which case the store is untouched). More than one profile can carry the
    /// same name only if a hand-edited store says so; all of them go, and the
    /// returned profile still describes what was deleted.
    pub fn remove_named(&mut self, model: Model, name: &str) -> Option<Profile> {
        let wanted = name.trim();
        let mut removed = None;
        self.profiles.retain(|profile| {
            let matches = profile.model == model && profile.name.eq_ignore_ascii_case(wanted);
            if matches && removed.is_none() {
                removed = Some(profile.clone());
            }
            !matches
        });
        removed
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

    /// Quick-palette colours saved for `model`, in insertion order. An
    /// unknown device, or a store written before palettes existed, yields an
    /// empty slice.
    pub fn palette(&self, model: Model) -> &[Rgb] {
        self.palettes
            .iter()
            .find(|palette| palette.model == model)
            .map_or(&[], |palette| palette.colors.as_slice())
    }

    /// Save `color` to `model`'s quick palette. Saving a colour that is
    /// already present is a no-op and still `Ok`; at [`MAX_PALETTE_COLORS`]
    /// the palette is left unchanged and [`PaletteError::Full`] is returned.
    /// The device entry is created on first use and is never shared between
    /// models.
    pub fn add_palette_color(&mut self, model: Model, color: Rgb) -> Result<(), PaletteError> {
        let palette = self.palette_entry(model);
        if palette.colors.contains(&color) {
            return Ok(());
        }
        if palette.colors.len() >= MAX_PALETTE_COLORS {
            return Err(PaletteError::Full {
                model,
                max: MAX_PALETTE_COLORS,
            });
        }
        palette.colors.push(color);
        Ok(())
    }

    /// Forget `color` in `model`'s quick palette. An unknown colour or an
    /// unknown device is a no-op; the device entry disappears with its last
    /// colour.
    pub fn remove_palette_color(&mut self, model: Model, color: Rgb) {
        let Some(index) = self
            .palettes
            .iter()
            .position(|palette| palette.model == model)
        else {
            return;
        };
        let colors = &mut self.palettes[index].colors;
        let before = colors.len();
        colors.retain(|saved| *saved != color);
        if colors.len() != before && colors.is_empty() {
            self.palettes.remove(index);
        }
    }

    /// Mutable palette entry for `model`, created on first use.
    fn palette_entry(&mut self, model: Model) -> &mut DevicePalette {
        let index = match self
            .palettes
            .iter()
            .position(|palette| palette.model == model)
        {
            Some(index) => index,
            None => {
                self.palettes.push(DevicePalette {
                    model,
                    colors: Vec::new(),
                });
                self.palettes.len() - 1
            }
        };
        &mut self.palettes[index]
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
                lighting_enabled: true,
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

    /// A profile with an explicit id and name, so a test can put several
    /// profiles (including duplicate names) into one store.
    fn profile_with(id: &str, model: Model, name: &str) -> Profile {
        let settings = match model {
            Model::Sensei310 => Settings::Sensei310(SenseiSettings::default()),
            Model::K95Platinum => Settings::K95Platinum(K95Settings::default()),
        };
        Profile::new(id, name, settings)
    }

    #[test]
    fn remove_named_removes_the_matching_profiles_of_that_model_only() {
        let mut store = ProfileStore::new();
        // Two same-named profiles for the mouse prove every match goes; the
        // keyboard's "Daily" and the mouse's other name prove scope.
        store
            .upsert(profile_with("s1", Model::Sensei310, "Daily"))
            .unwrap();
        store
            .upsert(profile_with("s2", Model::Sensei310, "Daily"))
            .unwrap();
        store
            .upsert(profile_with("s3", Model::Sensei310, "Aim"))
            .unwrap();
        store
            .upsert(profile_with("k1", Model::K95Platinum, "Daily"))
            .unwrap();
        store
            .upsert(profile_with("k2", Model::K95Platinum, "Gaming"))
            .unwrap();

        let removed = store
            .remove_named(Model::Sensei310, "  dAiLy  ")
            .expect("a matching profile must be returned");
        assert_eq!(removed.name, "Daily");
        assert_eq!(removed.model, Model::Sensei310);

        assert_eq!(store.names_for(Model::Sensei310), vec!["Aim".to_string()]);
        assert_eq!(
            store.names_for(Model::K95Platinum),
            vec!["Daily".to_string(), "Gaming".to_string()],
            "the other model's same-named profile must survive"
        );
        assert!(store.get("s1").is_none());
        assert!(store.get("s2").is_none());
        assert!(store.get("s3").is_some(), "another name must survive");
        assert!(store.get("k1").is_some(), "another model must survive");
        assert!(store.get("k2").is_some());
    }

    #[test]
    fn remove_named_returns_none_and_changes_nothing_for_an_unknown_name() {
        let mut store = ProfileStore::new();
        store
            .upsert(profile_with("s1", Model::Sensei310, "Daily"))
            .unwrap();
        store
            .upsert(profile_with("k1", Model::K95Platinum, "Daily"))
            .unwrap();
        let before = store.clone();

        assert!(store.remove_named(Model::Sensei310, "Nope").is_none());
        // The right name on the wrong model is unknown too.
        assert!(store.remove_named(Model::K95Platinum, "Aim").is_none());
        assert_eq!(store, before, "an unknown name must not disturb the store");
    }

    #[test]
    fn a_store_round_trips_after_a_removal() {
        let mut store = ProfileStore::new();
        store
            .upsert(profile_with("s1", Model::Sensei310, "Daily"))
            .unwrap();
        store
            .upsert(profile_with("s2", Model::Sensei310, "Aim"))
            .unwrap();
        store
            .upsert(profile_with("k1", Model::K95Platinum, "Daily"))
            .unwrap();
        store.remove_named(Model::Sensei310, "Daily").unwrap();

        let json = store.to_json().unwrap();
        let back = ProfileStore::from_json(&json).unwrap();
        assert_eq!(back, store);
        assert!(back.find_named(Model::Sensei310, "Daily").is_none());
        assert_eq!(back.names_for(Model::Sensei310), vec!["Aim".to_string()]);
        assert!(back.find_named(Model::K95Platinum, "Daily").is_some());
    }

    #[test]
    fn corrupt_profiles_are_reported_per_entry() {
        let mut store = ProfileStore::new();
        store.upsert(sensei_profile(800, 1600)).unwrap();
        store.profiles[0].id = String::new();
        assert_eq!(store.validate().len(), 1);
    }

    #[test]
    fn a_pre_palette_store_json_still_loads() {
        // Written by a build that predates quick palettes: no `palettes` key.
        let json = r##"{
            "schema_version": 1,
            "profiles": [
                {
                    "id": "p1",
                    "model": "sensei310",
                    "name": "Daily",
                    "settings": {
                        "model": "sensei310",
                        "values": {
                            "logo": "#ff0000",
                            "wheel": "#0000ff",
                            "dpi_preset_1": 800,
                            "dpi_preset_2": 1600
                        }
                    }
                }
            ]
        }"##;
        let store = ProfileStore::from_json(json).expect("pre-palette store must load");
        assert_eq!(store.schema_version, SCHEMA_VERSION);
        assert_eq!(store.profiles.len(), 1);
        // A store written before the lighting switch existed must load as
        // enabled, otherwise upgrading would silently turn every old mouse off.
        match &store.profiles[0].settings {
            Settings::Sensei310(settings) => assert!(settings.lighting_enabled),
            Settings::K95Platinum(_) => panic!("the fixture is a Sensei profile"),
        }
        assert!(store.palettes.is_empty());
        assert!(store.palette(Model::Sensei310).is_empty());
        assert!(store.palette(Model::K95Platinum).is_empty());
        // Re-saving keeps loading and now carries an empty palette list.
        let reloaded = ProfileStore::from_json(&store.to_json().unwrap()).unwrap();
        assert_eq!(reloaded, store);
    }

    #[test]
    fn adding_the_same_color_twice_keeps_one_entry() {
        let mut store = ProfileStore::new();
        store.add_palette_color(Model::Sensei310, Rgb::RED).unwrap();
        store.add_palette_color(Model::Sensei310, Rgb::RED).unwrap();
        assert_eq!(store.palette(Model::Sensei310), &[Rgb::RED][..]);
        assert_eq!(store.palettes.len(), 1);
        assert_eq!(store.palettes[0].colors.len(), 1);
    }

    #[test]
    fn the_palette_is_capped_at_max_colors() {
        let mut store = ProfileStore::new();
        for channel in 0..MAX_PALETTE_COLORS as u8 {
            store
                .add_palette_color(Model::Sensei310, Rgb::new(channel, channel, channel))
                .unwrap();
        }
        let before = store.palette(Model::Sensei310).to_vec();
        assert_eq!(before.len(), MAX_PALETTE_COLORS);

        match store.add_palette_color(Model::Sensei310, Rgb::WHITE) {
            Err(PaletteError::Full { model, max }) => {
                assert_eq!(model, Model::Sensei310);
                assert_eq!(max, MAX_PALETTE_COLORS);
            }
            other => panic!("expected PaletteError::Full, got {other:?}"),
        }
        assert_eq!(store.palette(Model::Sensei310), before.as_slice());
    }

    #[test]
    fn removing_a_color_drops_it_and_unknown_colors_are_ignored() {
        let mut store = ProfileStore::new();
        store.add_palette_color(Model::Sensei310, Rgb::RED).unwrap();
        store
            .add_palette_color(Model::Sensei310, Rgb::BLUE)
            .unwrap();

        store.remove_palette_color(Model::Sensei310, Rgb::GREEN);
        assert_eq!(store.palette(Model::Sensei310), &[Rgb::RED, Rgb::BLUE][..]);

        store.remove_palette_color(Model::Sensei310, Rgb::RED);
        assert_eq!(store.palette(Model::Sensei310), &[Rgb::BLUE][..]);

        store.remove_palette_color(Model::K95Platinum, Rgb::BLUE);
        assert_eq!(store.palette(Model::Sensei310), &[Rgb::BLUE][..]);
        assert!(store.palette(Model::K95Platinum).is_empty());

        store.remove_palette_color(Model::Sensei310, Rgb::BLUE);
        assert!(store.palette(Model::Sensei310).is_empty());
        assert!(store.palettes.is_empty());
    }

    #[test]
    fn palettes_are_independent_per_model() {
        let mut store = ProfileStore::new();
        store.add_palette_color(Model::Sensei310, Rgb::RED).unwrap();
        store
            .add_palette_color(Model::K95Platinum, Rgb::BLUE)
            .unwrap();
        store
            .add_palette_color(Model::K95Platinum, Rgb::GREEN)
            .unwrap();

        assert_eq!(store.palette(Model::Sensei310), &[Rgb::RED][..]);
        assert_eq!(
            store.palette(Model::K95Platinum),
            &[Rgb::BLUE, Rgb::GREEN][..]
        );

        store.remove_palette_color(Model::Sensei310, Rgb::RED);
        assert!(store.palette(Model::Sensei310).is_empty());
        assert_eq!(
            store.palette(Model::K95Platinum),
            &[Rgb::BLUE, Rgb::GREEN][..]
        );
        assert_eq!(store.palettes.len(), 1);
    }

    #[test]
    fn palettes_round_trip_through_json() {
        let mut store = ProfileStore::new();
        store.add_palette_color(Model::Sensei310, Rgb::RED).unwrap();
        store
            .add_palette_color(Model::Sensei310, Rgb::GREEN)
            .unwrap();
        store
            .add_palette_color(Model::K95Platinum, Rgb::BLUE)
            .unwrap();

        let json = store.to_json().unwrap();
        assert!(json.contains("\"palettes\""));
        assert!(json.contains("\"#ff0000\""));

        let back = ProfileStore::from_json(&json).unwrap();
        assert_eq!(back, store);
        assert_eq!(back.palette(Model::Sensei310), &[Rgb::RED, Rgb::GREEN][..]);
        assert_eq!(back.palette(Model::K95Platinum), &[Rgb::BLUE][..]);
    }

    #[test]
    fn new_and_default_start_with_no_palettes() {
        for store in [ProfileStore::new(), ProfileStore::default()] {
            assert!(store.palettes.is_empty());
            assert!(store.palette(Model::Sensei310).is_empty());
            assert!(store.palette(Model::K95Platinum).is_empty());
        }
    }
}
