use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{stdout, Write};
use std::path::{Path, PathBuf};
use rustique_core::aliases::{ModFileName, ModID};
use rustique_core::api::api_structs::{ModInfo};
use rustique_core::rustique_errors::RustiqueError;
use rustique_core::utils::{extract_all_mods_metadata, gather_missing_dependencies, is_base_game_dep, split_modid_version, sanitize_string, format_for_csv, html_parse};
use rustique_core::version_management::parse_version;
use owo_colors::OwoColorize;
use comfy_table::presets::UTF8_FULL;
use comfy_table::{Cell, CellAlignment, ContentArrangement, Row, Table};
use std::str::FromStr;
use std::time::Instant;
use csv::Writer;
use tracing::{debug, info};
use crate::commands::arg_structs::list_args::ListExport;
use rustique_core::client_settings::DisabledMods;
use rustique_core::config::config_manager::get_config;
use rustique_core::config::config_structs::{CellAttr, CellColor, ListColumn, TableSection};
use rustique_core::information_utils::prep_cell;
use rustique_core::install_manager::Install;
use rustique_core::sync_structs::{ModSyncInfo, UpdateStatus};
use rustique_core::traits::ref_ext::PathRef;
use crate::commands::sync::{get_sync_data, sync};

/// Renders dependencies as `[mod_id@version]`, sorted, with case-insensitive duplicates removed.
fn format_dep_list<'a>(deps: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let mut res: Vec<String> = deps
        .map(|(mod_id, version)| {
            if version.is_empty() {
                format!("[{mod_id}]")
            } else {
                format!("[{mod_id}@{version}]")
            }
        })
        .collect();
    res.sort_by_key(|d| d.to_lowercase());
    res.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    res.join(", ")
}

/// Every dependency the mod's modinfo.json declares, excluding the base game ones.
fn this_mod_deps(mod_info: &ModInfo) -> String {
    format_dep_list(
        mod_info.dependencies.iter()
            .filter(|(mod_id, _)| !is_base_game_dep(mod_id))
            .map(|(mod_id, version)| (mod_id.as_str(), version.as_str()))
    )
}

/// The missing dependencies that came from this mod file. `gather_missing_dependencies` records
/// the declaring file in `current_file_path`, which keeps another mod's requirement for the same
/// dependency off this row.
fn this_mod_missing_deps(filename: &str, missing: &[Install]) -> String {
    format_dep_list(
        missing.iter()
            .filter(|i| i.current_file_path.as_deref() == Some(Path::new(filename)))
            .map(|i| (i.mod_id.as_str(), i.version_to_install.as_str()))
    )
}

/// The sync entry for an installed mod: by mod id first, then file name, then display name.
fn find_sync_entry<'a>(
    sync: &'a BTreeMap<ModID, ModSyncInfo>,
    filename: &str,
    mod_info: &ModInfo,
) -> Option<(&'a ModID, &'a ModSyncInfo)> {
    let by_id = || sync.iter().find(|(mod_id, _)| !mod_info.mod_id.is_empty() && split_modid_version(mod_id.as_str()).0.eq_ignore_ascii_case(&mod_info.mod_id));
    let by_file = || sync.iter().find(|(_, s)| s.file_name == filename);
    let by_name = || sync.iter().find(|(_, s)| s.mod_name == mod_info.name);
    by_id().or_else(by_file).or_else(by_name)
}

