//! What hosts and workloads used in the past.

use std::collections::BTreeMap;

use whiter_core::{HistoryPoint, HistoryRange, HistoryView};

use crate::{ApiRequest, ClientError, WhiteRClient};

impl WhiteRClient {
    pub async fn workload_history(
        &self,
        vmid: u32,
        range: HistoryRange,
    ) -> Result<HistoryView, ClientError> {
        let path = ["workloads", &vmid.to_string(), "history"];
        let request = ApiRequest::get(&path).query("range", range.as_str());
        self.read(&request).await
    }

    /// That of `node`, or of the host that is connected.
    pub async fn host_history(
        &self,
        node: Option<&str>,
        range: HistoryRange,
    ) -> Result<HistoryView, ClientError> {
        let request = ApiRequest::get(&["host", "history"]).query("range", range.as_str());
        self.read(&request.on(node)).await
    }

    /// How full a storage pool of `node`, or of the host that is connected, was.
    pub async fn pool_history(
        &self,
        node: Option<&str>,
        pool: &str,
        range: HistoryRange,
    ) -> Result<HistoryView, ClientError> {
        let path = ["storage", "pools", pool, "history"];
        let request = ApiRequest::get(&path).query("range", range.as_str());
        self.read(&request.on(node)).await
    }

    /// That of several hosts together. Leaves out those that do not answer, unless none does.
    pub async fn cluster_history(
        &self,
        nodes: &[String],
        range: HistoryRange,
    ) -> Result<HistoryView, ClientError> {
        if nodes.len() < 2 {
            return self.host_history(None, range).await;
        }
        let questions = nodes
            .iter()
            .map(|node| self.host_history(Some(node), range));
        let answers = futures_util::future::join_all(questions).await;
        let mut views = Vec::new();
        let mut problem = None;
        for answer in answers {
            match answer {
                Ok(view) => views.push(view),
                // Someone has to log in again.
                Err(err) if err.is_logged_out() => return Err(err),
                Err(err) => problem = Some(err),
            }
        }
        combine(views).ok_or_else(|| {
            problem.unwrap_or_else(|| ClientError::UnexpectedAnswer("no history".to_owned()))
        })
    }
}

/// The average load of the hosts, and the sum of everything else.
fn combine(views: Vec<HistoryView>) -> Option<HistoryView> {
    let mut all: BTreeMap<u64, Vec<HistoryPoint>> = BTreeMap::new();
    for point in views.iter().flat_map(|view| &view.points) {
        all.entry(point.at).or_default().push(*point);
    }
    let points = all.into_iter().map(|(at, points)| {
        let values = |field: fn(&HistoryPoint) -> Option<f32>| {
            points.iter().filter_map(field).collect::<Vec<f32>>()
        };
        let average = |field| {
            let values = values(field);
            let sum: f32 = values.iter().sum();
            (!values.is_empty()).then(|| sum / values.len() as f32)
        };
        let sum = |field| values(field).into_iter().reduce(|left, right| left + right);
        HistoryPoint {
            at,
            cpu_pct: average(|point| point.cpu_pct),
            cpu_max_pct: average(|point| point.cpu_max_pct),
            memory_mib: sum(|point| point.memory_mib),
            disk_read: sum(|point| point.disk_read),
            disk_written: sum(|point| point.disk_written),
            net_received: sum(|point| point.net_received),
            net_sent: sum(|point| point.net_sent),
            watts: sum(|point| point.watts),
            storage_gib: None,
        }
    });
    let points = points.collect();
    let last = views.into_iter().max_by_key(|view| view.until)?;
    Some(HistoryView { points, ..last })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_shown_together() {
        let view = |cpu, watts, times: &[u64]| HistoryView {
            until: 300,
            points: times
                .iter()
                .map(|at| HistoryPoint::new(*at, cpu, 100, None, watts))
                .collect(),
            ..HistoryView::default()
        };
        let all = combine(vec![
            view(10.0, Some(50.0), &[60, 120]),
            view(30.0, None, &[120, 180]),
        ]);
        let points = all.map(|all| all.points).unwrap_or_default();
        let facts: Vec<_> = points
            .iter()
            .map(|point| (point.at, point.cpu_pct, point.memory_mib, point.watts))
            .collect();
        assert_eq!(
            facts,
            [
                (60, Some(10.0), Some(100.0), Some(50.0)),
                (120, Some(20.0), Some(200.0), Some(50.0)),
                (180, Some(30.0), Some(100.0), None),
            ]
        );
        assert!(combine(Vec::new()).is_none());
    }
}
