#![warn(clippy::perf, clippy::pedantic)]
#![warn(clippy::manual_string_new)]
#![allow(
    clippy::redundant_closure_for_method_calls,
    clippy::struct_field_names,
    clippy::doc_markdown,
    clippy::unnecessary_wraps
)]

mod cli_commands;
mod commands;
mod logging;
mod modpack;
mod updater;

#[cfg(windows)]
mod windows_funcs;

use crate::cli_commands::{Cli, Commands, ShellType};
use crate::commands::delete::{delete_all, delete_cmd};
use crate::commands::download::download;
use crate::commands::info::info;
use crate::commands::install::{install_cmd, install_missing_deps};
use crate::commands::list::cmd_list;
use crate::commands::search::search;
use crate::commands::sync::daily_file_syncs;
use crate::logging::{VerboseLevel, init_logging};
use crate::commands::arg_structs::modpack_args::ModpackSubCommands;
use crate::modpack::modpack_commands::parse_modpack_commands;
use crate::updater::update_manager;
use crate::updater::update_manager::check_for_update;
use crate::commands::config::parse_config_args;
use clap::{CommandFactory, FromArgMatches};
use clap_complete::{Shell, generate};
use comfy_table::{Attribute, CellAlignment, Color};
use commands::sync::sync;
use commands::update::update_mods;
use owo_colors::OwoColorize;
use std::fs::File;
use std::io::{self, stdin, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, exit};
use std::time::Instant;
use dirs::home_dir;
use tracing::{debug, error, info, warn};
use rustique_core::config::config_manager::{get_config, init_config};
use rustique_core::information_utils::{elapsed_footer, notice, rustique_message, CellData, RustiqueMessage};
use rustique_core::rustique_errors::{handle_err_result, ErrorMsgFn};
use rustique_core::rustique_options::RustiqueOptions;
use rustique_core::traits::ref_ext::PathRef;
use rustique_core::traits::string_ext::StrLowerExt;
use rustique_core::utils::{get_expanded_path, sorted_game_versions};

fn main() {
    // Initialize the Tokio runtime
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed to create Tokio runtime");

    rt.block_on(async_main());
}

