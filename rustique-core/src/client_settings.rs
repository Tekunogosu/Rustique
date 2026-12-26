use std::collections::HashSet;
use std::path::{Path, PathBuf};
use serde::Deserialize;
use crate::consts::FILE_CLIENT_SETTINGS_JSON;
use crate::rustique_errors::RustiqueError;
use crate::rustique_options::RustiqueOptions;
use crate::traits::ref_ext::PathRef;
use crate::utils::parse_json_file;

/// The part of the game's clientsettings.json that Rustique needs.
#[derive(Deserialize, Default)]
struct ClientSettings {
    #[serde(default, rename = "stringListSettings")]
    string_lists: StringListSettings,
}

#[derive(Deserialize, Default)]
struct StringListSettings {
    #[serde(default, rename = "disabledMods")]
    disabled_mods: Option<Vec<String>>,
}

/// The mods turned off in the game's mod manager. The game stores them as `modid@version`, so
/// disabling one version says nothing about another version of the same mod.
#[derive(Debug, Default)]
pub struct DisabledMods(HashSet<String>);

impl DisabledMods {
    /// Reads the clientsettings.json that belongs to `mod_dir`.
    pub async fn load(mod_dir: impl PathRef) -> Result<Self, RustiqueError> {
        let settings: ClientSettings = parse_json_file(find_client_settings(mod_dir.as_ref())?).await?;
        Ok(settings.string_lists.disabled_mods.unwrap_or_default().into_iter().collect())
    }

    /// An entry without a version, which other mod managers can write, matches every version.
    pub fn contains(&self, mod_id: &str, version: &str) -> bool {
        let mod_id = mod_id.to_lowercase();
        self.0.contains(&format!("{mod_id}@{}", version.to_lowercase())) || self.0.contains(&mod_id)
    }
}

impl FromIterator<String> for DisabledMods {
    fn from_iter<I: IntoIterator<Item = String>>(entries: I) -> Self {
        Self(entries.into_iter().map(|e| e.to_lowercase()).collect())
    }
}

/// The game keeps clientsettings.json next to the Mods folder. A mod dir somewhere else (the game
/// allows extra mod paths) falls back to the default data folder.
fn find_client_settings(mod_dir: &Path) -> Result<PathBuf, RustiqueError> {
    let default_mod_dir = RustiqueOptions::default().mod_dir;

    [Some(mod_dir), default_mod_dir.as_deref()]
        .into_iter()
        .flatten()
        .filter_map(Path::parent)
        .map(|data_dir| data_dir.join(FILE_CLIENT_SETTINGS_JSON))
        .find(|settings| settings.is_file())
        .ok_or_else(|| RustiqueError::SimpleError(format!(
            "Can't tell which mods are disabled: no {FILE_CLIENT_SETTINGS_JSON} found next to {}. The game creates it the first time it runs.",
            mod_dir.to_string_lossy()
        )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disabled(json: &str) -> DisabledMods {
        let settings: ClientSettings = serde_json5::from_str(json).expect("valid settings");
        settings.string_lists.disabled_mods.unwrap_or_default().into_iter().collect()
    }

    #[test]
    fn only_the_listed_version_is_disabled() {
        let d = disabled(r#"{"stringListSettings": {"disabledMods": ["carryon@1.12.1"], "modPaths": ["Mods"]}, "boolSettings": {}}"#);
        assert!(d.contains("carryon", "1.12.1"));
        assert!(!d.contains("carryon", "1.12.2"));
        assert!(!d.contains("carry", "1.12.1"));
    }

    #[test]
    fn mod_id_case_is_ignored() {
        let d = disabled(r#"{"stringListSettings": {"disabledMods": ["betterChisel@1.0.0-RC.5"]}}"#);
        assert!(d.contains("BetterChisel", "1.0.0-rc.5"));
    }

    #[test]
    fn entry_without_version_disables_every_version() {
        let d = disabled(r#"{"stringListSettings": {"disabledMods": ["carryon"]}}"#);
        assert!(d.contains("carryon", "1.12.1"));
        assert!(!d.contains("carryonlib", "1.0.0"));
    }

    #[test]
    fn missing_or_null_list_disables_nothing() {
        for json in ["{}", r#"{"stringListSettings": {}}"#, r#"{"stringListSettings": {"disabledMods": null}}"#] {
            assert!(!disabled(json).contains("carryon", "1.12.1"));
        }
    }

    #[test]
    fn settings_are_found_next_to_the_mod_dir() {
        let data_dir = std::env::temp_dir().join(format!("rustique-client-settings-{}", std::process::id()));
        std::fs::create_dir_all(data_dir.join("Mods")).expect("create data dir");
        std::fs::write(data_dir.join(FILE_CLIENT_SETTINGS_JSON), "{}").expect("write settings");

        let found = find_client_settings(&data_dir.join("Mods"));
        std::fs::remove_dir_all(&data_dir).expect("remove data dir");

        assert_eq!(found.expect("settings found"), data_dir.join(FILE_CLIENT_SETTINGS_JSON));
    }
}
