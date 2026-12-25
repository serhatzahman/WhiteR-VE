//! Finds backups by what people know about them.

use serde::Deserialize;
use uuid::Uuid;

use crate::{ClientError, WhiteRClient};

/// The backups of a workload in a repository.
#[derive(Debug, Clone, Deserialize)]
pub struct StoredBackups {
    pub workload_id: Uuid,
    pub name: String,
    pub vmid: u32,
    pub project_id: String,
    pub stored_bytes: u64,
    /// Oldest first.
    pub points: Vec<BackupPoint>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BackupPoint {
    pub id: Uuid,
    pub taken_utc: String,
    pub disk_bytes: u64,
    /// Cannot be deleted earlier.
    pub protected_until_utc: Option<String>,
}

/// One backup.
#[derive(Debug, Clone)]
pub struct BackupRef {
    pub repository: String,
    pub workload: Uuid,
    pub point: Uuid,
}

impl BackupRef {
    /// Path of a request about it, after which `rest` follows.
    pub fn path(&self, rest: &str) -> Vec<String> {
        let ids = [self.workload, self.point].map(|id| id.to_string());
        let start = ["backup", "repositories", &self.repository, "backups"].map(str::to_owned);
        let rest = (!rest.is_empty()).then(|| rest.to_owned());
        start.into_iter().chain(ids).chain(rest).collect()
    }
}

fn unclear(message: String) -> ClientError {
    ClientError::Profile(message)
}

impl WhiteRClient {
    pub async fn list_backups(&self, repository: &str) -> Result<Vec<StoredBackups>, ClientError> {
        self.get(&["backup", "repositories", repository, "backups"])
            .await
    }

    /// `workload` is a number, a name, or an id. `point` is the beginning of an id, or `None` for
    /// the newest backup.
    pub async fn find_backup(
        &self,
        repository: &str,
        workload: &str,
        point: Option<&str>,
    ) -> Result<BackupRef, ClientError> {
        let stored = self.list_backups(repository).await?;
        pick(repository, &stored, workload, point)
    }
}

fn pick(
    repository: &str,
    stored: &[StoredBackups],
    workload: &str,
    point: Option<&str>,
) -> Result<BackupRef, ClientError> {
    let is_meant = |stored: &&StoredBackups| {
        stored.workload_id.to_string() == workload
            || stored.vmid.to_string() == workload
            || stored.name == workload
    };
    let meant: Vec<&StoredBackups> = stored.iter().filter(is_meant).collect();
    let stored = match meant.as_slice() {
        [stored] => stored,
        [] => {
            return Err(unclear(format!(
                "there is no backup of '{workload}' in '{repository}'"
            )));
        }
        // A number can have belonged to several workloads.
        several => {
            let ids = several
                .iter()
                .map(|stored| format!("{} ({}, {})", stored.workload_id, stored.vmid, stored.name));
            return Err(unclear(format!(
                "'{workload}' can be one of several workloads, use an id: {}",
                ids.collect::<Vec<_>>().join(", ")
            )));
        }
    };
    let found = match point {
        None => stored.points.last(),
        Some(start) => {
            let is_meant = |point: &&BackupPoint| point.id.to_string().starts_with(start);
            let mut meant = stored.points.iter().filter(is_meant);
            match (meant.next(), meant.next()) {
                (Some(_), Some(_)) => {
                    let message = format!("several backups begin with '{start}'");
                    return Err(unclear(message));
                }
                (found, _) => found,
            }
        }
    };
    let found = found.ok_or_else(|| unclear(format!("there is no such backup of '{workload}'")))?;
    Ok(BackupRef {
        repository: repository.to_owned(),
        workload: stored.workload_id,
        point: found.id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backups_are_found_by_what_people_know() -> Result<(), ClientError> {
        let point = |id: u128| BackupPoint {
            id: Uuid::from_u128(id << 96),
            taken_utc: String::new(),
            disk_bytes: 0,
            protected_until_utc: None,
        };
        let backups = |id, name: &str| StoredBackups {
            workload_id: Uuid::from_u128(id),
            name: name.to_owned(),
            vmid: 100,
            project_id: "web".to_owned(),
            stored_bytes: 0,
            points: vec![point(0x1234_0000), point(0x1235_0000)],
        };
        let one = [backups(1, "shop")];
        let newest = pick("vault", &one, "100", None)?;
        assert_eq!(newest.point, point(0x1235_0000).id);
        let older = pick("vault", &one, "shop", Some("1234"))?;
        assert_eq!(older.point, point(0x1234_0000).id);
        assert!(pick("vault", &one, "shop", Some("123")).is_err());
        assert!(pick("vault", &one, "shop", Some("9")).is_err());
        assert!(pick("vault", &one, "blog", None).is_err());

        let two = [backups(1, "shop"), backups(2, "blog")];
        assert!(pick("vault", &two, "100", None).is_err());
        assert_eq!(
            pick("vault", &two, "blog", None)?.workload,
            Uuid::from_u128(2)
        );
        let id = Uuid::from_u128(1).to_string();
        assert_eq!(pick("vault", &two, &id, None)?.workload, Uuid::from_u128(1));
        Ok(())
    }
}
