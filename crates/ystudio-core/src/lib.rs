//! Headless engine for Yardstick Development Studio.
//!
//! Everything here is GUI-agnostic and unit tested: the GUI crate only renders
//! state owned by these types and forwards user intent to them.

pub mod agent;
pub mod agent_stream;
pub mod chat;
pub mod diagnostics;
pub mod elevation;
pub mod fields;
pub mod git;
pub mod harness;
pub mod icons;
pub mod intake;
pub mod lint;
pub mod overrides;
pub mod site_overrides;
pub mod pipeline;
pub mod plugin;
pub mod prereqs;
pub mod process;
pub mod promote;
pub mod recipe;
pub mod results;
pub mod review;
pub mod settings;
pub mod textdiff;
pub mod setup;
pub mod tenant;
pub mod update;
pub mod usage;
pub mod validation;
pub mod vm;
pub mod workspace;
pub mod ylog;

pub use workspace::{Workspace, WorkspaceKind};

pub const DEFAULT_REPO_URL: &str = "https://github.com/jeffpearson1/Yardstick";
pub const DEFAULT_PRODUCTION_PATH: &str = r"C:\Intune\Yardstick";

/// Lower-cased, separator-normalised, trailing-slash-free path for comparisons.
pub fn normalize_path(path: &std::path::Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut s = resolved.to_string_lossy().replace('/', "\\");
    // Canonical network paths are `\\?\UNC\server\share`.
    if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
        s = format!(r"\\{stripped}");
    } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
        s = stripped.to_string();
    }
    while s.ends_with('\\') && s.len() > 3 {
        s.pop();
    }
    s.to_lowercase()
}

pub fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    normalize_path(a) == normalize_path(b)
}

/// Reads a text file, tolerating a UTF-8 BOM (Windows PowerShell 5.1 writes one).
pub fn read_text(path: &std::path::Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn network_paths_compare_with_their_canonical_form() {
        assert_eq!(super::normalize_path(Path::new(r"\\?\UNC\Server\Share\Icons\")), r"\\server\share\icons");
        assert!(super::same_path(Path::new(r"\\?\UNC\server\share\Icons"), Path::new(r"\\Server\Share\icons\")));
        assert_eq!(super::normalize_path(Path::new(r"\\?\C:\Missing\Folder")), r"c:\missing\folder");
    }
}
