use std::default::Default;
use std::collections::{BTreeMap, HashMap};
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tracing::debug;
use crate::aliases::{ModFileName, ModID, ModName, ModVersion};
use crate::rustique_errors::RustiqueError;
use crate::traits::ref_ext::PathRef;
use crate::utils::{get_current_time, prettify};

#[derive(Deserialize, Serialize, Debug)]
pub struct RustiqueSyncJson {
    #[serde(rename = "RustiqueSync")]
    pub rustique_sync: BTreeMap<ModID, ModSyncInfo>,
    pub last_sync: String,
}

impl Default for RustiqueSyncJson {
    fn default() -> Self {
        RustiqueSyncJson {
            // converted from hashmap to btree to maintain sorted values. 
            // *technically* btreemap is slower, but its so not noticeable, at least in testing.
            rustique_sync: BTreeMap::default(), 
            last_sync: get_current_time()
        }
    }
}

impl RustiqueSyncJson {

    // Let the calling function tell us where the sync file is located
    pub async fn save(&self, file_location: impl PathRef) -> Result<(), RustiqueError> {
       
        debug!("Attempting to save {:?}", self);
        
        let json = prettify(self, "Sync")?;
        
        // Use tokio's async file operations
        let mut file = File::create(&file_location)
            .await
            .map_err(|e| RustiqueError::IoError {
                context: format!("Error writing sync file to {}", file_location.as_ref().to_string_lossy()),
                source: e,
            })?;

        AsyncWriteExt::write_all(&mut file, json.as_bytes()).await?;

        Ok(())
    }
}

#[derive(Deserialize, Serialize, Debug)]
pub struct ModIDSync {
    pub all_mods: HashMap<ModName, ModIDSyncData>,
    pub last_sync: String,
}

#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct ModIDSyncData {
    pub mod_id: ModID,
    pub modid_strs: Vec<String>
}

#[derive(Deserialize, Serialize, Debug, Clone, Default)]
pub struct ModSyncInfo {
    pub file_name: ModFileName,
    pub mod_name: String,
    pub asset_id: i64,
    pub installed_version: ModVersion,
    pub latest_known_version: ModVersion,
    pub latest_download_url: String,
    pub game_versions: Vec<String>,
    pub latest_changelog: String,
    
    #[serde(default)]
    pub is_symlink: bool
}

/// Where an installed mod stands against the version sync resolved for it, which already honours
/// the pinned game version and any pinned mod version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateStatus {
    /// The resolved version is the one installed.
    UpToDate,
    /// The resolved version differs from the installed one. Under a pin this can be a lower
    /// version than the installed one, the newest release that satisfies the pin.
    UpdateAvailable,
    /// The mod is on the mod site but no release satisfies the pinned constraints.
    NoCompatibleVersion,
    /// The mod site returned nothing for this mod id.
    NotFound,
}

impl ModSyncInfo {
    /// Sync leaves `latest_known_version` empty whenever it resolves no version. It records the
    /// asset id only for mods the mod site returned, so a zero asset id separates a mod the site
    /// does not know from one whose releases all fail the pinned constraints.
    pub fn update_status(&self) -> UpdateStatus {
        if self.latest_known_version.is_empty() {
            if self.asset_id == 0 {
                UpdateStatus::NotFound
            } else {
                UpdateStatus::NoCompatibleVersion
            }
        } else if self.latest_known_version == self.installed_version {
            UpdateStatus::UpToDate
        } else {
            UpdateStatus::UpdateAvailable
        }
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, Default)]
pub struct GameVersionSync {
    pub game_versions: Vec<String>,
    pub last_sync: String,
}

impl GameVersionSync {
    pub fn new() -> GameVersionSync {
        Self::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(installed: &str, latest: &str, asset_id: i64) -> ModSyncInfo {
        ModSyncInfo {
            installed_version: installed.into(),
            latest_known_version: latest.into(),
            asset_id,
            ..Default::default()
        }
    }

    #[test]
    fn same_version_is_up_to_date() {
        assert_eq!(info("1.2.0", "1.2.0", 7).update_status(), UpdateStatus::UpToDate);
    }

    #[test]
    fn newer_resolved_version_is_an_update() {
        assert_eq!(info("1.2.0", "1.3.0", 7).update_status(), UpdateStatus::UpdateAvailable);
    }

    #[test]
    fn lower_resolved_version_under_a_pin_is_an_update() {
        assert_eq!(info("1.3.0", "1.2.0", 7).update_status(), UpdateStatus::UpdateAvailable);
    }

    #[test]
    fn empty_version_with_asset_id_is_incompatible() {
        assert_eq!(info("1.2.0", "", 7).update_status(), UpdateStatus::NoCompatibleVersion);
    }

    #[test]
    fn empty_version_without_asset_id_is_not_found() {
        assert_eq!(info("1.2.0", "", 0).update_status(), UpdateStatus::NotFound);
    }
}
