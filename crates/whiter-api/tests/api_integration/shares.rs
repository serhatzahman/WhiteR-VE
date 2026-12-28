//! Folders of the host for stacks and network drives.

use axum::http::{Method, StatusCode};
use serde_json::Value;

use crate::containers::Lab;
use crate::support::{TestResult, has_event, run_async, text};

const FILMS: &str = r#"{"project_id": "prod-core", "path": "/mnt/films", "open": true,
    "accounts": ["ann"], "read_only": true}"#;

fn jellyfin(vmid: u32, project: &str, folder: &str) -> String {
    format!(
        r#"{{"project_id": "{project}", "pool": "local", "vmid": {vmid},
             "values": {{"files_password": "correct horse", "MEDIA": "{folder}"}}}}"#
    )
}

#[test]
fn folders_become_network_drives() -> TestResult {
    run_async(async {
        let lab = Lab::new(false).await?;
        let (_, folders) = lab.call(Method::GET, "/host/folders", "").await?;
        assert_eq!(folders, Value::from(vec!["/mnt", "/srv"]));
        let (_, folders) = lab.call(Method::GET, "/host/folders?path=/mnt", "").await?;
        assert_eq!(folders, Value::from(vec!["/mnt/films", "/mnt/music"]));

        let (status, body) = lab.call(Method::PUT, "/shares/films", FILMS).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let secret = r#"{"password": "correct horse"}"#;
        for (path, body) in [
            ("/share-accounts/Ann", secret),
            ("/share-accounts/ann", r#"{"password": "short"}"#),
        ] {
            let (status, _) = lab.call(Method::PUT, path, body).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        let (status, body) = lab.call(Method::PUT, "/share-accounts/ann", secret).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.to_string().contains("horse"));
        let (status, body) = lab.call(Method::PUT, "/shares/films", FILMS).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(
            lab.machine.take_actions(),
            [
                "account ann of ann",
                "open /mnt/films",
                "serve films to ann"
            ]
        );

        // Without a path it gets a folder of its own, and keeps it.
        let own = r#"{"project_id": "team-a"}"#;
        let (status, body) = lab.call(Method::PUT, "/shares/papers", own).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(text(&body, "path"), "/srv/whiter/papers");
        let kept = FILMS.replace(r#""path": "/mnt/films", "open": true,"#, "");
        let (status, body) = lab.call(Method::PUT, "/shares/films", &kept).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(text(&body, "path"), "/mnt/films");
        for body in [
            FILMS.replace("/mnt/films", "/etc"),
            FILMS.replace("/mnt/films", "/mnt/../etc"),
            FILMS.replace("prod-core", "../x"),
        ] {
            let (status, _) = lab.call(Method::PUT, "/shares/other", &body).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        }

        // Only administrators decide, and others see what belongs to their project.
        let operator = lab.app.user("operator", "operator", "team-a").await?;
        for (method, path) in [
            (Method::PUT, "/shares/mine"),
            (Method::DELETE, "/shares/papers"),
            (Method::GET, "/share-accounts"),
            (Method::GET, "/host/folders"),
        ] {
            let body = if method == Method::PUT { own } else { "" };
            let (status, _) = lab.call_as(&operator, method, path, body).await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        }
        let (_, seen) = lab.call_as(&operator, Method::GET, "/shares", "").await?;
        let seen: Vec<String> = seen
            .as_array()
            .into_iter()
            .flatten()
            .map(|share| text(share, "name"))
            .collect();
        assert_eq!(seen, ["papers"]);

        lab.machine.take_actions();
        let (status, _) = lab.call(Method::DELETE, "/share-accounts/ann", "").await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(lab.machine.take_actions(), ["serve ", "delete account ann"]);
        let (status, _) = lab.call(Method::DELETE, "/shares/films", "").await?;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = lab.call(Method::DELETE, "/shares/films", "").await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let trail = lab.app.audit_trail().await?;
        assert!(has_event(&trail, "share.put", "succeeded"));
        assert!(has_event(&trail, "share.put", "denied"));
        assert!(has_event(&trail, "share.account.delete", "succeeded"));
        Ok(())
    })
}

#[test]
fn applications_use_folders_of_their_project() -> TestResult {
    run_async(async {
        let lab = Lab::new(false).await?;
        let install = "/apps/jellyfin/install";
        let share = r#"{"project_id": "prod-core", "path": "/mnt/films"}"#;
        let (status, _) = lab.call(Method::PUT, "/shares/films", share).await?;
        assert_eq!(status, StatusCode::CREATED);
        lab.app.add_project("team-b").await?;
        for (project, folder) in [
            ("prod-core", "music"),
            ("prod-core", "../etc"),
            ("team-b", "films"),
        ] {
            let body = jellyfin(300, project, folder);
            let (status, answer) = lab.call(Method::POST, install, &body).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{folder}: {answer}");
        }

        let body = jellyfin(300, "prod-core", "films");
        let (status, task) = lab.call(Method::POST, install, &body).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{task}");
        let (state, result) = lab.finish(&task).await?;
        assert_eq!(state, "completed", "{result}");
        let seen = lab.backend.seen().join(" ");
        assert!(
            seen.contains("media: { external: true, name: films }"),
            "{seen}"
        );
        assert!(seen.ends_with("films at /mnt/films"), "{seen}");

        // The folder stays as long as something needs it.
        let (status, answer) = lab.call(Method::DELETE, "/shares/films", "").await?;
        assert_eq!(status, StatusCode::CONFLICT, "{answer}");
        assert!(text(&answer, "error").contains("300"), "{answer}");
        for changed in [
            share.replace("films", "music"),
            share.replace("prod-core", "team-b"),
        ] {
            let (status, _) = lab.call(Method::PUT, "/shares/films", &changed).await?;
            assert_eq!(status, StatusCode::CONFLICT);
        }
        let (_, shares) = lab.call(Method::GET, "/shares", "").await?;
        let used_by = shares.get(0).and_then(|share| share.get("used_by"));
        assert_eq!(used_by, Some(&Value::from(vec![300])));

        // An empty answer means a volume of its own.
        let body = jellyfin(301, "prod-core", "");
        let (_, task) = lab.call(Method::POST, install, &body).await?;
        assert_eq!(lab.finish(&task).await?.0, "completed");
        assert!(
            !lab.backend
                .seen()
                .join(" ")
                .contains("external: true, name")
        );
        Ok(())
    })
}
