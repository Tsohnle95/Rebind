//! Per-user configuration storage with atomic replacement.
//!
//! Profiles live outside the project and outside `/tmp` so a fresh release and
//! a fresh user profile exercise different code paths (plan card 07/10).
//! Portable profile values are kept separate from local device identity: this
//! module only owns the directory choice and crash-safe file replacement.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use serde::de::DeserializeOwned;

/// Stable application identifier used for the per-user directory and the
/// macOS bundle identity.
pub const APP_ID: &str = "dev.periferal.configurator";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Resolve the per-user configuration directory.
///
/// `PERIFERAL_CONFIG_DIR` overrides the platform location; tests and the
/// fresh-profile acceptance check use it to avoid touching real settings.
pub fn config_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("PERIFERAL_CONFIG_DIR") {
        return PathBuf::from(dir);
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join(APP_ID);
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join(APP_ID);
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join(APP_ID);
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg).join(APP_ID);
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(".config").join(APP_ID);
        }
    }

    // Last resort: a hidden directory next to the process. Only reached when
    // the platform variables are missing entirely.
    PathBuf::from(".periferal-config")
}

/// Write `bytes` to `path` through a temporary file in the same directory and
/// an atomic rename, syncing both file and directory where the platform allows
/// it. A crash either leaves the old file or the new one, never a partial one.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination path has no parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no file name"))?
        .to_string_lossy()
        .into_owned();
    let serial = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(".{file_name}.tmp-{}-{serial}", std::process::id()));

    let result = (|| {
        let mut file = File::create(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)?;
        #[cfg(unix)]
        {
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    bytes.push(b'\n');
    write_atomic(path, &bytes)
}

/// Read and parse a JSON file. A missing file is `Ok(None)`; unreadable or
/// invalid content is an error the caller must turn into a recoverable state
/// (plan card 07: corrupted profile must not be fatal).
pub fn load_json_opt<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => {
            let value = serde_json::from_slice(&bytes)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
            Ok(Some(value))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Sample {
        name: String,
        values: Vec<u16>,
    }

    fn temp_dir(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "periferal-store-test-{}-{}-{}",
            std::process::id(),
            label,
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn json_round_trip_and_missing_file() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("nested").join("profiles.json");
        assert!(load_json_opt::<Sample>(&path).unwrap().is_none());

        let sample = Sample {
            name: "default".into(),
            values: vec![800, 1600],
        };
        write_json_atomic(&path, &sample).unwrap();
        assert_eq!(load_json_opt::<Sample>(&path).unwrap(), Some(sample));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn overwrite_replaces_content_and_leaves_no_temp_files() {
        let dir = temp_dir("overwrite");
        let path = dir.join("profiles.json");
        write_json_atomic(
            &path,
            &Sample {
                name: "a".into(),
                values: vec![],
            },
        )
        .unwrap();
        write_json_atomic(
            &path,
            &Sample {
                name: "b".into(),
                values: vec![1],
            },
        )
        .unwrap();

        let loaded: Sample = load_json_opt(&path).unwrap().unwrap();
        assert_eq!(loaded.name, "b");

        let names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["profiles.json".to_string()]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupted_json_is_an_error_not_a_panic() {
        let dir = temp_dir("corrupt");
        let path = dir.join("profiles.json");
        fs::write(&path, b"{ not json").unwrap();
        let err = load_json_opt::<Sample>(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn config_override_is_honoured() {
        // Only assert the override path, never the real user directory.
        let dir = temp_dir("override");
        // SAFETY: single-threaded test that immediately reads the variable
        // back; other tests do not depend on its value.
        unsafe { std::env::set_var("PERIFERAL_CONFIG_DIR", &dir) };
        assert_eq!(config_root(), dir);
        unsafe { std::env::remove_var("PERIFERAL_CONFIG_DIR") };
        fs::remove_dir_all(dir).unwrap();
    }
}
