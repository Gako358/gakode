use std::path::Path;

use gakode_contracts::ContextFile;

/// Above this many bytes, `AGENTS.md` is cut (not refused): large enough for a real
/// project instructions file, small enough to bound the prompt and the frame it
/// travels in. Not specified by IF-06; this is the worker's own choice.
pub const MAX_AGENTS_MD_BYTES: usize = 65_536;

/// Project context, per D-16 and IF-06: a project supplies only `AGENTS.md`, read from
/// the root only, never through a symlink that resolves outside the root (a malicious
/// or careless project could otherwise point it at an arbitrary host file).
pub fn read_context(root: &Path) -> Vec<ContextFile> {
    let Ok(canonical_root) = std::fs::canonicalize(root) else {
        return Vec::new();
    };
    let candidate = root.join("AGENTS.md");
    let Ok(canonical_candidate) = std::fs::canonicalize(&candidate) else {
        return Vec::new();
    };
    if !canonical_candidate.starts_with(&canonical_root) {
        return Vec::new();
    }
    match std::fs::read(&canonical_candidate) {
        Ok(bytes) => {
            let cut = bytes.len() > MAX_AGENTS_MD_BYTES;
            let bytes = if cut {
                &bytes[..MAX_AGENTS_MD_BYTES]
            } else {
                &bytes[..]
            };
            vec![ContextFile {
                path: "AGENTS.md".to_string(),
                text: String::from_utf8_lossy(bytes).into_owned(),
            }]
        }
        Err(_) => Vec::new(),
    }
}