#[allow(clippy::too_many_lines)]
async fn async_main() {
    let cmd = Cli::command();
    let cli = Cli::from_arg_matches(&cmd.get_matches()).unwrap_or_else(|_| {
        error!("Error attempting to parse CLI arguments: ");
        exit(1)
    });


    let verbosity = if cli.debug {
        VerboseLevel::Debug
    } else if cli.verbose {
        VerboseLevel::Verbose
    } else {
        VerboseLevel::Default
    };
    init_logging(&verbosity);
    
    // setup the config global
    handle_err_result(init_config(), "init_config: ", false, ErrorMsgFn::Debug);

    if cli.verbose {
        info!("Verbose logging enabled");
    }

    if cli.debug {
        debug!("Debug logging enabled");
    }

    // Check if the windows path needs to be updated before we do anything else
    #[cfg(windows)]
    {
        // Prevent the message from popping up if you are calling config.
        // This lets you disable the message WITHOUT being annoyed again by the update call
        if !matches!(cli.command, Commands::Config { .. }) {
            let update_windows_default_loc = {
                let config = get_config().read().await;
                config.update_default_windows_loc
            };

            if update_windows_default_loc {
                match windows_funcs::check_old_default_windows().await {
                    Ok(_) => {}
                    Err(e) => {
                        error!("Error attempting to update default mod path {}", e);
                    }
                }
            }
        }
    }

    // --jobs beats the config file, but only for this run. Nothing gets saved
    if let Some(jobs) = cli.jobs {
        get_config().write().await.jobs = jobs;
    }

    let mod_opts: RustiqueOptions = RustiqueOptions::default();
    let mut mod_dir = mod_opts.get_mod_path().await;
    // the mods_dir from the rustique-cli takes priority from all other means, including the config file
    if cli.mods_dir.is_some() {
        mod_dir = get_expanded_path(PathBuf::from(cli.mods_dir.clone().unwrap_or(String::new())));
        if !mod_dir.exists() {
            notice(
                "The directory you specified is not valid. Check your input for typos and try again.",
                Some(Color::Yellow),
                vec![Attribute::Bold],
            );
            exit(1);
        }
    } else if needs_mod_dir(&cli.command) && (mod_dir.as_os_str().is_empty() || !mod_dir.exists()) {
        // rustique_options used to panic here. It hands back nothing now and we say something
        // the user can act on instead of dumping a backtrace at them
        no_mod_dir_found();
    }

    // Don't use a global here, The RwLock needs to be as local as possible or rustique hangs when its called
    // let config = get_config().read().await;

    // don't display the update message we are calling anything with self as it already dealt with updates
    if !matches!(&cli.command, Commands::RustiqueSelf(_)) {
        let config = get_config().read().await;
        let _ = check_for_update(config.check_for_updates, true).await;
    }

    if cli.with_mpk.is_some() {
        let config = get_config().read().await;
        mod_dir = Path::new(&config.modpacks.modpack_dir)
            .join("installed")
            .join(cli.with_mpk.clone().unwrap_or(String::new()));
        if !mod_dir.exists() {
            notice(
                "The modpack you specified isn't installed. Double check your spelling and try again.",
                Some(Color::Yellow),
                vec![Attribute::Bold],
            );
            exit(1);
        }
    }

    info!("Operating on mods dir: {:?}", mod_dir);
    match &cli.command {
        Commands::Sync(args) => {
            // Sync will add a rustique-sync.json to a valid mod_dir
            if args.sync_search_db {
                handle_err_result(
                    daily_file_syncs(args.sync_search_db).await,
                    "Failed calling sync_search_db",
                    true,
                    ErrorMsgFn::Error,
                );
            } else {
                handle_sync_call(&mod_dir, false).await;
            }
            // else if args.sync_game_versions {
            //     handle_err_result(
            //         game_version_sync(args.sync_game_versions).await,
            //         "Failed calling sync_game_version",
            //         true,
            //         ErrorMsgFn::Error,
            //     );
            // } else {
            //     handle_sync_call(&mod_dir, false).await;
            // }
        }
        Commands::List(args) => {
            if args.game_versions.is_some() {
                let sorted_versions = match sorted_game_versions().await {
                    Ok(v) => v,
                    Err(e) => {
                        notice(e.to_string(), Some(Color::Yellow), vec![Attribute::Bold]);
                        exit(1);
                    }
                };
                let filter_by = &args.game_versions.clone().unwrap_or("1.20".into());

                let versions: Vec<String> = sorted_versions
                    .into_iter()
                    .filter(|v| v.lower_contains(filter_by))
                    .collect();
                notice(
                    format!("[{}]", versions.join("], [").as_str()),
                    Some(Color::Yellow),
                    vec![],
                );
            } else {
                handle_err_result(
                    cmd_list(
                        &mod_dir,
                        args.updates,
                        args.incompatible,
                        args.pinned,
                        args.enabled_filter(),
                        false,
                        false,
                        args.export_args.columns.clone(),
                        args.export_args.export_as.clone(),
                        args.export_args.file_path.clone(),
                    )
                    .await,
                    "Failed to display list",
                    true,
                    ErrorMsgFn::Error,
                );
            }
        }
        Commands::Update(args) => {
            match update_mods(&mod_dir, args.mod_ids.clone(), args.keep_old_files).await {
                Ok(()) => {
                    handle_sync_call(&mod_dir, false).await;
                }
                Err(e) => {
                    warn!("{}\n\r", e.to_string().red().bold());
                    exit(1);
                }
            }
        }
        Commands::Download(args) => {
            handle_err_result(
                download(args).await,
                "Failed download:",
                true,
                ErrorMsgFn::Error,
            );
        }
        Commands::Install(args) => {
            let start_time = Instant::now();
            // install_cmd and install_missing_deps take their own read guard, don't hold one across them
            let show_execution_time = get_config().read().await.show_execution_time;

            if !args.mod_ids.is_empty() {
                match install_cmd(&mod_dir, args.mod_ids.clone(), args.force, args.ignore_dependencies).await {
                    Ok(()) => {
                        handle_sync_call(&mod_dir, false).await;
                    }
                    Err(e) => {
                        error!("{}", e);
                    }
                }
            }

            if args.missing_dependencies {
                match install_missing_deps(&mod_dir, args.mod_ids.clone(), &mod_dir).await {
                    Ok(()) => {
                        handle_sync_call(&mod_dir, false).await;
                    }
                    Err(e) => {
                        error!("{}", e);
                    }
                }
            }

            if show_execution_time {
                elapsed_footer(start_time, "Install");
            }
           
            #[cfg(unix)]
            if args.wait {
                println!("Press enter to exit...");
                stdin().read_line(&mut String::new()).unwrap();
            }
        }
        Commands::Config(config_cmd) => {
            parse_config_args(config_cmd).await;
        }
        Commands::Misc { gen_auto_complete: Some(shell), .. } => {
            generate_completion(shell.clone());
        }
        #[cfg(unix)]
        Commands::Misc { one_click_setup: true, silent, autoclose, log_output, file_path, .. } => {
            one_click_setup(*silent, *autoclose, *log_output, file_path);
        }
        // This section is needed for windows to compile because one_click_setup is not available on windows
        Commands::Misc { .. } => {}
        Commands::Info(args) => {
            handle_err_result(
                info(args).await,
                "Failed to call Info:",
                true, ErrorMsgFn::Info,
            );
        }
        Commands::Search(args) => {
            handle_err_result(
                search(args).await,
                "Search failed:",
                true,
                ErrorMsgFn::Error,
            );
        }
        Commands::Modpack(cmds) => {
            parse_modpack_commands(cmds, &mod_dir).await;
        }
        Commands::RustiqueSelf(args) => {
            if args.check_updates {
                handle_err_result(
                    check_for_update(false, false).await,
                    "Update check failed:",
                    true,
                    ErrorMsgFn::Error,
                );
            }

            if args.update {
                handle_err_result(
                    update_manager::self_update_binary(args.force).await,
                    "Rustique update failed",
                    true,
                    ErrorMsgFn::Error,
                );
            }
        }

        Commands::Delete(args) => {
            if !args.mod_id.is_empty() {
                handle_err_result(
                    delete_cmd(&mod_dir, args.mod_id.clone(), args.mod_backups, args.with_deps).await,
                    "Unable to delete mod(s)",
                    true,
                    ErrorMsgFn::Error,
                );
            }

            if let Some(which) = &args.all {
                handle_err_result(
                    delete_all(&mod_dir, which).await,
                    &format!("Unable to delete all mod(s) in {}", mod_dir.display()),
                    true,
                    ErrorMsgFn::Error,
                );
            }
        }
    }
}

