//! New versions of the server.

use std::sync::{Arc, Mutex, PoisonError};

use axum::http::{Method, StatusCode, Uri};
use axum::routing::get;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::Value;
use sha2::{Digest, Sha256};
use whiter_api::update::Updates;

use crate::containers::Lab;
use crate::support::{TestError, TestResult, json_obj, run_async, text};

const PACKAGE: &str = "whiter-ve_99.1.0_amd64.deb";

type Files = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// Serves files that can change.
async fn serve(files: Files) -> Result<String, TestError> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("http://{}", listener.local_addr()?);
    let answer = move |uri: Uri| {
        let files = files.lock().unwrap_or_else(PoisonError::into_inner);
        let file = files
            .iter()
            .find(|(name, _)| uri.path() == format!("/{name}"));
        let content = file.map(|(_, content)| content.clone());
        std::future::ready(content.ok_or(StatusCode::NOT_FOUND))
    };
    let router = axum::Router::new().fallback(get(answer));
    tokio::spawn(async move { axum::serve(listener, router).await });
    Ok(address)
}

fn put(files: &Files, name: &str, content: &[u8]) {
    let mut files = files.lock().unwrap_or_else(PoisonError::into_inner);
    files.retain(|(known, _)| known != name);
    files.push((name.to_owned(), content.to_vec()));
}

fn checksum(content: &[u8], name: &str) -> String {
    let digest = Sha256::digest(content);
    let sum: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("{sum}  {name}\n")
}

