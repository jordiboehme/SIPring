//! The config file. Several nodes can share it, also with version 0.3.11.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value, json};
use tracing::{error, info};
use uuid::Uuid;

use crate::check;
use crate::models::{RingConfig, Time, auto_slug};

#[derive(Debug)]
pub enum StorageError {
    NotFound,
    /// The change is not possible, the text says why.
    Refused(String),
    Io(io::Error),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("Configuration not found"),
            Self::Refused(reason) => f.write_str(reason),
            Self::Io(e) => write!(f, "Data file error: {e}"),
        }
    }
}

impl std::error::Error for StorageError {}

impl From<io::Error> for StorageError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Lock a data file for a whole read-change-write cycle, until the result is dropped.
///
/// The lock is on a separate file, because saving replaces the data file and
/// a lock on the old file would not stop the next writer.
pub fn exclusive_lock(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let lock = OpenOptions::new()
        .create(true)
        .append(true)
        .open(with_suffix(path, ".lock"))?;
    lock.lock()?;
    Ok(lock)
}

/// Save a data file in one step. Call with the lock held.
pub fn replace_file(path: &Path, content: &str) -> io::Result<()> {
    let tmp = with_suffix(path, ".tmp");
    let save = || {
        let mut file = File::create(&tmp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        if let Ok(old) = fs::metadata(path) {
            file.set_permissions(old.permissions())?;
        }
        fs::rename(&tmp, path)
    };
    save().inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Changes with every save, also when another node saved the file.
type FileVersion = Option<(u64, i64, i64, u64)>;
type Configs = Arc<Vec<RingConfig>>;

pub struct ConfigStorage {
    path: PathBuf,
    /// The configurations stay in memory until the file changes.
    cache: Mutex<Option<(FileVersion, Configs)>>,
}

impl ConfigStorage {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            cache: Mutex::new(None),
        }
    }

    fn version(&self) -> FileVersion {
        let meta = fs::metadata(&self.path).ok()?;
        Some((meta.ino(), meta.mtime(), meta.mtime_nsec(), meta.size()))
    }

    /// Read the file. A missing or empty file has no configurations.
    fn load(&self) -> Result<Map<String, Value>, StorageError> {
        let content = match fs::read_to_string(&self.path) {
            Ok(content) => content,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        if content.trim().is_empty() {
            return Ok(Map::new());
        }
        let damaged = |e: &dyn fmt::Display| {
            StorageError::Refused(format!(
                "Config file is damaged, not saving to keep its content: {e}"
            ))
        };
        match serde_json::from_str(&content) {
            Ok(Value::Object(data)) if data.get("configs").is_none_or(Value::is_array) => Ok(data),
            Ok(_) => Err(damaged(&"no list of configurations")),
            Err(e) => Err(damaged(&e)),
        }
    }

    pub fn list(&self) -> Configs {
        // The version from before the read: a later change is seen next time
        let version = self.version();
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((cached, configs)) = &*cache
            && *cached == version
        {
            return configs.clone();
        }
        let data = self.load().unwrap_or_else(|e| {
            error!(
                "Can't read {}, showing no configurations: {e}",
                self.path.display()
            );
            Map::new()
        });
        let entries = data
            .get("configs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        let configs = entries.filter_map(|entry| {
            let config = entry
                .as_object()
                .ok_or("not an object".into())
                .and_then(RingConfig::from_entry);
            config
                .inspect_err(|e| error!("Skipping an invalid configuration: {e}: {entry}"))
                .ok()
        });
        let configs = Arc::new(configs.collect::<Vec<_>>());
        *cache = Some((version, configs.clone()));
        configs
    }

    /// Find a configuration by id or slug.
    pub fn get(&self, id_or_slug: &str) -> Option<RingConfig> {
        let configs = self.list();
        let id = Uuid::parse_str(id_or_slug).ok();
        let by_id = configs.iter().find(|c| Some(c.id) == id);
        by_id
            .or_else(|| {
                configs
                    .iter()
                    .find(|c| c.slug.as_deref() == Some(id_or_slug))
            })
            .cloned()
    }

    /// Run a change on the stored entries and save them.
    fn change<T>(
        &self,
        change: impl FnOnce(&mut Vec<Value>) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let _lock = exclusive_lock(&self.path)?;
        let mut data = self.load()?;
        let entries = data.entry("configs").or_insert_with(|| json!([]));
        let result = change(entries.as_array_mut().expect("load checks the list"))?;
        let content = serde_json::to_string_pretty(&data).expect("a JSON value can be written");
        replace_file(&self.path, &content)?;
        *self.cache.lock().unwrap_or_else(PoisonError::into_inner) = None;
        Ok(result)
    }

    /// Create a configuration from checked fields.
    pub fn create(&self, mut fields: Map<String, Value>) -> Result<RingConfig, StorageError> {
        let name = fields["name"].as_str().unwrap_or_default();
        if fields["slug"].as_str().unwrap_or_default().is_empty() {
            fields["slug"] = json!(auto_slug(name));
        }
        fields.insert("id".into(), json!(Uuid::new_v4()));
        fields.insert("created_at".into(), json!(Time::now()));
        let config = RingConfig::from_entry(&fields).map_err(StorageError::Refused)?;
        self.change(|entries| {
            check_slug(entries, &config, None)?;
            entries.push(json!(config));
            Ok(())
        })?;
        info!("Created config: {} ({})", config.id, config.name);
        Ok(config)
    }

    /// Change some fields of a configuration.
    pub fn update(
        &self,
        id_or_slug: &str,
        fields: Map<String, Value>,
    ) -> Result<RingConfig, StorageError> {
        let config = self.change(|entries| {
            let index = find(entries, id_or_slug).ok_or(StorageError::NotFound)?;
            let mut entry = entries[index].as_object().cloned().unwrap_or_default();
            entry.extend(fields);
            // Check the complete result before saving
            let config = match check::config_fields(&entry, false) {
                Ok(_) => RingConfig::from_entry(&entry).map_err(StorageError::Refused)?,
                Err(errors) => return Err(StorageError::Refused(check::message(&errors))),
            };
            check_slug(entries, &config, Some(index))?;
            // Fields of a newer version stay in the file
            if let Value::Object(checked) = json!(config) {
                entry.extend(checked);
            }
            entries[index] = Value::Object(entry);
            Ok(config)
        })?;
        info!("Updated config: {}", config.id);
        Ok(config)
    }

    pub fn delete(&self, id_or_slug: &str) -> Result<(), StorageError> {
        self.change(|entries| {
            let index = find(entries, id_or_slug).ok_or(StorageError::NotFound)?;
            entries.remove(index);
            Ok(())
        })?;
        info!("Deleted config: {id_or_slug}");
        Ok(())
    }

    /// Store the result of the last ring.
    pub fn update_status(&self, id: Uuid, status: &str) -> Result<(), StorageError> {
        self.change(|entries| {
            let index = find(entries, &id.to_string()).ok_or(StorageError::NotFound)?;
            entries[index]["last_ring_at"] = json!(Time::now());
            entries[index]["last_ring_status"] = json!(status);
            Ok(())
        })
    }
}

fn find(entries: &[Value], id_or_slug: &str) -> Option<usize> {
    let id = Uuid::parse_str(id_or_slug).ok();
    let entry_id = |e: &Value| Uuid::parse_str(e.get("id")?.as_str()?).ok();
    let by_id = entries
        .iter()
        .position(|e| id.is_some() && entry_id(e) == id);
    by_id.or_else(|| {
        entries
            .iter()
            .position(|e| e.get("slug").and_then(Value::as_str) == Some(id_or_slug))
    })
}

fn check_slug(
    entries: &[Value],
    config: &RingConfig,
    own: Option<usize>,
) -> Result<(), StorageError> {
    let Some(slug) = config.slug.as_deref().filter(|slug| !slug.is_empty()) else {
        return Ok(());
    };
    let taken = entries.iter().enumerate().any(|(index, entry)| {
        Some(index) != own && entry.get("slug").and_then(Value::as_str) == Some(slug)
    });
    if taken {
        return Err(StorageError::Refused(format!(
            "Slug already exists: {slug}"
        )));
    }
    Ok(())
}
