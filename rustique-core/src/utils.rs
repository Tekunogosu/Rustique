use crate::aliases::{ModFileName, ModID, ModVersion};
use crate::api::api_structs::{ModApi, ModInfo};
use crate::config::config_manager::Config;
use crate::config::config_manager::{get_config, with_config};
use crate::consts::{FILE_GAME_VERSION_SYNC, FILE_MODINFO_JSON, FILE_RUSTIQUE_SYNC};
use crate::information_utils::{CellData, display_table};
use crate::install_manager::{Install, Installed};
use crate::rustique_errors::RustiqueError;
use crate::traits::ref_ext::{PathRef, StrRef};
use async_zip::base::read1::ZipOptions;
use async_zip::base::read1::seek::ZipArchiveReader;
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use comfy_table::Color;
use comfy_table::presets::UTF8_HORIZONTAL_ONLY;
use dirs::home_dir;
use futures::{AsyncReadExt as _, StreamExt, stream};
use owo_colors::OwoColorize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use semver::VersionReq;
use serde_json::to_string_pretty;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_util::compat::{Compat, TokioAsyncReadCompatExt};
use tracing::{debug, error, info, warn};
use crate::symlink_manager::SymlinkManager;
use crate::sync_structs::{GameVersionSync, ModSyncInfo};

pub fn get_current_time() -> String {
    let datetime: DateTime<Utc> = Utc::now();
    datetime.format("%Y-%m-%d %H:%M").to_string()
}

pub fn timestamp_older_than(num_hours: i64, timestamp: &str) -> bool {
    let naive_dt = NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M")
        .map_err(|e| error!("{}", e))
        .unwrap_or_default();
    let now = Utc::now().naive_utc();
    let duration = now.signed_duration_since(naive_dt);

    duration > Duration::hours(num_hours)
}

// if the path contains ~/, which is short for /home/<user>, then expand it, otherwise just return
// the path,
// TODO: Need handle windows default
pub fn get_expanded_path(dir: impl PathRef) -> PathBuf {
    let dir = dir.as_ref();
    if dir.starts_with("~/") {
        if let Some(home) = home_dir() {
            // can't actually fail, we only got here because it starts with ~/
            let d = dir.strip_prefix("~").unwrap_or(dir);
            return PathBuf::new().join(home).join(d);
        }
    }

    dir.to_path_buf()
}

/// A ZIP archive on disk, opened for reading.
pub type ZipArchive = ZipArchiveReader<Compat<BufReader<File>>>;

/// Opens the ZIP archive at `path` with async_zip's validations and limits for untrusted archives.
pub async fn open_zip(path: impl PathRef) -> Result<ZipArchive, RustiqueError> {
    let path = path.as_ref();
    let file = File::open(path).await.map_err(|e| RustiqueError::IoError {
        context: format!("Failed to open {}", path.display()),
        source: e,
    })?;

    ZipArchiveReader::open_with_options(BufReader::new(file).compat(), ZipOptions::untrusted())
        .await
        .map_err(|e| RustiqueError::ZipError {
            context: format!("Invalid zip file: {}", path.display()),
            source: e,
        })
}

/// Returns the index of the first entry whose name satisfies `matches`.
/// An entry whose name is not valid UTF-8 never matches.
pub fn find_zip_entry(archive: &ZipArchive, matches: impl Fn(&str) -> bool) -> Option<usize> {
    archive
        .cdrs()
        .iter()
        .position(|cdr| cdr.insecure_file_name.as_str().is_some_and(&matches))
}

