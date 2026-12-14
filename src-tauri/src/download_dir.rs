use std::{path::{Path, PathBuf}, sync::Mutex};
use tauri::{AppHandle, Manager};

const PREFERENCE_FILE: &str = "download-directory.json";

/// Folder Cinny saves downloaded files to. `None` means the system download
/// folder, which is also the fallback whenever the custom folder is unusable.
#[derive(Default)]
pub struct DownloadDirectory(Mutex<Option<PathBuf>>);

impl DownloadDirectory {
    pub fn load(app: &AppHandle) -> Self {
        let value = (|| -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
            let path = app.path().app_config_dir()?.join(PREFERENCE_FILE);
            read_preference(&path)
        })();
        match value {
            Ok(value) => Self(Mutex::new(value)),
            Err(_) => {
                eprintln!("Could not load download directory; using the system default");
                Self::default()
            }
        }
    }

    fn configured(&self) -> Option<PathBuf> {
        self.0.lock().map(|value| value.clone()).unwrap_or(None)
    }

    /// Redirects `default` — the destination the webview picked on its own,
    /// which already carries the suggested file name — into the configured
    /// folder. Returns `None` when no folder is configured or the configured
    /// folder cannot be used, keeping the webview's default destination.
    pub fn destination_for(&self, default: &Path) -> Option<PathBuf> {
        let directory = self.configured()?;
        // The folder may have been removed between sessions; recreate it and
        // fall back to the default destination when that is not possible.
        if !directory.is_dir() && std::fs::create_dir_all(&directory).is_err() {
            return None;
        }
        let filename = default.file_name()?;
        Some(unique_destination(&directory, Path::new(filename)))
    }

    fn save(&self, path: &Path, directory: &Path) -> Result<(), String> {
        let value = serde_json::to_string(&directory.to_string_lossy())
            .map_err(|_| "Could not save desktop settings")?;
        let mut current = self
            .0
            .lock()
            .map_err(|_| "Could not update desktop settings")?;
        let parent = path.parent().ok_or("Could not locate desktop settings")?;
        std::fs::create_dir_all(parent).map_err(|_| "Could not save desktop settings")?;
        // Replace only after the complete new value has been written. A failed
        // write must preserve the previous preference on disk and in memory.
        let temporary = path.with_extension("json.tmp");
        let result =
            std::fs::write(&temporary, value.as_bytes()).and_then(|()| std::fs::rename(&temporary, path));
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
            return Err("Could not save desktop settings".into());
        }
        *current = Some(directory.to_path_buf());
        Ok(())
    }

    fn clear(&self, path: &Path) -> Result<(), String> {
        let mut current = self
            .0
            .lock()
            .map_err(|_| "Could not update desktop settings")?;
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("Could not save desktop settings".into()),
        }
        *current = None;
        Ok(())
    }
}

fn read_preference(path: &Path) -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice::<String>(&bytes)?
            .parse()
            .ok()
            .filter(|path: &PathBuf| !path.as_os_str().is_empty())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Mirrors the webviews' own collision naming: an existing file gets a