#[allow(clippy::filter_map_next, clippy::too_many_lines, clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
pub async fn cmd_list(
    mod_dir: impl PathRef, 
    only_updated: bool,
    only_incompatible: bool,
    only_pinned: bool,
    enabled_filter: Option<bool>,
    modpack_call: bool, 
    local_mp_call: bool, 
    columns: Vec<ListColumn>, 
    export: Option<ListExport>, 
    write_file: Option<PathBuf>
) -> Result<(), RustiqueError> {
    
    let mod_dir = mod_dir.as_ref();
    let start_time = Instant::now();
    let config = get_config().read().await;

    let config_columns = &config.table.list;


    // setup headers
    let mut table = Table::new();
    table.load_style(UTF8_FULL.with_rounded_corners())
        .set_content_arrangement(ContentArrangement::Dynamic);

    // if fields set the columns from that
    // else get columns from config

    let mut override_columns = TableSection::new();

    let list_columns = if columns.is_empty() {
        config_columns
    } else {

        for col in columns {
            override_columns.headers.with(col.as_str(), None, None);
            override_columns.cells.with(col.as_str(), None,None);
        }

        &override_columns
    };


    let header_cells : Vec<Cell> = list_columns.headers.iter().filter_map(|(column, properties)| {
        let color = properties.color.clone();
        let attr = properties.attribute.clone();

        let col_txt = match ListColumn::from_str(column) {
            Ok(ListColumn::Name)            => "Name",
            Ok(ListColumn::ModId)           => "ModID",
            Ok(ListColumn::Version)         => "Version",
            Ok(ListColumn::GameVersion)     => "Game Version",
            Ok(ListColumn::LatestVersion)   => "Latest Version",
            Ok(ListColumn::PinnedVersion)   => "Pinned Version",
            Ok(ListColumn::Description)     => "Description",
            Ok(ListColumn::Deps)            => "Dependencies",
            Ok(ListColumn::MissingDeps)     => "Missing Dependencies",
            Ok(ListColumn::Changelog)       => "Changelog",
            Ok(ListColumn::Filename)        => "Filename",
            Ok(ListColumn::HasBackup)       => "Has Backup",
            Ok(ListColumn::LastUpdateLocal) => "Last Update (Local)",
            Ok(ListColumn::LastUpdateRemote)    => "Last Update (Remote)",
            Ok(ListColumn::Website)             => "Website",
            Ok(ListColumn::ModURL)              => "Mod URL",
            _ => "N/A"
        };


        if (local_mp_call || modpack_call) && matches!(ListColumn::from_str(column), Ok(ListColumn::MissingDeps)) {
            debug!("modpack_call on missingDeps");
            return None;
        }
        
        if local_mp_call && matches!(ListColumn::from_str(column), Ok(ListColumn::LatestVersion)) {
            debug!("local modpack_call on LatestVersion");
            return None; 
        }
        
        Some(prep_cell(col_txt, color, attr, None, None))
    }).collect();
    table.set_header(Row::from(header_cells));

    // Unfortunately we need all this data to get accurate information for list
    let sync_data = if local_mp_call {
        None
    } else {
        Some(match get_sync_data(mod_dir, false).await {
            Ok(s) => s,
            Err(_) => {
                sync(mod_dir, false, vec![]).await
            }?
        })
    };
    
    // clientsettings.json is only read when a filter needs it
    let enabled_filter = match enabled_filter {
        Some(enabled) => Some((enabled, DisabledMods::load(mod_dir).await?)),
        None => None,
    };

    let installed_mods = extract_all_mods_metadata(mod_dir, false).await?;
    
    let mut sorted_mods: Vec<(ModFileName, ModInfo)> = installed_mods.clone().into_iter().collect();
    sorted_mods.sort_by(|a,b| a.1.name.cmp(&b.1.name));
    
    // If modpack local is called, we ignore sync data for the mod_dir as they will only be local modpacks, there is no sync data
    // So we set to an empty hashmap 
    let sync_hashmap = if let Some(sd) = &sync_data {
        &sd.rustique_sync
    } else {
        &BTreeMap::new()
    };
    
    let missing_deps = gather_missing_dependencies(&installed_mods, &[], sync_hashmap);

    let mut enabled_modpacks: HashMap<ModID, Vec<ModID>> = config.modpacks.enabled.iter().map(|m| (m.clone(), Vec::new())).collect();


    for (pack_id, v) in &mut enabled_modpacks {
        let (pack_id, _) = split_modid_version(pack_id);
        let mpath = Path::new(&config.modpacks.modpack_dir).join("installed").join(pack_id);
        if mpath.exists() {
            let mp_sync_file = match get_sync_data(&mpath, false).await {
                Ok(s) => {
                    info!("Sync data found");
                    s
                },
                Err(e) => { 
                    info!("{}: {}", "ERROR: ".red().bold(), e);
                    sync(mod_dir, true, vec![]).await? 
                }
            };
            
            let keys: Vec<ModID> = mp_sync_file.rustique_sync.into_keys().map(|k| split_modid_version(k).0).collect();
            v.extend(keys);
        }
    }
    

    // iterate over all_modinfo and fill the table with what is needed

    let rows: Vec<Row> = sorted_mods
        .iter()
        .filter_map(|(filename, mod_info)| {

            let (mod_sync_id, mod_sync_data): (ModID, ModSyncInfo) = find_sync_entry(sync_hashmap, filename, mod_info)
                .map_or_else(Default::default, |(id, data)| (id.clone(), data.clone()));

            // local modpacks have no sync data, so every mod in them is listed
            if !local_mp_call {
                let status = mod_sync_data.update_status();
                if only_updated && status != UpdateStatus::UpdateAvailable {
                    return None
                }
                if only_incompatible && status != UpdateStatus::NoCompatibleVersion {
                    return None
                }
            }

            let file_is_symlink = mod_dir.join(filename).is_symlink();
           
            let pkg = config.pkg.iter().find(|p| p.mod_id.eq_ignore_ascii_case(&mod_info.mod_id));

            if only_pinned && pkg.is_none() {
                return None
            }

            if let Some((enabled, disabled_mods)) = &enabled_filter {
                let is_disabled = disabled_mods.contains(&mod_info.mod_id, mod_info.version.as_deref().unwrap_or_default());
                if *enabled == is_disabled {
                    return None
                }
            }
            
            let cells: Vec<Cell> = list_columns.cells.iter().filter_map(|(column, properties)| {
                
                let color = properties.color.clone();
                let attr = properties.attribute.clone();

                match <ListColumn as FromStr>::from_str(column) {
                    Ok(ListColumn::Name) => {
                        Some(prep_cell(&mod_info.name, color, attr, None, None))
                    },
                    Ok(ListColumn::ModId) => {
                        
                        let (mut txt, mut the_color) = (String::new(), color);
                        
                        let mid = if !mod_info.mod_id.is_empty() {
                            mod_info.mod_id.clone().to_lowercase()
                        } else if !mod_sync_id.is_empty() {
                            mod_sync_id.clone().to_lowercase()
                        } else {
                            String::from("UNKNOWN")
                        };
                        
                        if modpack_call && config.modpacks.enabled.contains(&mid) {
                            txt += "(enabled) ";
                            the_color = Some(CellColor::Green);
                        }
                        
                        if file_is_symlink {
                            txt += "(";
                            txt += enabled_modpacks.iter()
                                .find(|(_,v)| v.contains(&mid))
                                .map_or("?modpack?",|(k,_)| k);
                            
                            txt += ") ";
                            the_color = Some(CellColor::DarkYellow);
                        }
                        
                        Some(prep_cell(txt + &mid, the_color, attr, None, None))
                    },
                    Ok(ListColumn::Version) => {
                        // a version we can't parse is still worth showing. An empty or non
                        // numeric one used to panic here and take the whole listing down,
                        // sync has always just warned and carried the raw string through
                        let raw = mod_info.version.clone().unwrap_or_default();
                        let txt = parse_version(&raw).map_or(raw, |parsed| parsed.to_string());

                        Some(prep_cell(txt, color, attr, None, Some(CellAlignment::Right)))
                    },
                    Ok(ListColumn::LatestVersion) => {
                        // No need to show LatestVersion for local modpack, they are always the latest version
                        if local_mp_call {
                            return None    
                        }
                        
                        let latest = mod_sync_data.latest_known_version.clone();
                        let mut pinned = String::new(); 
                        if pkg.is_some() {
                            pinned += " (pinned)";
                        }
                        
                        if mod_sync_data.update_status() == UpdateStatus::NoCompatibleVersion {
                            Some(prep_cell(format!("no compatible version{pinned}"), Some(CellColor::Red), Some(CellAttr::Bold), None, Some(CellAlignment::Right)))
                        } else if latest == mod_info.version.clone().unwrap_or(String::new()) {
                            Some(prep_cell((latest + &pinned).as_str(), color, attr, None, Some(CellAlignment::Right)))
                        } else {
                            Some(prep_cell((latest + &pinned).as_str(), Some(CellColor::Red), Some(CellAttr::Bold), None, Some(CellAlignment::Right)))
                        }

                    },
                    Ok(ListColumn::PinnedVersion) => {
                        Some(pkg.and_then(|mod_pkg| mod_pkg.pinned_version.as_ref())
                            .map_or_else(
                                || prep_cell("", color.clone(), attr.clone(), None, Some(CellAlignment::Right)),
                                |pinned_version| prep_cell(pinned_version, color.clone(), attr.clone(), None, Some(CellAlignment::Right))
                            ))
                    }
                    Ok(ListColumn::Description) => {
                        let mut txt = sanitize_string(&mod_info.description.clone().unwrap_or(String::new()));

                        if let Some(out) = &export {
                            if matches!(out, ListExport::Csv) {
                                txt = format_for_csv(txt);
                            }
                        }

                        Some(prep_cell(&txt, color, attr, None, None))
                    },
                    Ok(ListColumn::Deps) => {
                        let mut deps = this_mod_deps(mod_info);
                        let mut table_sep = Some(',');
                        if let Some(out) = &export {
                           if matches!(out, ListExport::Csv) {
                               deps = format_for_csv(deps);
                               table_sep = None;
                           }
                        }

                        Some(prep_cell(&deps, color, attr, table_sep, None))
                    }
                    Ok(ListColumn::MissingDeps) => {
                        if modpack_call {
                            return None;
                        }
                        let mut missing = this_mod_missing_deps(filename, &missing_deps);
                        let mut table_sep = Some(',');
                        // if output === csv, replace all , with space
                        if let Some(out) = &export {
                           if matches!(out, ListExport::Csv) {
                               missing = format_for_csv(missing);
                               table_sep = None;
                           }
                        }
                        
                        Some(prep_cell(&missing, color, attr, table_sep, None))
                    }
                    Ok(ListColumn::Filename) => {
                        Some(prep_cell(filename.as_str(), color, attr, None, None))
                    },
                    
                    Ok(ListColumn::GameVersion) => {
                        // show a range from oldest to newest, newest is always the first value of the list
                        let gv = &mod_sync_data.game_versions;
                        let game_versions = if gv.len() > 1  {
                            format!("{} - {}", gv[gv.len() - 1], gv[0])
                        } else if let Some(out) = &export {
                            if matches!(out, ListExport::Csv) {
                                gv.join(" ")
                            } else {
                                gv.join(",")
                            }
                        } else {
                            gv.join(",")
                        };
                        Some(prep_cell(&game_versions, color, attr, None, Some(CellAlignment::Right)))
                    }
                    Ok(ListColumn::LastUpdateLocal 
                       | ListColumn::LastUpdateRemote 
                       | ListColumn::HasBackup) => {
                        Some(prep_cell("NOT IMPLEMENTED", color, attr, None, None))
                    }
                    Ok(ListColumn::Changelog) => {
                        // let mut changelog = sanitize_string(&mod_sync_data.latest_changelog);
                        let mut changelog = &mod_sync_data.latest_changelog;

                        let out =  html_parse(&mut changelog, usize::from(table.width().unwrap_or_default())).unwrap_or_default();
                        let changelog = if let Some(output) = &export {
                            if matches!(output, ListExport::Csv) {
                                format_for_csv(out)
                            } else {
                                out
                            }
                        } else {
                           out
                        };
                        
                        Some(prep_cell(changelog, color, attr, None, None))
                    }
                    Ok(ListColumn::Website) => {
                        Some(prep_cell(mod_info.website.clone().unwrap_or_default().as_str(), color, attr, None, None))
                    },
                    Ok(ListColumn::ModURL) => {
                        let url = format!("https://mods.vintagestory.at/show/mod/{}", mod_sync_data.asset_id);

                        Some(prep_cell(url, color, attr, None, None))
                    }
                    _ => Some(prep_cell("", color, attr, None, None))
                } 
            }).collect();



            Option::from(Row::from(cells))
    }).collect();


    table.add_rows(rows);
    
    if let Some(out) = &export {
        if matches!(out, ListExport::Csv) {
            
           
            let writer: Box<dyn Write> = match write_file {
                Some(f) => Box::new(File::create(f)?),
                None => Box::new(stdout()),
            };
            
            let mut wtr = Writer::from_writer(writer);
            
            if let Some(row) = table.header() {
                write_record(&mut wtr, row.cell_iter().map(|c|c.content()))?;
            }

            for row in table.row_iter() {
                write_record(&mut wtr, row.cell_iter().map(|c|c.content()))?;
            }
            
           
            wtr.flush()?;
        }
    } else {

        println!("{table}");
        print!("{} {}", "Total Mod Count:".bright_green().bold().on_black(), installed_mods.len().to_string().bright_purple().on_black());

        // only worth a mention when they've actually set one
        if !config.pinned_game_version.is_empty() {
            print!(" - {}: {}", "Pinned Game Version".bright_green().bold().on_black(), config.pinned_game_version.bright_purple().on_black());
        }

        if config.show_execution_time {
            let elapsed = format!("{:.2}", start_time.elapsed().as_secs_f64());
            print!(" - {}: {}{}","List operation took".bright_green().bold().on_black(), elapsed.bright_purple().on_black(), "s".bright_yellow().on_black());
        }

        // the footer is built up with print!, so it needs closing off here or the line never ends
        println!();
    }

    Ok(())
}