pub async fn extract_zip_metadata<T>(
    entry: impl PathRef,
    inner_file: &str,
) -> Result<T, RustiqueError>
where
    T: for<'de> serde::Deserialize<'de>,
{
    let entry = entry.as_ref();
    // This function doesn't need async as it's doing synchronous file operations
    if entry.is_dir() {
        return Err(RustiqueError::ModNotZipped(entry.display().to_string()));
    }
    if entry
        .extension()
        .is_some_and(|x| !x.eq_ignore_ascii_case("zip"))
    {
        return Err(RustiqueError::SimpleError(format!(
            "Skipping non-zip file: {}",
            entry.display()
        )));
    }

    let mut archive = open_zip(entry).await?;

    // Locate the file we want
    let entry_index = find_zip_entry(&archive, |name| name.eq_ignore_ascii_case(inner_file))
        .ok_or_else(|| RustiqueError::SimpleError(format!(
            "Failed to find {} in {:?}",
            inner_file,
            entry.file_name()
        )))?;

    let mut entry_reader = archive
        .file(entry_index)
        .await
        .map_err(|e| RustiqueError::ZipError {
            context: format!("Failed to read {} in {:?}", inner_file, entry.file_name()),
            source: e,
        })?;

    // read the content of the file inner_file; the reader validates its CRC32 and size at EOF
    let mut mod_info_contents = String::new();
    entry_reader
        .read_to_string(&mut mod_info_contents)
        .await
        .map_err(|e| RustiqueError::IoError {
            context: format!("Failed to read {} in {:?}", inner_file, entry.file_name()),
            source: e,
        })?;

    let mod_info = if inner_file.to_lowercase().ends_with(".json") {
        serde_json5::from_str::<T>(&mod_info_contents).map_err(|e: serde_json5::Error| {
            RustiqueError::JsonError {
                context: format!(
                    "Failed to parse json in {}",
                    entry.file_name().unwrap_or_default().to_string_lossy()
                ),
                source: e,
            }
        })?
    } else if inner_file.to_lowercase().ends_with(".toml") {
        toml::from_str::<T>(&mod_info_contents).map_err(|e| RustiqueError::TomlError {
            context: format!(
                "Failed to parse toml in {}",
                entry.file_name().unwrap_or_default().to_string_lossy()
            ),
            source: e,
        })?
    } else {
        return Err(RustiqueError::SimpleError(format!(
            "Unsupported file format {inner_file}"
        )));
    };

    Ok(mod_info)
}

pub async fn extract_all_mods_metadata(
    mod_dir: impl PathRef,
    ignore_symlink: bool,
) -> Result<HashMap<ModFileName, ModInfo>, RustiqueError> {
    let mod_dir = mod_dir.as_ref();
    let mut dir = tokio::fs::read_dir(mod_dir)
        .await
        .map_err(|e| RustiqueError::IoError {
            context: format!("Can't read mod_dir: {}", mod_dir.to_string_lossy()),
            source: e,
        })?;
    let mut entries = Vec::new();

    while let Some(entry) = dir.next_entry().await? {
        entries.push(entry);
    }

    let concurrent_limit = num_cpus::get();

    let config = get_config().read().await;
    // Create a local copy of the data needed so we can drop the config
    let notif_unzipped_mods = config.notify_of_unzipped_mods;
    drop(config); // manually drop the config, we don't actually need it anymore

    let results: Vec<(ModFileName, ModInfo)> = stream::iter(entries)
        // This is to ignore modpack mods when using normal rustique commands while a modpack is enabled
        .filter(|e| futures::future::ready(!(ignore_symlink && SymlinkManager::exists(e.path()))))
        .map(|entry| async move {
            let filename = entry.file_name().to_string_lossy().to_string();
            extract_zip_metadata::<ModInfo>(&entry.path(), FILE_MODINFO_JSON)
                .await
                .map(|mod_info| (filename, mod_info))
                .inspect_err(|e| {
                    if matches!(e, RustiqueError::ModNotZipped(_)) && notif_unzipped_mods {
                        println!("{}", e.to_string().yellow());
                    } else {
                        debug!("{}", e.to_string().yellow());
                    }
                })
                .ok()
        })
        .buffer_unordered(concurrent_limit)
        .filter_map(futures::future::ready)
        .collect()
        .await;

    Ok(results.into_iter().collect())
}