#[test]
fn hosts_install_only_what_the_project_has_signed() -> TestResult {
    run_async(async {
        let mut lab = Lab::new(false).await?;
        let files = Files::default();
        let address = serve(files.clone()).await?;
        let assets = ["", ".sha256", ".sha256.sig"].map(|end| {
            json_obj([
                ("name", Value::from(format!("{PACKAGE}{end}"))),
                (
                    "browser_download_url",
                    Value::from(format!("{address}/{PACKAGE}{end}")),
                ),
            ])
        });
        let release = json_obj([
            ("tag_name", Value::from("v99.1.0")),
            ("html_url", Value::from("https://example.com/news")),
            ("assets", Value::from(assets.to_vec())),
        ]);
        let releases = Value::from(vec![release]).to_string();
        put(&files, "releases", releases.as_bytes());

        let (status, _) = lab
            .call(Method::POST, "/host/update", r#"{"version": "99.1.0"}"#)
            .await?;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        let key = SigningKey::from_bytes(&[7; 32]);
        let dir = tempfile::tempdir()?;
        let source = format!("{address}/releases");
        let public = key.verifying_key().to_bytes();
        assert!(Updates::new("http://example.com", &public, dir.path().into()).is_err());
        let updates = Updates::new(&source, &public, dir.path().join("updates"))?;
        let mut state = lab.app.state.clone();
        state.updates = Some(Arc::new(updates));
        lab.app = crate::support::TestApp::with_state(state).await?;

        let (_, view) = lab.call(Method::GET, "/host/update", "").await?;
        assert_eq!(view.get("latest"), None, "{view}");
        let (_, view) = lab
            .call(Method::GET, "/host/update?refresh=true", "")
            .await?;
        assert_eq!(text(&view, "latest"), "99.1.0", "{view}");
        assert_eq!(view.get("can_install"), Some(&Value::from(true)));

        let operator = lab.app.user("operator", "operator", "prod-core").await?;
        let install = r#"{"version": "99.1.0"}"#;
        let (status, _) = lab
            .call_as(&operator, Method::POST, "/host/update", install)
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for (version, expected) in [
            ("99.0.0", StatusCode::CONFLICT),
            ("../x", StatusCode::BAD_REQUEST),
        ] {
            let body = install.replace("99.1.0", version);
            let (status, _) = lab.call(Method::POST, "/host/update", &body).await?;
            assert_eq!(status, expected);
        }

        let good = checksum(b"new program", PACKAGE);
        let old = checksum(b"new program", "whiter-ve_0.1.0_amd64.deb");
        let stranger = SigningKey::from_bytes(&[8; 32]);
        let cases: [(&[u8], &str, &SigningKey, &str); 4] = [
            (b"new program", &good, &stranger, "not signed"),
            (b"new program", &old, &key, "another file"),
            (b"bad program", &good, &key, "another checksum"),
            (b"new program", &good, &key, ""),
        ];
        for (package, sum, signer, problem) in cases {
            put(&files, PACKAGE, package);
            put(&files, &format!("{PACKAGE}.sha256"), sum.as_bytes());
            let signature = signer.sign(sum.as_bytes()).to_bytes();
            put(&files, &format!("{PACKAGE}.sha256.sig"), &signature);
            let (status, task) = lab.call(Method::POST, "/host/update", install).await?;
            assert_eq!(status, StatusCode::ACCEPTED, "{task}");
            let (state, result) = lab.finish(&task).await?;
            let actions = lab.machine.take_actions();
            if problem.is_empty() {
                assert_eq!(state, "completed", "{result}");
                assert_eq!(actions, ["install new program"]);
            } else {
                assert_eq!(state, "failed");
                assert!(result.to_string().contains(problem), "{result}");
                assert!(actions.is_empty(), "{actions:?}");
            }
        }
        Ok(())
    })
}

#[test]
fn all_hosts_are_updated_one_after_the_other() -> TestResult {
    const ROLLING: &str = "/cluster/update";
    run_async(async {
        let mut lab = Lab::new(false).await?;
        let files = Files::default();
        let address = serve(files.clone()).await?;
        let assets = ["", ".sha256", ".sha256.sig"].map(|end| {
            json_obj([
                ("name", Value::from(format!("{PACKAGE}{end}"))),
                (
                    "browser_download_url",
                    Value::from(format!("{address}/{PACKAGE}{end}")),
                ),
            ])
        });
        let release = json_obj([
            ("tag_name", Value::from("v99.1.0")),
            ("html_url", Value::from("https://example.com/news")),
            ("assets", Value::from(assets.to_vec())),
        ]);
        put(
            &files,
            "releases",
            Value::from(vec![release]).to_string().as_bytes(),
        );
        let key = SigningKey::from_bytes(&[7; 32]);
        let sum = checksum(b"new program", PACKAGE);
        put(&files, PACKAGE, b"new program");
        put(&files, &format!("{PACKAGE}.sha256"), sum.as_bytes());
        let signature = key.sign(sum.as_bytes()).to_bytes();
        put(&files, &format!("{PACKAGE}.sha256.sig"), &signature);

        let start = r#"{"version": "99.1.0"}"#;
        let (status, _) = lab.call(Method::POST, ROLLING, start).await?;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        let dir = tempfile::tempdir()?;
        let source = format!("{address}/releases");
        let public = key.verifying_key().to_bytes();
        let updates = Updates::new(&source, &public, dir.path().join("updates"))?;
        let mut state = lab.app.state.clone();
        state.updates = Some(Arc::new(updates));
        lab.app = crate::support::TestApp::with_state(state).await?;

        let operator = lab.app.user("operator", "operator", "prod-core").await?;
        let (status, _) = lab.call_as(&operator, Method::POST, ROLLING, start).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for (version, expected) in [
            ("99.0.0", StatusCode::CONFLICT),
            ("../x", StatusCode::BAD_REQUEST),
        ] {
            let body = start.replace("99.1.0", version);
            let (status, _) = lab.call(Method::POST, ROLLING, &body).await?;
            assert_eq!(status, expected, "{version}");
        }
        let (_, view) = lab.call(Method::GET, ROLLING, "").await?;
        assert_eq!(view.get("plan"), None, "{view}");
        let known = text(&view["nodes"][0], "version");
        assert_eq!(known, env!("CARGO_PKG_VERSION"), "{view}");

        let (status, view) = lab.call(Method::POST, ROLLING, start).await?;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(text(&view["plan"], "version"), "99.1.0");
        // The host is asked to install, and then has to report the new version.
        let mut step = Value::Null;
        let mut actions = Vec::new();
        for _ in 0..200 {
            lab.app.state.lead().await;
            let (_, view) = lab.call(Method::GET, ROLLING, "").await?;
            step = view["plan"]["steps"][0].clone();
            actions.extend(lab.machine.take_actions());
            if text(&step, "state") == "installing" && !actions.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(text(&step, "state"), "installing", "{step}");
        assert_eq!(actions, ["install new program"]);
        // It is not asked a second time while it works on that.
        lab.app.state.lead().await;
        assert!(lab.machine.take_actions().is_empty());
        let (status, _) = lab.call(Method::POST, ROLLING, start).await?;
        assert_eq!(status, StatusCode::CONFLICT);

        let (status, _) = lab.call(Method::DELETE, ROLLING, "").await?;
        assert_eq!(status, StatusCode::OK);
        let (_, view) = lab.call(Method::GET, ROLLING, "").await?;
        assert_eq!(view.get("plan"), None, "{view}");
        let trail = lab.app.audit_trail().await?;
        for action in ["cluster.update", "cluster.update_stop", "host.update"] {
            assert!(
                crate::support::has_event(&trail, action, "succeeded"),
                "{action}"
            );
        }
        Ok(())
    })
}