/// simple helper method for writer a record to the CSV writer. to avoid duplicate code
fn write_record<I, T>(writer: &mut Writer<Box<dyn Write>>, collection: I) -> Result<(),RustiqueError>
where 
    I: IntoIterator<Item=T>,
    T: AsRef<[u8]>
{
    writer.write_record(collection).map_err(|e| RustiqueError::SimpleError(e.to_string()))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn mod_with_deps(deps: &[(&str, &str)]) -> ModInfo {
        ModInfo {
            mod_id: "parent".into(),
            dependencies: deps.iter().map(|(id, v)| ((*id).to_string(), (*v).to_string())).collect::<HashMap<_, _>>(),
            ..Default::default()
        }
    }

    fn missing(mod_id: &str, version: &str, from_file: &str) -> Install {
        Install {
            mod_id: mod_id.into(),
            version_to_install: version.into(),
            current_file_path: Some(PathBuf::from(from_file)),
            ..Default::default()
        }
    }

    #[test]
    fn deps_column_lists_installed_and_missing_deps_without_base_game() {
        let info = mod_with_deps(&[("game", "1.21.0"), ("Survival", ""), ("zlib", "1.0.0"), ("alib", "2.1.0")]);
        assert_eq!(this_mod_deps(&info), "[alib@2.1.0], [zlib@1.0.0]");
    }

    #[test]
    fn deps_column_omits_empty_version() {
        let info = mod_with_deps(&[("alib", "")]);
        assert_eq!(this_mod_deps(&info), "[alib]");
    }

    #[test]
    fn missing_deps_column_only_shows_this_files_requirements() {
        let list = vec![
            missing("shared", "1.0.0", "a.zip"),
            missing("shared", "2.0.0", "b.zip"),
            missing("onlyb", "0.1.0", "b.zip"),
        ];
        assert_eq!(this_mod_missing_deps("a.zip", &list), "[shared@1.0.0]");
        assert_eq!(this_mod_missing_deps("b.zip", &list), "[onlyb@0.1.0], [shared@2.0.0]");
        assert_eq!(this_mod_missing_deps("c.zip", &list), "");
    }

    #[test]
    fn sync_entry_prefers_mod_id_over_name() {
        let mut sync = BTreeMap::new();
        sync.insert("other".to_string(), ModSyncInfo { mod_name: "Parent".into(), ..Default::default() });
        sync.insert("parent".to_string(), ModSyncInfo { mod_name: "Renamed".into(), ..Default::default() });
        let info = ModInfo { mod_id: "Parent".into(), name: "Parent".into(), ..Default::default() };
        assert_eq!(find_sync_entry(&sync, "x.zip", &info).map(|(id, _)| id.as_str()), Some("parent"));
    }
}
