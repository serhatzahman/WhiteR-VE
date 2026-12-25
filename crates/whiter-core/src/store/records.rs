//! Records of features that need no checks beyond those of a single record.

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::{RECORDS_TABLE, RedbStateStore, StateStore, deserialize_json, storage_err};
use crate::{CoreError, CoreResult};

/// Something stored under its own kind and key.
pub trait Record: Serialize + DeserializeOwned {
    /// Must not contain `/`.
    const KIND: &'static str;

    fn key(&self) -> String;
}

type Edit<'a> = &'a dyn Fn(Option<&str>) -> CoreResult<Option<String>>;

/// Part of [`super::StateStore`]. [`Records`] offers typed access.
pub trait RecordStore {
    fn list_record_json(&self, kind: &str) -> CoreResult<Vec<String>>;
    fn record_json(&self, kind: &str, key: &str) -> CoreResult<Option<String>>;
    /// Replaces a record with what `edit` makes of it, within one transaction. `None` stands for
    /// a record that does not exist. `edit` may run more than once.
    fn edit_record_json(&self, kind: &str, key: &str, edit: Edit<'_>)
    -> CoreResult<Option<String>>;
}

fn table_key(kind: &str, key: &str) -> String {
    format!("{kind}/{key}")
}

impl RecordStore for RedbStateStore {
    fn list_record_json(&self, kind: &str) -> CoreResult<Vec<String>> {
        let txn = self.begin_read()?;
        let table = txn
            .open_table(RECORDS_TABLE)
            .map_err(storage_err("open records table"))?;
        let prefix = table_key(kind, "");
        let mut records = Vec::new();
        let entries = table
            .range(prefix.as_str()..)
            .map_err(storage_err("iterate records"))?;
        for entry in entries {
            let (key, value) = entry.map_err(storage_err("read record"))?;
            if !key.value().starts_with(&prefix) {
                break;
            }
            let text = std::str::from_utf8(value.value()).map_err(storage_err("decode record"))?;
            records.push(text.to_owned());
        }
        Ok(records)
    }

    fn record_json(&self, kind: &str, key: &str) -> CoreResult<Option<String>> {
        let value: Option<serde_json::Value> = self.read(RECORDS_TABLE, &table_key(kind, key))?;
        Ok(value.map(|value| value.to_string()))
    }

    fn edit_record_json(
        &self,
        kind: &str,
        key: &str,
        edit: Edit<'_>,
    ) -> CoreResult<Option<String>> {
        let key = table_key(kind, key);
        self.write(|txn| {
            let stored: Option<serde_json::Value> = txn.get(RECORDS_TABLE, &key)?;
            let stored = stored.map(|value| value.to_string());
            let edited = edit(stored.as_deref())?;
            match &edited {
                Some(new) if stored.as_ref() != Some(new) => {
                    let value: serde_json::Value = deserialize_json(new.as_bytes(), "record")?;
                    txn.put(RECORDS_TABLE, &key, &value)?;
                }
                None => {
                    txn.remove::<serde_json::Value>(RECORDS_TABLE, &key)?;
                }
                Some(_) => {}
            }
            Ok(edited)
        })
    }
}

/// Typed access to the records of any [`StateStore`].
pub trait Records {
    fn records<T: Record>(&self) -> CoreResult<Vec<T>>;
    fn record<T: Record>(&self, key: &str) -> CoreResult<Option<T>>;
    fn put_record<T: Record>(&self, record: &T) -> CoreResult<()>;
    /// Stores a record whose key must not be in use.
    fn create_record<T: Record>(&self, record: &T) -> CoreResult<()>;
    /// Changes an existing record. `change` may run more than once.
    fn change_record<T: Record>(
        &self,
        key: &str,
        change: impl Fn(&mut T) -> CoreResult<()>,
    ) -> CoreResult<T>;
    /// Changes a record that starts out as `initial` if it does not exist.
    fn upsert_record<T: Record + Clone>(
        &self,
        initial: T,
        change: impl Fn(&mut T) -> CoreResult<()>,
    ) -> CoreResult<T>;
    /// Returns what was deleted.
    fn delete_record<T: Record>(&self, key: &str) -> CoreResult<Option<T>>;
}

fn encode<T: Record>(record: &T) -> CoreResult<String> {
    let value = serde_json::to_value(record)
        .map_err(|err| CoreError::Storage(format!("failed to serialize {}: {err}", T::KIND)))?;
    Ok(value.to_string())
}

fn decode<T: Record>(json: &str) -> CoreResult<T> {
    deserialize_json(json.as_bytes(), T::KIND)
}

fn missing<T: Record>(key: &str) -> CoreError {
    CoreError::NotFound(format!("{} '{key}' not found", T::KIND.replace('_', " ")))
}

impl<S: StateStore + ?Sized> Records for S {
    fn records<T: Record>(&self) -> CoreResult<Vec<T>> {
        let records = self.list_record_json(T::KIND)?;
        records.iter().map(|json| decode(json)).collect()
    }

    fn record<T: Record>(&self, key: &str) -> CoreResult<Option<T>> {
        let json = self.record_json(T::KIND, key)?;
        json.map(|json| decode(&json)).transpose()
    }

    fn put_record<T: Record>(&self, record: &T) -> CoreResult<()> {
        let json = encode(record)?;
        self.edit_record_json(T::KIND, &record.key(), &|_| Ok(Some(json.clone())))
            .map(|_| ())
    }

    fn create_record<T: Record>(&self, record: &T) -> CoreResult<()> {
        let json = encode(record)?;
        let key = record.key();
        self.edit_record_json(T::KIND, &key, &|stored| match stored {
            Some(_) => Err(CoreError::Conflict(format!(
                "{} '{key}' already exists",
                T::KIND.replace('_', " ")
            ))),
            None => Ok(Some(json.clone())),
        })
        .map(|_| ())
    }

    fn change_record<T: Record>(
        &self,
        key: &str,
        change: impl Fn(&mut T) -> CoreResult<()>,
    ) -> CoreResult<T> {
        let edited = self.edit_record_json(T::KIND, key, &|stored| {
            let mut record: T = decode(stored.ok_or_else(|| missing::<T>(key))?)?;
            change(&mut record)?;
            encode(&record).map(Some)
        })?;
        decode(&edited.ok_or_else(|| missing::<T>(key))?)
    }

    fn upsert_record<T: Record + Clone>(
        &self,
        initial: T,
        change: impl Fn(&mut T) -> CoreResult<()>,
    ) -> CoreResult<T> {
        let key = initial.key();
        let edited = self.edit_record_json(T::KIND, &key, &|stored| {
            let mut record = match stored {
                Some(json) => decode(json)?,
                None => initial.clone(),
            };
            change(&mut record)?;
            encode(&record).map(Some)
        })?;
        decode(&edited.ok_or_else(|| missing::<T>(&key))?)
    }

    fn delete_record<T: Record>(&self, key: &str) -> CoreResult<Option<T>> {
        let stored = self.record(key)?;
        if stored.is_some() {
            self.edit_record_json(T::KIND, key, &|_| Ok(None))?;
        }
        Ok(stored)
    }
}