/// " (1)", " (2)", … suffix instead of being overwritten.
fn unique_destination(directory: &Path, filename: &Path) -> PathBuf {
    let mut candidate = directory.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let name = filename.to_string_lossy();
    let (base, extension) = match name.split_once('.') {
        Some((base, extension)) if !base.is_empty() => (base.to_string(), format!(".{extension}")),
        _ => (name.into_owned(), String::new()),
    };
    let mut counter = 1;
    loop {
        candidate = directory.join(format!("{base} ({counter}){extension}"));
        if !candidate.exists() {
            return candidate;
        }
        counter += 1;
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadDirSettings {
    /// The custom download folder, when one is configured.
    pub directory: Option<String>,
    /// The system download folder Cinny uses when nothing is configured.
    pub default: Option<String>,
}

fn settings_for(app: &AppHandle, state: &DownloadDirectory) -> DownloadDirSettings {
    DownloadDirSettings {
        directory: state.configured().map(|path| path.to_string_lossy().into_owned()),
        default: app
            .path()
            .download_dir()
            .ok()
            .map(|path| path.to_string_lossy().into_owned()),
    }
}

/// Fails when the folder exists but cannot accept new files, so an unusable
/// pick surfaces immediately instead of every later download failing silently.
fn probe_writable(directory: &Path) -> Result<(), String> {
    let probe = directory.join(format!(".cinny-download-probe-{}", std::process::id()));
    match std::fs::write(&probe, []) {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(_) => Err("Could not write to the download folder".into()),
    }
}

fn apply(
    preference: &Path,
    directory: Option<PathBuf>,
    state: &DownloadDirectory,
) -> Result<(), String> {
    match directory {
        Some(directory) => {
            if !directory.is_absolute() {
                return Err("The download folder must be an absolute path".into());
            }
            std::fs::create_dir_all(&directory)
                .map_err(|_| "Could not create the download folder")?;
            probe_writable(&directory)?;
            state.save(preference, &directory)
        }
        None => state.clear(preference),
    }
}

fn preference_path(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_config_dir()
        .map(|directory| directory.join(PREFERENCE_FILE))
        .map_err(|_| "Could not locate desktop settings".into())
}

#[tauri::command]
pub fn get_download_dir(
    app: AppHandle,
    state: tauri::State<'_, DownloadDirectory>,
) -> DownloadDirSettings {
    settings_for(&app, &state)
}

/// Sets the download folder; `null` restores the system default. Returns the
/// updated settings so callers can refresh without reading again.
#[tauri::command]
pub fn set_download_dir(
    app: AppHandle,
    path: Option<String>,
    state: tauri::State<'_, DownloadDirectory>,
) -> Result<DownloadDirSettings, String> {
    apply(
        &preference_path(&app)?,
        path.map(PathBuf::from),
        &state,
    )?;
    Ok(settings_for(&app, &state))
}

/// Opens a native folder picker and saves the selection. Cancelling leaves
/// the current preference untouched. Async so the blocking picker runs off
/// the event loop.
#[tauri::command]
pub async fn choose_download_dir(
    app: AppHandle,
    state: tauri::State<'_, DownloadDirectory>,
) -> Result<DownloadDirSettings, String> {
    use tauri_plugin_dialog::DialogExt;

    let mut picker = app.dialog().file().set_title("Choose download folder");
    if let Some(directory) = state.configured().filter(|path| path.is_dir()) {
        picker = picker.set_directory(directory);
    }
    let selected = picker
        .blocking_pick_folder()
        .and_then(|folder| folder.into_path().ok());
    if let Some(folder) = selected {
        apply(&preference_path(&app)?, Some(folder), &state)?;
    }
    Ok(settings_for(&app, &state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::Path,
        time::{SystemTime, UNIX_EPOCH},
    };

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target/download-dir-tests")
                .join(
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                        .to_string(),
                );
            std::fs::create_dir_all(&directory).unwrap();
            Self(directory)
        }

        fn path(&self) -> PathBuf {
            self.0.join("download-directory.json")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/download-dir-tests");
            if let (Ok(root), Ok(directory)) = (root.canonicalize(), self.0.canonicalize()) {
                if directory.starts_with(&root) && directory != root {
                    let _ = std::fs::remove_dir_all(directory);
                }
            }
        }
    }

    #[test]
    fn missing_preference_defaults_to_the_system_folder() {
        let fixture = Fixture::new();
        assert!(DownloadDirectory::default().configured().is_none());
        assert!(read_preference(&fixture.path()).unwrap().is_none());
    }

    #[test]
    fn preference_survives_restart_and_can_be_cleared() {
        let fixture = Fixture::new();
        let state = DownloadDirectory::default();
        let directory = fixture.0.join("downloads");
        state.save(&fixture.path(), &directory).unwrap();
        assert_eq!(state.configured(), Some(directory.clone()));
        let restored = DownloadDirectory(Mutex::new(read_preference(&fixture.path()).unwrap()));
        assert_eq!(restored.configured(), Some(directory));
        restored.clear(&fixture.path()).unwrap();
        assert!(restored.configured().is_none());
        assert!(read_preference(&fixture.path()).unwrap().is_none());
    }

    #[test]
    fn failed_save_preserves_the_previous_preference() {
        let fixture = Fixture::new();
        let path = fixture.path();
        let state = DownloadDirectory::default();
        state.save(&path, &fixture.0.join("first")).unwrap();
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(state.save(&path, &fixture.0.join("second")).is_err());
        assert_eq!(state.configured(), Some(fixture.0.join("first")));
        assert_eq!(
            read_preference(&path).unwrap(),
            Some(fixture.0.join("first"))
        );
    }

    #[test]
    fn destination_moves_the_file_name_into_the_configured_folder() {
        let fixture = Fixture::new();
        let directory = fixture.0.join("downloads");
        std::fs::create_dir_all(&directory).unwrap();
        let state = DownloadDirectory(Mutex::new(Some(directory.clone())));
        let default = fixture.0.join("Downloads").join("report.pdf");

        assert_eq!(
            state.destination_for(&default),
            Some(directory.join("report.pdf"))
        );
    }

    #[test]
    fn destination_recreates_a_removed_folder_and_falls_back_when_unusable() {
        let fixture = Fixture::new();
        let directory = fixture.0.join("downloads");
        let state = DownloadDirectory(Mutex::new(Some(directory.clone())));
        let default = fixture.0.join("Downloads").join("report.pdf");

        // Removed between sessions: recreated on demand.
        assert_eq!(
            state.destination_for(&default),
            Some(directory.join("report.pdf"))
        );
        assert!(directory.is_dir());

        // A file where the folder should be cannot be recreated.
        std::fs::remove_dir_all(&directory).unwrap();
        std::fs::write(&directory, b"not a folder").unwrap();
        assert_eq!(state.destination_for(&default), None);
    }

    #[test]
    fn destination_stays_put_without_a_configuration() {
        let fixture = Fixture::new();
        let default = fixture.0.join("Downloads").join("report.pdf");
        assert_eq!(DownloadDirectory::default().destination_for(&default), None);
    }

    #[test]
    fn duplicate_names_get_numbered_suffixes() {
        let fixture = Fixture::new();
        let directory = fixture.0.join("downloads");
        std::fs::create_dir_all(&directory).unwrap();
        let state = DownloadDirectory(Mutex::new(Some(directory.clone())));
        let default = fixture.0.join("Downloads").join("report.pdf");

        std::fs::write(directory.join("report.pdf"), b"x").unwrap();
        assert_eq!(
            state.destination_for(&default),
            Some(directory.join("report (1).pdf"))
        );

        std::fs::write(directory.join("report (1).pdf"), b"x").unwrap();
        assert_eq!(
            state.destination_for(&default),
            Some(directory.join("report (2).pdf"))
        );
    }

    #[test]
    fn apply_saves_a_writable_folder_and_rejects_an_unwritable_one() {
        let fixture = Fixture::new();
        let state = DownloadDirectory::default();
        let directory = fixture.0.join("downloads");

        // A writable folder is created, saved, and the probe leaves nothing
        // behind.
        apply(&fixture.path(), Some(directory.clone()), &state).unwrap();
        assert_eq!(state.configured(), Some(directory.clone()));
        assert!(read_preference(&fixture.path()).unwrap().is_some());
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);

        // A directory sitting where the probe file must go makes writes fail;
        // the previous preference survives the rejected change.
        std::fs::create_dir(directory.join(format!(
            ".cinny-download-probe-{}",
            std::process::id()
        )))
        .unwrap();
        assert!(apply(&fixture.path(), Some(directory.clone()), &state).is_err());
        assert_eq!(state.configured(), Some(directory));
    }

    #[test]
    fn relative_and_unusable_paths_are_rejected() {
        let fixture = Fixture::new();
        let state = DownloadDirectory::default();

        assert!(apply(&fixture.path(), Some(PathBuf::from("relative/folder")), &state).is_err());
        assert!(state.configured().is_none());

        // A file where the folder should be cannot be created.
        let as_file = fixture.0.join("not-a-folder");
        std::fs::write(&as_file, b"x").unwrap();
        assert!(apply(&fixture.path(), Some(as_file), &state).is_err());
        assert!(state.configured().is_none());
    }
}