/// Commands that actually need somewhere to put mods. Everything else (config, search, the
/// game downloader, self update) works fine without one, so don't stop those over it.
fn needs_mod_dir(command: &Commands) -> bool {
    match command {
        Commands::Sync(_)
        | Commands::List(_)
        | Commands::Update(_)
        | Commands::Install(_)
        | Commands::Delete(_) => true,

        // most modpack work happens inside the modpack directories. Only the ones that
        // reach into the mods folder itself actually need one
        Commands::Modpack(cmds) => matches!(
            cmds.subcommand,
            ModpackSubCommands::Enable(_) | ModpackSubCommands::Disable(_) | ModpackSubCommands::Create(_)
        ),

        _ => false,
    }
}

/// Nothing usable came back from either the platform defaults or the config file. Tell the user
/// what we looked for and how to point us at the right place, then stop.
fn no_mod_dir_found() -> ! {
    let looked_at = if cfg!(windows) {
        "%APPDATA%\\VintagestoryData\\Mods"
    } else if cfg!(target_os = "macos") {
        "~/Library/Application Support/VintagestoryData/Mods  or  ~/.config/VintagestoryData/Mods"
    } else {
        "~/.config/VintagestoryData/Mods  or  the Flatpak path under ~/.var/app/at.vintagestory.VintageStory"
    };

    rustique_message(RustiqueMessage {
        header: Some(CellData::new(
            "Rustique couldn't find your Vintage Story mods folder".into(),
            Some(Color::Red), vec![Attribute::Bold], Some(CellAlignment::Center),
        )),
        message: vec![
            CellData::new("Nothing is set in your config, and the usual location doesn't exist on this machine.".into(), Some(Color::Yellow), vec![], Some(CellAlignment::Left)),
            CellData::new(format!("Looked for: {looked_at}"), Some(Color::Cyan), vec![], Some(CellAlignment::Left)),
            CellData::default(),
            CellData::new("Set it once and Rustique will remember:".into(), Some(Color::Yellow), vec![], Some(CellAlignment::Left)),
            CellData::new("rustique config set -m </path/to/your/mods/folder>".into(), Some(Color::Green), vec![Attribute::Bold], Some(CellAlignment::Left)),
            CellData::default(),
            CellData::new("Or point a single command at one:".into(), Some(Color::Yellow), vec![], Some(CellAlignment::Left)),
            CellData::new("rustique -m </path/to/your/mods/folder> list".into(), Some(Color::Green), vec![Attribute::Bold], Some(CellAlignment::Left)),
        ],
    });

    exit(1);
}