// TODO: Decide if this function is needed
#[allow(dead_code)]
pub async fn verify_zip_file(file_path: impl PathRef) -> Result<(), RustiqueError> {
    // Open and verify the zip file integrity
    let file_path = file_path.as_ref();

    let archive = open_zip(file_path).await?;

    // Check that the archive contains at least one file
    if archive.cdrs().is_empty() {
        return Err(RustiqueError::SimpleError(format!(
            "Zip file is empty: {}",
            file_path.to_string_lossy()
        )));
    }

    Ok(())
}

pub async fn delete_file(file: impl PathRef) -> Result<(), RustiqueError> {
    let file = file.as_ref();
    debug!("Trying to delete {}", file.display());
    if file.exists() && !file.is_dir() {
        tokio::fs::remove_file(file)
            .await
            .map_err(|e| RustiqueError::IoError {
                context: format!(
                    "Failed attempting to delete {}",
                    file.file_name().unwrap().to_string_lossy()
                ),
                source: e,
            })
    } else {
        Err(RustiqueError::SimpleError(format!(
            "File {} is no longer there!",
            file.display()
        )))
    }
}

/// The name a cross filesystem copy lands under before it is renamed into place.
fn staging_path(target: &Path) -> PathBuf {
    let mut staged = target.as_os_str().to_os_string();
    staged.push(".rustique-part");
    PathBuf::from(staged)
}

/// Moves a file and falls back to a copy if the source and target are on two different filesystems.
/// Rename (used by default) relinks an inode inside a single filesystem which fails if they are different.
/// The fallback copies to a staging name beside the target and renames that into place, so an
/// interrupted move leaves the source intact and never a half written file under the real name.
pub async fn move_file(source: impl PathRef, target: impl PathRef) -> Result<(), RustiqueError> {
    let source = source.as_ref();
    let target = target.as_ref();

    let cross_device = match tokio::fs::rename(source, target).await {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => e,
        Err(e) => {
            return Err(RustiqueError::IoError {
                context: format!("Failed to move {} to {}", source.display(), target.display()),
                source: e,
            });
        }
    };

    debug!(
        "{} and {} are on different filesystems ({cross_device}), copying instead of renaming",
        source.display(),
        target.display()
    );

    let staged = staging_path(target);

    if let Err(e) = tokio::fs::copy(source, &staged).await {
        let _ = tokio::fs::remove_file(&staged).await;
        return Err(RustiqueError::IoError {
            context: format!("Failed to copy {} to {}", source.display(), target.display()),
            source: e,
        });
    }

    if let Err(e) = tokio::fs::rename(&staged, target).await {
        let _ = tokio::fs::remove_file(&staged).await;
        return Err(RustiqueError::IoError {
            context: format!("Failed to put {} in place", target.display()),
            source: e,
        });
    }

    delete_file(source).await
}

/// Replaces all instances of the newline and tab character from text, as well as excessive spaces.
/// This is a fix for https://github.com/Tekunogosu/Rustique/issues/3
pub fn sanitize_string(string: &str) -> String {
    string
        .split_whitespace()
        .fold(String::new(), |mut acc, word| {
            if !acc.is_empty() {
                acc.push(' ');
            }
            acc.push_str(word);
            acc
        })
}

/// Helper function to get just installed dependencies by passing empty vec and hashmap to the parts that filter out dependencies
/// game, creative and survival are the base game itself, not mods anyone can download.
/// Every dependency walk has to skip them or we end up asking the api for mods that don't exist.
pub fn is_base_game_dep(dep_id: &str) -> bool {
    dep_id.eq_ignore_ascii_case("game")
        || dep_id.eq_ignore_ascii_case("creative")
        || dep_id.eq_ignore_ascii_case("survival")
}

pub fn gather_dependencies(installed_mods: &HashMap<ModFileName, ModInfo>) -> Vec<Install> {
    gather_missing_dependencies(installed_mods, &[], &BTreeMap::new())
}

