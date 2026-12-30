use std::ffi::OsStr;
use std::path::{Component, Path};

use serde_json::Value;

const PATH_ARGS: [&str; 3] = ["path", "source", "destination"];

/// Lexical confinement check, used to decide whether automatic edits apply and whether a
/// `DEFAULT_ALLOW` call's paths are confined (IF-06). Any `.git` path component makes the
/// call ineligible, even inside the project root. A call with none of `path`, `source` or
/// `destination` has nothing to confine, so it is trivially confined.
pub fn inside(root: &Path, args: &Value) -> bool {
    for key in PATH_ARGS {
        let Some(value) = args.get(key) else {
            continue;
        };
        let Some(candidate) = value.as_str() else {
            return false;
        };
        if !is_inside(root, candidate) {
            return false;
        }
    }
    true
}

fn is_inside(root: &Path, candidate: &str) -> bool {
    let candidate = Path::new(candidate);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };

    let mut normalized: Vec<&OsStr> = Vec::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if normalized.pop().is_none() {
                    return false;
                }
            }
            Component::Normal(part) => {
                if part == OsStr::new(".git") {
                    return false;
                }
                normalized.push(part);
            }
            Component::RootDir | Component::Prefix(_) => normalized.clear(),
        }
    }

    let root_normalized: Vec<&OsStr> = root
        .components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part),
            _ => None,
        })
        .collect();

    normalized.len() >= root_normalized.len()
        && normalized[..root_normalized.len()] == root_normalized[..]
}
