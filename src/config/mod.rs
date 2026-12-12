//! The config file, which is KDL in the style of niri's. The user's own is
//! `$XDG_CONFIG_HOME/custco/config.kdl`, and when there isn't one, the system's,
//! `/etc/custco/config.kdl`, is used in its place. It's one file or the other, never a mix of
//! the two.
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

/// The config file for the whole system, used when the user has none of their own.
const SYSTEM_PATH: &str = "/etc/custco/config.kdl";

/// Where the user's own config file goes, or nothing when there's no home directory for it.
fn user_path() -> Option<PathBuf> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config_home.join("custco").join("config.kdl"))
}

/// The config file to use right now: the user's own if it's there, or else the system's. With
/// neither there, it's where the user's would go, so that's the path the log names.
pub fn path() -> PathBuf {
    choose(user_path(), Path::new(SYSTEM_PATH))
}

fn choose(user: Option<PathBuf>, system: &Path) -> PathBuf {
    // Following symlinks, so a link to nothing doesn't count as a file.
    let exists = |path: &Path| fs::metadata(path).is_ok();
    match user {
        Some(user) if exists(&user) || !exists(system) => user,
        _ => system.to_owned(),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_users_file_comes_before_the_systems() {
        let dir = std::env::temp_dir().join(format!("custco-choose-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let user = dir.join("user.kdl");
        let system = dir.join("system.kdl");

        // With neither there, it's the user's, and the system's when there's no home at all.
        assert_eq!(choose(Some(user.clone()), &system), user);
        assert_eq!(choose(None, &system), system);

        fs::write(&system, "").unwrap();
        assert_eq!(choose(Some(user.clone()), &system), system);

        fs::write(&user, "").unwrap();
        assert_eq!(choose(Some(user.clone()), &system), user);

        fs::remove_dir_all(&dir).unwrap();
    }
}
