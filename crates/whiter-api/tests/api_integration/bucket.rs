//! Backups in object storage: a small server that behaves like it, on this host.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::Value;

use crate::support::{TestResult, host, json_obj, run_async, test_config, text};

const REPOSITORIES: &str = "/api/v1/backup/repositories";
const SECRET: &str = "a-secret-key";

/// Accepts every signature of the right key, but only that one.
#[derive(Clone, Default)]
struct Bucket(Arc<Mutex<BTreeMap<String, Bytes>>>);

impl Bucket {
    fn objects(&self) -> MutexGuard<'_, BTreeMap<String, Bytes>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn refuse(status: StatusCode, code: &str) -> Response {
    let body = format!("<Error><Code>{code}</Code><Message>{code}</Message></Error>");
    (status, body).into_response()
}

fn is_known(headers: &HeaderMap) -> bool {
    let header = headers.get("authorization");
    let header = header.and_then(|header| header.to_str().ok());
    header.is_some_and(|header| header.contains("Credential=test-key/"))
}

async fn list(
    State(bucket): State<Bucket>,
    Path(name): Path<String>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if name != "backups" {
        return refuse(StatusCode::NOT_FOUND, "NoSuchBucket");
    }
    if !is_known(&headers) {
        return refuse(StatusCode::FORBIDDEN, "InvalidAccessKeyId");
    }
    let prefix = query.get("prefix").cloned().unwrap_or_default();
    let after = query.get("continuation-token").cloned();
    let mut xml = String::from("<ListBucketResult>");
    let mut folders = Vec::new();
    let mut count = 0;
    for (key, content) in bucket.objects().iter() {
        let Some(rest) = key.strip_prefix(&prefix) else {
            continue;
        };
        if after.as_ref().is_some_and(|after| key <= after) {
            continue;
        }
        if query.contains_key("delimiter")
            && let Some((folder, _)) = rest.split_once('/')
        {
            folders.push(format!("{prefix}{folder}/"));
            continue;
        }
        let _ = write!(
            xml,
            "<Contents><Key>{key}</Key><Size>{}</Size>\
             <LastModified>2027-01-01T00:00:00.000Z</LastModified></Contents>",
            content.len()
        );
        count += 1;
        // Pages are small, so that there are several.
        if count == 2 {
            let _ = write!(
                xml,
                "<IsTruncated>true</IsTruncated>\
                 <NextContinuationToken>{key}</NextContinuationToken>"
            );
            break;
        }
    }
    folders.dedup();
    for folder in folders {
        let _ = write!(
            xml,
            "<CommonPrefixes><Prefix>{folder}</Prefix></CommonPrefixes>"
        );
    }
    xml.push_str("</ListBucketResult>");
    xml.into_response()
}

async fn object(
    State(bucket): State<Bucket>,
    method: Method,
    Path((_, key)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !is_known(&headers) {
        return refuse(StatusCode::FORBIDDEN, "InvalidAccessKeyId");
    }
    let mut objects = bucket.objects();
    if method == Method::PUT {
        objects.insert(key, body);
        return StatusCode::OK.into_response();
    }
    if method == Method::DELETE {
        objects.remove(&key);
        return StatusCode::NO_CONTENT.into_response();
    }
    match objects.get(&key) {
        None => refuse(StatusCode::NOT_FOUND, "NoSuchKey"),
        // The whole object is a valid answer to a question for a part of it.
        Some(content) => content.clone().into_response(),
    }
}

#[test]
fn backups_go_into_a_bucket() -> TestResult {
    run_async(async {
        let bucket = Bucket::default();
        let router = Router::new()
            .route("/{bucket}", get(list))
            .route("/{bucket}/{*key}", get(object).put(object).delete(object))
            .layer(DefaultBodyLimit::disable())
            .with_state(bucket.clone());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, router).await });

        let home = host(&test_config(true), None).await?;
        let place = |name: &str, key: Option<&str>| {
            let remote = json_obj([
                ("kind", Value::from("s3")),
                ("endpoint", Value::from(endpoint.as_str())),
                ("bucket", Value::from(name)),
                ("prefix", Value::from("home")),
            ]);
            let login = key.map(|key| {
                json_obj([
                    ("access_key", Value::from(key)),
                    ("secret_key", Value::from(SECRET)),
                ])
            });
            Some(json_obj([
                ("remote", remote),
                ("access", login.unwrap_or_default()),
                ("retention", json_obj([("last", Value::from(1u64))])),
            ]))
        };
        let uri = format!("{REPOSITORIES}/cloud");
        for (body, reason) in [
            (place("backups", None), "login"),
            (place("backups", Some("wrong")), "access key"),
            (place("other", Some("test-key")), "no bucket"),
        ] {
            let refused = home.call(Method::PUT, &uri, body).await;
            let refused = refused.err().unwrap_or_default();
            assert!(refused.contains(reason), "{refused}");
        }
        let created = home
            .call(Method::PUT, &uri, place("backups", Some("test-key")))
            .await?;
        assert!(!text(&created, "recovery_key").is_empty());
        assert_eq!(text(&created, "path"), "s3://backups/home");
        assert_eq!(created.get("available"), Some(&Value::from(true)));
        assert_eq!(created.get("node"), Some(&Value::Null));
        // The login stays as it is.
        home.call(Method::PUT, &uri, place("backups", None)).await?;
        let listed = home.call(Method::GET, REPOSITORIES, None).await?;
        assert!(!listed.to_string().contains(SECRET), "{listed}");

        let id = home.add_vm(200, "web").await?;
        home.write(id, "disk0", 0, b"system-1").await?;
        let first = home.back_up(200, "cloud").await?;
        home.write(id, "disk0", 0, b"system-2").await?;
        let second = home.back_up(200, "cloud").await?;
        assert_eq!(home.points("cloud").await?, std::slice::from_ref(&second));
        assert_ne!(first, second);
        let keys: Vec<String> = bucket.objects().keys().cloned().collect();
        assert!(keys.iter().all(|key| key.starts_with("home/")), "{keys:?}");
        assert!(!keys.iter().any(|key| key.contains("/turns/")), "{keys:?}");

        let point = format!("{uri}/backups/{id}/{second}");
        home.run(&format!("{point}/check"), json_obj([])).await?;
        let body = json_obj([
            ("vmid", Value::from(300u32)),
            ("as_copy", Value::from(true)),
        ]);
        home.run(&format!("{point}/restore"), body).await?;
        let copy = home.app.workload(300)?.id;
        assert_eq!(&home.read(copy, "disk0", 0).await?, b"system-2");

        // Somebody has emptied the bucket.
        bucket.objects().clear();
        let listed = home.call(Method::GET, REPOSITORIES, None).await?;
        let known = listed.get(0).ok_or("the repository is missing")?;
        assert_eq!(known.get("available"), Some(&Value::from(false)));
        Ok(())
    })
}
