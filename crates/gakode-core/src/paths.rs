use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use thiserror::Error;

use crate::ChatId;

#[derive(Debug, Error)]
pub enum PathsError {
    #[error("{0} is not set and no default is available")]
    MissingEnv(&'static str),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
}

#[derive(Clone, Debug)]
pub struct Paths {
    pub config_file: PathBuf,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
}

impl Paths {
    pub fn from_env() -> Result<Self, PathsError> {
        Self::from_lookup(|name| std::env::var_os(name))
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self, PathsError> {
        let env_path = |name: &str| {
            lookup(name)
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
        };
        let xdg_dir = |var: &'static str, home_fallback: &str| -> Result<PathBuf, PathsError> {
            if let Some(p) = env_path(var) {
                return Ok(p);
            }
            let home = env_path("HOME").ok_or(PathsError::MissingEnv("HOME"))?;
            Ok(home.join(home_fallback))
        };

        let config_file = match env_path("GAKODE_CONFIG") {
            Some(p) => p,
            None => xdg_dir("XDG_CONFIG_HOME", ".config")?
                .join("gakode")
                .join("config.json"),
        };
        let state_dir = xdg_dir("XDG_STATE_HOME", ".local/state")?.join("gakode");
        let runtime_dir = env_path("XDG_RUNTIME_DIR")
            .ok_or(PathsError::MissingEnv("XDG_RUNTIME_DIR"))?
            .join("gakode");

        Ok(Self {
            config_file,
            state_dir,
            runtime_dir,
        })
    }

    pub fn ensure(&self) -> io::Result<()> {
        for dir in [
            self.config_file.parent(),
            Some(self.state_dir.as_path()),
            Some(self.runtime_dir.as_path()),
        ]
        .into_iter()
        .flatten()
        {
            fs::create_dir_all(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    pub fn socket(&self) -> PathBuf {
        self.runtime_dir.join("daemon.sock")
    }

    pub fn credentials(&self) -> PathBuf {
        self.state_dir.join("credentials.json")
    }

    pub fn projects(&self) -> PathBuf {
        self.state_dir.join("projects.json")
    }

    pub fn chats(&self) -> PathBuf {
        self.state_dir.join("chats")
    }

    pub fn claude_cwd(&self, chat: &ChatId) -> PathBuf {
        self.state_dir.join("claude").join(chat.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        move |name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| OsString::from(*v))
        }
    }

    #[test]
    fn uses_xdg_dirs_and_appends_gakode() {
        let paths = Paths::from_lookup(lookup(&[
            ("XDG_CONFIG_HOME", "/cfg"),
            ("XDG_STATE_HOME", "/state"),
            ("XDG_RUNTIME_DIR", "/run"),
        ]))
        .unwrap();
        assert_eq!(paths.config_file, PathBuf::from("/cfg/gakode/config.json"));
        assert_eq!(paths.state_dir, PathBuf::from("/state/gakode"));
        assert_eq!(paths.runtime_dir, PathBuf::from("/run/gakode"));
    }

    #[test]
    fn gakode_config_overrides_the_default_config_file() {
        let paths = Paths::from_lookup(lookup(&[
            ("GAKODE_CONFIG", "/custom/config.json"),
            ("XDG_STATE_HOME", "/state"),
            ("XDG_RUNTIME_DIR", "/run"),
        ]))
        .unwrap();
        assert_eq!(paths.config_file, PathBuf::from("/custom/config.json"));
    }

    #[test]
    fn falls_back_to_home_when_xdg_vars_are_unset() {
        let paths = Paths::from_lookup(lookup(&[
            ("HOME", "/home/user"),
            ("XDG_RUNTIME_DIR", "/run"),
        ]))
        .unwrap();
        assert_eq!(
            paths.config_file,
            PathBuf::from("/home/user/.config/gakode/config.json")
        );
        assert_eq!(
            paths.state_dir,
            PathBuf::from("/home/user/.local/state/gakode")
        );
    }

    #[test]
    fn missing_runtime_dir_is_an_error() {
        let err = Paths::from_lookup(lookup(&[("HOME", "/home/user")])).unwrap_err();
        assert!(matches!(err, PathsError::MissingEnv("XDG_RUNTIME_DIR")));
    }
}
