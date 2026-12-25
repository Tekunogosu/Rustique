use std::path::PathBuf;
use clap::{Args, ValueEnum};
use rustique_core::config::config_structs::ListColumn;

#[derive(Args, Debug, Clone)]
pub struct ListArgs {
    /// List only mods that have an update. With a pinned game or mod version, this is the newest release matching the pin, which can be lower than the installed version
    #[arg(short, long, default_value = "false", conflicts_with = "incompatible")]
    pub updates: bool,

    /// List only mods with no release matching the pinned game version or pinned mod version
    #[arg(short, long, default_value = "false")]
    pub incompatible: bool,
    
    /// List only mods that are version pinned
    #[arg(short, long, default_value = "false")]
    pub pinned: bool,

    /// (Does not work with modpack commands) List only mods that are enabled in the game's mod manager
    #[arg(long, default_value = "false", conflicts_with = "disabled")]
    pub enabled: bool,

    /// (Does not work with modpack commands) List only mods that are disabled in the game's mod manager
    #[arg(long, default_value = "false")]
    pub disabled: bool,

    /// (Does not work with modpack commands) List all game versions for MAJOR.MINOR: Example, Rustique list --game-versions 1.20, which will show all valid versions for 1.20.x, --game-versions 1 will show all versions 1.x.x
    #[arg(short, long, value_name = "MAJOR.MINOR")]
    pub game_versions: Option<String>,
   
    #[clap(flatten)]
    pub export_args: ListOutputArgs
}

impl ListArgs {
    /// `Some(true)` for --enabled, `Some(false)` for --disabled, `None` to list both
    pub fn enabled_filter(&self) -> Option<bool> {
        (self.enabled || self.disabled).then_some(self.enabled)
    }
}

#[derive(ValueEnum, Clone, Debug)]
pub enum ListExport {
    Csv,
}

#[derive(Args, Debug, Clone)]
pub struct ListOutputArgs {

    /// Instead of printing the text table, export to this type instead. IF you use csv AND show the changelog column, you may not be able to redirect to a file as long text can get truncated. Use -f /path/to/save.csv instead.
    #[arg(short, long)]
    pub export_as: Option<ListExport>,

    /// Show specific columns for the list output. This flag takes priority over the config values for the list display.
    #[arg(short, long, num_args = 1.., value_name = "COLUMNS")]
    pub columns: Vec<ListColumn>,

    /// Set this to save output to file INSTEAD of stdout, used with --export-as
    #[arg(short, long, value_name = "PATH", requires = "export_as")]
    pub file_path: Option<PathBuf>,
}