async fn handle_sync_call(mod_dir: impl PathRef, quiet: bool) {
    match sync(mod_dir.as_ref(), quiet, vec![]).await {
        Ok(_) => {}
        Err(e) => {
            error!("{}", e.to_string().red().bold());
            exit(1);
        }
    }
}

fn generate_completion(shell: ShellType) {
    let mut cmd = Cli::command();
    let shell: Shell = shell.into();

    // Generate the completion script to stdout
    generate(shell, &mut cmd, "rustique", &mut io::stdout());

    println!("\n# Completion script generated. To use it:");
    match shell {
        Shell::Bash => {
            println!("# Save the above output to ~/.local/share/bash-completion/completions/rustique");
            println!("# Or run: rustique misc --gen-auto-complete bash > ~/.local/share/bash-completion/completions/rustique");
        }
        Shell::Zsh => {
            println!("# Save the above output to ~/.zsh/completion/_rustique");
            println!("# Or run: rustique misc --gen-auto-complete zsh > ~/.zsh/completion/_rustique");
            println!("# Then add to your .zshrc: fpath=(~/.zsh/completion $fpath)");
        }
        Shell::Fish => {
            println!("# Save the above output to ~/.config/fish/completions/rustique.fish");
            println!("# Or run: rustique misc --gen-auto-complete fish > ~/.config/fish/completions/rustique.fish");
        }
        Shell::PowerShell => {
            println!("# Save the above output to a file and source it in your PowerShell profile");
            println!("# Or run: rustique misc --gen-auto-complete powershell > rustique.ps1");
        }
        _ => {}
    }
}

// Thanks coolcoder613 for the 1-click install setup!
//
#[cfg(unix)]
fn one_click_setup(silent_install: bool, autoclose: bool, log_output: bool, file_path: &str) {

    let exe_path = match std::env::current_exe() {
        Ok(exe_path) => exe_path,
        Err(e) => {
            error!("Unable to get Rustique executable path: {e}");
            exit(1);
        }
    };

    let set_log_path = if log_output {
        // We use tee here so that the user still see's output and "Press any key to close" if they've not enabled silent
        let build_redirect = |s: &str| {
            if silent_install {
                format!(">> {s}")
            } else {
                format!("| tee {s}")
            }
        };

        let default_log_path = "/tmp/rustique.log";
        let lp = Path::new(file_path); // file_path is always set from at least the default value set in clap
        let chosen_log_path = if lp.parent().is_some_and(|p| p.exists() && p.is_dir()) {
            &lp.to_string_lossy()
        } else {
            notice(
                "Could not find valid directory for provided log file path. Setting path to default /tmp/rustique.log",
                   Some(Color::Yellow), vec![]
            );
            default_log_path
        };

        build_redirect(chosen_log_path)
    } else { String::new() } ;

    let set_silent = if silent_install { "false" } else { "true" };
    let set_autoclose = if autoclose || silent_install { "" } else { "-w " };
    let file_txt = include_str!("rustique.desktop");
    
    let text = file_txt
        .replace("{RUSTIQUE_PATH}", &exe_path.to_string_lossy())
        .replace("{SILENT}", set_silent)
        .replace("{LOG_PATH}", &set_log_path)
        .replace("{AUTOCLOSE}", set_autoclose);
    
    let rustique_desktop_path = if let Some(home) = home_dir() {
        home.join(".local/share/applications/rustique.desktop")
    } else {
        error!("Unable to access your home directory. Check your permissions and try again. ");
        exit(1);
    };

    match File::create(rustique_desktop_path) {
        Ok(mut desktop_file) => match desktop_file.write_all(text.as_bytes()) {
            Ok(()) => {
                let _ = Command::new("xdg-mime")
                    .arg("default")
                    .arg("rustique.desktop")
                    .arg("x-scheme-handler/vintagestorymodinstall")
                    .status();
                notice(
                    "Desktop file for 1-click mod install created successfully.",
                    Some(Color::Green),
                    vec![],
                );
            }
            Err(e) => {
                error!("Failed to write to desktop file: {}", e);
            }
        },
        Err(e) => {
            error!("Failed to open desktop file: {}", e);
        }
    }
}
