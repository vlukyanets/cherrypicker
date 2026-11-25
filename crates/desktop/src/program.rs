//! Finding executables: for `TryExec`, for picking a terminal, and to list the commands
//! that can be run.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The executable `name` resolves to: a path containing `/` is checked as it is, a bare
/// name is looked up in `path_var` (the `PATH` value). Relative `PATH` entries are skipped:
/// what they point at depends on the working directory.
pub fn find_program(name: &str, path_var: Option<&str>) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    if name.contains('/') {
        let path = Path::new(name);
        return is_executable(path).then(|| path.to_path_buf());
    }
    path_var?
        .split(':')
        .map(Path::new)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

/// The names of the executables in `path_var` (the `PATH` value), sorted, each once (the
/// first directory has it, as for the shell). Relative entries and names that are not
/// UTF-8 are skipped.
pub fn programs_on_path(path_var: Option<&str>) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    let dirs = path_var.unwrap_or("").split(':').map(Path::new).filter(|dir| dir.is_absolute());
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else { continue };
            if !names.contains(&name) && is_executable(&entry.path()) {
                names.insert(name);
            }
        }
    }
    names.into_iter().collect()
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make(path: &Path, mode: u32) {
        std::fs::write(path, "#!/bin/sh\n").expect("write file");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("set mode");
    }

    #[test]
    fn searches_path_in_order_and_needs_the_executable_bit() {
        let root = tempfile::tempdir().expect("temp dir");
        let (first, second) = (root.path().join("first"), root.path().join("second"));
        std::fs::create_dir_all(&first).expect("create dir");
        std::fs::create_dir_all(&second).expect("create dir");
        make(&first.join("tool"), 0o644);
        make(&second.join("tool"), 0o755);
        make(&first.join("both"), 0o755);
        make(&second.join("both"), 0o755);
        let path_var = format!("relative:{}:{}", first.display(), second.display());

        assert_eq!(find_program("tool", Some(&path_var)), Some(second.join("tool")));
        assert_eq!(find_program("both", Some(&path_var)), Some(first.join("both")));
        assert_eq!(find_program("missing", Some(&path_var)), None);
        assert_eq!(find_program("tool", None), None);
        assert_eq!(find_program("", Some(&path_var)), None);
    }

    #[test]
    fn lists_the_executables_on_path_once_each() {
        let root = tempfile::tempdir().expect("temp dir");
        let (first, second) = (root.path().join("first"), root.path().join("second"));
        std::fs::create_dir_all(first.join("subdir")).expect("create dir");
        std::fs::create_dir_all(&second).expect("create dir");
        make(&first.join("zed"), 0o755);
        make(&first.join("both"), 0o755);
        make(&first.join("notes.txt"), 0o644);
        make(&second.join("both"), 0o755);
        make(&second.join("awk"), 0o755);
        std::os::unix::fs::symlink(second.join("awk"), first.join("gawk")).expect("symlink");
        let path_var = format!("relative:{}:{}:/no/such/dir", first.display(), second.display());

        assert_eq!(programs_on_path(Some(&path_var)), ["awk", "both", "gawk", "zed"]);
        assert!(programs_on_path(None).is_empty());
    }

    #[test]
    fn checks_paths_directly() {
        let root = tempfile::tempdir().expect("temp dir");
        let tool = root.path().join("tool");
        make(&tool, 0o755);
        let tool_str = tool.to_str().expect("utf-8 path");
        assert_eq!(find_program(tool_str, None), Some(tool.clone()));
        let dir_str = root.path().to_str().expect("utf-8 path");
        assert_eq!(find_program(dir_str, None), None);
    }
}
