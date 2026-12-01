//! The config file, `$XDG_CONFIG_HOME/custco/config.kdl`, which is KDL in the style of niri's.
//!
//! A config file counts only as a whole. Reading it goes through two steps, parsing and then
//! validation, and any problem in either one turns the whole file down, so nothing from a
//! half-right file is ever used. A file turned down at startup leaves custco on the defaults,
//! and one turned down later leaves custco on the config it already has. Either way custco
//! carries on, and the problems go to the log and the screen. `crate::config::reload` watches
//! the file and applies each new version that comes through both steps.

mod parse;
pub mod reload;
mod schema;
mod validate;

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub use schema::*;
pub use validate::Problem;

/// Where the config file is, or nothing when there's no home directory to find it in.
pub fn path() -> Option<PathBuf> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config_home.join("custco").join("config.kdl"))
}

/// Reads, parses and validates the config file at `path`. No file at all is the default config.
pub fn read(path: &Path) -> Result<Config, Vec<Problem>> {
    match fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(vec![Problem::whole_file(format!(
            "custco couldn't read the file: {error}"
        ))]),
    }
}

/// Parses and validates a config file. Only a file without a single problem makes a config.
pub fn parse(text: &str) -> Result<Config, Vec<Problem>> {
    let (parsed, mut problems) = parse::parse_document(text)?;
    problems.extend(validate::validate(&parsed));
    if problems.is_empty() {
        Ok(parsed.config)
    } else {
        Err(problems)
    }
}