pub fn gather_missing_dependencies<V: AsRef<[ModID]>>(
    installed_mods: &HashMap<ModFileName, ModInfo>,
    mods_requested: V,
    sync_data: &BTreeMap<ModID, ModSyncInfo>,
) -> Vec<Install> {
    // if there are reports of slowness is this section .values().par_bridge()...flat_map_iter() could be used to speed it up
    // this is prob not an issue even with a lot of mods as the data is all in memory at this point
    //
    // everything gets lowercased on the way in. Sync keys already are, but dependency ids and the
    // ids in modinfo.json are whatever the author felt like typing, so comparing raw misses matches
    let mut present: HashSet<ModID> = sync_data
        .keys()
        .map(|m| split_modid_version(m).0) // split the version from the mod_id
        .collect();

    // the sync file is a cache and it lags behind reality, most obviously right after a modpack
    // is enabled and its symlinks turn up. What's actually in the folder is the real answer
    present.extend(installed_mods.values().map(|mod_info| mod_info.mod_id.to_lowercase()));

    let mods_requested: Vec<ModID> = mods_requested.as_ref().iter().map(|m| m.to_lowercase()).collect();

    installed_mods
        // .values()
        .iter()
        .filter(|(_, mod_info)| {
            mods_requested.is_empty() || mods_requested.contains(&mod_info.mod_id.to_lowercase())
        })
        .flat_map(|(mod_filename, mod_info)| {
            mod_info
                .dependencies
                .iter()
                .filter_map(|(mod_id, version)| {
                    if !is_base_game_dep(mod_id)
                        && !present.contains(&mod_id.to_lowercase())
                    {
                        Some(Install {
                            mod_id: mod_id.clone(),
                            mod_name: String::new(),
                            version_to_install: version.clone(),
                            download_url: String::new(),
                            current_file_path: Some(PathBuf::from(mod_filename)),
                        })
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .into_iter()
        })
        .collect()
}

pub async fn parse_json_file<T>(file_path: impl PathRef) -> Result<T, RustiqueError>
where
    T: for<'de> serde::Deserialize<'de>,
{
    let file_path = file_path.as_ref();
    let filename = file_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    let mut file = File::open(file_path)
        .await
        .map_err(|e| RustiqueError::IoError {
            context: format!("Unable to open {filename}"),
            source: e,
        })?;

    let mut file_contents = String::new();
    file.read_to_string(&mut file_contents)
        .await
        .map_err(|e| RustiqueError::IoError {
            context: format!("Failure while reading from file {filename}"),
            source: e,
        })?;

    let json = serde_json5::from_str::<T>(&file_contents).map_err(|e| {
        let sync_error = if filename.eq(FILE_RUSTIQUE_SYNC) {
            format!(
                "{} {} {}",
                "(Run".yellow(),
                "Rustique sync".blue(),
                "to repopulate the sync file and resolve this message)".yellow()
            )
        } else {
            String::new()
        };
        RustiqueError::JsonError {
            context: format!("Json parsing Error for {filename} {sync_error}"),
            source: e,
        }
    })?;

    Ok(json)
}

pub async fn write_json_file(
    file_path: impl PathRef,
    json: String,
    config_dir: impl PathRef,
) -> Result<(), RustiqueError> {
    let (file_path, config_dir) = (file_path.as_ref(), config_dir.as_ref());
    let mut open_file = File::create(file_path)
        .await
        .map_err(|e| RustiqueError::IoError {
            context: format!(
                "Error writing sync mod search file to config dir: {}",
                config_dir.to_string_lossy()
            ),
            source: e,
        })?;
    AsyncWriteExt::write_all(&mut open_file, json.as_bytes()).await?;

    Ok(())
}

pub async fn sorted_game_versions() -> Result<Vec<String>, RustiqueError> {
    let version_file_path = Config::get_path().join(FILE_GAME_VERSION_SYNC);

    if !version_file_path.exists() {
        return Err(RustiqueError::SimpleError(
            "No game version data yet. Run [rustique sync] to fetch it, then try this again.".into()
        ));
    }

    let mut versions = parse_json_file::<GameVersionSync>(&version_file_path).await?.game_versions;

    // one version string the api hands back that we can't parse shouldn't take the command
    // down with it, sort those to the bottom and carry on
    versions.sort_by(|v1, v2| {
        match (lenient_semver::parse(v1), lenient_semver::parse(v2)) {
            (Ok(a), Ok(b)) => a.cmp(&b),
            (Ok(_), Err(_)) => std::cmp::Ordering::Greater,
            (Err(_), Ok(_)) => std::cmp::Ordering::Less,
            (Err(_), Err(_)) => std::cmp::Ordering::Equal,
        }
    });

    versions.reverse();

    Ok(versions)
}

/// Returns mod_id as lowercase
pub fn find_mod_id<V: AsRef<[ModApi]>>(
    mod_name: &String,
    mod_filename: &ModFileName,
    mods_search_data: V,
) -> Result<String, RustiqueError> {
    let mods_search_data = mods_search_data.as_ref();
    info!(
        "{} has an empty mod id, attempting locate mod id...",
        mod_filename
    );
    let res: Vec<ModApi> = mods_search_data
        .iter()
        .filter(|mod_search| match &mod_search.name {
            Some(name) => mod_name.eq_ignore_ascii_case(name),
            None => mod_search.mod_id_strs.contains(mod_name),
        })
        .cloned()
        .collect();

    if res.is_empty() || res.len() > 1 {
        // no mods match
        warn!(
            "Unable to determine the mod_id for {} - {}.\n\r\t Their modinfo.json is malformed and no information provided allowed Rustique to determine it.\n\r\t \
                     Please contact the author to correct their modinfo.json file",
            mod_name.bright_red().bold(),
            mod_filename.bright_red().bold()
        );
        Err(RustiqueError::SimpleError(format!(
            "Unable to locate mod_id for {mod_name}"
        )))
    } else {
        Ok(res[0].mod_id.to_string().to_lowercase())
    }
}

/// Removes older files after updates
///
/// processed_install: Vec<Installed>
pub async fn remove_older_files(processed_install: &[Installed]) -> Result<(), RustiqueError> {
    for mod_installed in processed_install {
        if let (Some(old), Some(new)) = (
            &mod_installed.old_file_path,
            &mod_installed.installed_file_path,
        ) {
            if old == new {
                info!("Old file and new file have the same name, **NOT DELETING**");
            } else {
                info!("Cleaning up mod file for {}", old.display());
                delete_file(old).await?;
            }
        }
    }
    Ok(())
}

pub async fn backup_older_files(processed_install: &[Installed]) -> Result<(), RustiqueError> {
    // update_mods calls this while it may still be holding a guard of its own, so don't take one
    let backup_mods_dir = with_config(|c| c.backup_mods_dir.clone()).await;
    let backup_dir = Path::new(&backup_mods_dir);

    if !backup_dir.exists() {
        tokio::fs::create_dir_all(backup_dir).await?;
    }

    for m in processed_install {
        if let Some(old_file_name) = &m
            .old_file_path
            .clone()
            .unwrap_or(PathBuf::new())
            .file_name()
        {
            tokio::fs::copy(
                &m.old_file_path.clone().unwrap_or(PathBuf::new()),
                backup_dir.join(old_file_name),
            )
            .await?;
        }
    }

    display_table(
        vec![(
            CellData::new(
                "Updated mods have been backed up to:".into(),
                Some(Color::Green),
                vec![],
                None,
            ),
            CellData::new(
                format!("{}", backup_dir.display()),
                Some(Color::Magenta),
                vec![],
                None,
            ),
        )],
        Some(UTF8_HORIZONTAL_ONLY),
    );

    Ok(())
}

pub fn split_modid_version(mod_id_str: impl StrRef) -> (ModID, Option<ModVersion>) {
    if let Some((modid, version)) = mod_id_str
        .as_ref()
        .strip_prefix("vintagestorymodinstall://")
        .unwrap_or(mod_id_str.as_ref())
        .split_once('@')
    {
        let version = pin_version(version);

        let p_ver = match VersionReq::parse(&version) {
            Ok(v) => v.to_string(),
            Err(_) => {
                // one bad version string shouldn't kill the whole command. This gets called over
                // sync file keys too, so hand it back as typed and let whoever resolves it fail
                // for that one mod with a message naming it
                warn!(
                    "{} - failed to parse {}, invalid semver version. See https://semver.org for valid semver standards",
                    mod_id_str.as_ref(), version
                );

                version.clone()
            }
        };

        // lowercase here same as the no-version branch below does. Everything downstream keys
        // off lowercase ids, and authors put uppercase in their modinfo.json all the time
        return (modid.to_lowercase(), Some(p_ver));
    }

    (mod_id_str.as_ref().to_string().to_lowercase(), None)
}

pub fn has_semver_operator(s: &str) -> bool {
    matches!(s.chars().next(), Some('^' | '<' | '>' | '=' | '~')) ||
    s.starts_with("<=") ||
    s.starts_with(">=")
}

/// True when the string already expresses a range so sticking = on the front would be wrong.
/// Wildcards count here too, =* isn't even valid semver.
pub fn is_semver_range(s: &str) -> bool {
    has_semver_operator(s) || s.contains('*')
}

/// ANDs two version conditions together so both have to hold. semver won't allow a bare * to sit
/// next to another comparator, and * means "any version" anyway, so it just drops out.
pub fn combine_version_reqs(a: &str, b: &str) -> String {
    match (a.trim(), b.trim()) {
        ("*", other) | (other, "*") => other.to_string(),
        (a, b) => format!("{a}, {b}"),
    }
}

/// Pins a version the way someone typing it actually means it.
///
/// A full major.minor.patch pins to exactly that build, anything shorter pins to the newest patch
/// of that major.minor. Left alone semver reads a bare 1.21 as ^1.21 and a bare 1.21.0 as ^1.21.0,
/// both of which happily take 1.22 and aren't pins at all.
/// Anything already written as a range or a wildcard is passed straight through.
pub fn pin_version(version: &str) -> String {
    let version = version.trim();

    if is_semver_range(version) {
        return version.to_string();
    }

    // three parts means they named an exact build, fewer and the patch is still open
    if version.split('.').count() >= 3 {
        format!("={version}")
    } else {
        format!("~{version}")
    }
}

pub fn format_for_csv(input: impl StrRef) -> String {
    let input = normalize_whitespace(input.as_ref());
    if input.contains(',') || input.contains('\n') || input.contains('\r') || input.contains('"') {
        // wrap the text in quotes and escape internal quotes with by doubling them
        format!("\"{}\"", input.replace(['"', '\n', '\r', ','], "\"\""))
    } else {
        input.to_string()
    }
}

pub fn normalize_whitespace(input: impl StrRef) -> String {
    input
        .as_ref()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn html_parse(input: &mut impl StrRef, width: usize) -> Result<String, RustiqueError> {
    html2text::from_read(&mut input.as_ref().as_bytes(), width)
        .map_err(|_| RustiqueError::SimpleError("html2txt failed".to_string()))
}

pub fn prettify<T>(data: T, command_type: impl StrRef) -> Result<String, RustiqueError>
where
    T: serde::Serialize {

    to_string_pretty(&data).map_err(|e| RustiqueError::JsonError {
        context: format!("Failure while making the {} json pretty", command_type.as_ref()),
        source: serde_json5::Error::from(std::io::Error::other(e)),
    })
}
