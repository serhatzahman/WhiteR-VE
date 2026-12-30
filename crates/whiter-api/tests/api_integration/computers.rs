//! Backups of the computers of people.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt;
use whiter_api::AppState;
use whiter_backup::Digest;

use crate::support::{
    ADMIN, TestApp, TestError, TestResult, has_event, json_obj, run_async, test_config, text,
};

async fn app(dir: &TempDir) -> Result<TestApp, TestError> {
    let mut state = AppState::bootstrap_in_memory(&test_config(false), &ADMIN)?;
    state.computer_dir = Some(dir.path().join("computers"));
    TestApp::with_state(state).await
}

/// Sends and receives content that is not JSON.
async fn raw(
    router: &Router,
    method: Method,
    uri: &str,
    token: &str,
    content: Option<&[u8]>,
) -> Result<(StatusCode, Vec<u8>), TestError> {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let body = content.map_or_else(Body::empty, |content| Body::from(content.to_vec()));
    let response = router.clone().oneshot(builder.body(body)?).await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024).await?;
    Ok((status, bytes.to_vec()))
}

fn file(path: &str, content: &[u8]) -> Value {
    let chunks: Vec<String> = if content.is_empty() {
        Vec::new()
    } else {
        vec![Digest::of(content).to_string()]
    };
    json_obj([
        ("path", Value::from(path)),
        ("size", Value::from(content.len() as u64)),
        ("modified", Value::from(1_700_000_000u64)),
        ("chunks", Value::from(chunks)),
    ])
}

fn list(files: Vec<Value>) -> Value {
    json_obj([
        ("folders", Value::from(vec!["C:\\Users\\me\\Documents"])),
        ("files", Value::from(files)),
    ])
}

/// Sends what is missing of `contents` and then the list. Returns the id of the backup.
async fn back_up(
    app: &TestApp,
    token: &str,
    name: &str,
    contents: &[(&str, &[u8])],
) -> Result<(StatusCode, Value), TestError> {
    let digests: Vec<String> = contents
        .iter()
        .filter(|(_, content)| !content.is_empty())
        .map(|(_, content)| Digest::of(content).to_string())
        .collect();
    let uri = format!("/api/v1/computers/{name}/missing");
    let asked = Some(Value::from(digests));
    let (status, missing) = app.send(Method::POST, &uri, token, asked).await?;
    if status != StatusCode::OK {
        return Ok((status, missing));
    }
    let missing: Vec<String> = serde_json::from_value(missing)?;
    for (_, content) in contents {
        let digest = Digest::of(content).to_string();
        if !missing.contains(&digest) {
            continue;
        }
        let uri = format!("/api/v1/computers/{name}/chunks/{digest}");
        let sent = raw(&app.router, Method::PUT, &uri, token, Some(content)).await?;
        assert_eq!(sent.0, StatusCode::NO_CONTENT);
    }
    let files = contents.iter().map(|(path, content)| file(path, content));
    let uri = format!("/api/v1/computers/{name}/snapshots");
    app.send(Method::POST, &uri, token, Some(list(files.collect())))
        .await
}

fn snapshots_of(computers: &Value, name: &str) -> Vec<String> {
    let found = computers.as_array().and_then(|all| {
        all.iter()
            .find(|computer| text(computer, "name") == name)
            .and_then(|computer| computer.get("snapshots"))
            .and_then(Value::as_array)
    });
    let ids = found.map(|all| all.iter().map(|one| text(one, "id")).collect());
    ids.unwrap_or_default()
}

#[test]
fn a_computer_is_backed_up_and_read_back() -> TestResult {
    run_async(async {
        let dir = tempfile::tempdir()?;
        let app = app(&dir).await?;
        let ayse = app.user("ayse", "operator", "prod-core").await?;
        let letter: &[u8] = b"Dear all, the meeting is on Monday.";
        let table: &[u8] = b"name;amount\nrent;1200\n";

        let first = [
            ("Documents/letter.txt", letter),
            ("Documents/empty.txt", b"".as_slice()),
        ];
        let (status, taken) = back_up(&app, &ayse, "Laptop-Ayse", &first).await?;
        assert_eq!(status, StatusCode::CREATED, "{taken}");
        assert_eq!(text(&taken, "computer"), "laptop-ayse");
        assert_eq!(taken.get("files").and_then(Value::as_u64), Some(2));
        let first_id = text(&taken, "id");

        // The second backup only has to send what is new.
        let uri = "/api/v1/computers/laptop-ayse/missing";
        let both = vec![
            Digest::of(letter).to_string(),
            Digest::of(table).to_string(),
        ];
        let asked = Some(Value::from(both));
        let (status, missing) = app.send(Method::POST, uri, &ayse, asked).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(missing, Value::from(vec![Digest::of(table).to_string()]));
        let second = [
            ("Documents/letter.txt", letter),
            ("Documents/table.csv", table),
        ];
        let (status, taken) = back_up(&app, &ayse, "laptop-ayse", &second).await?;
        assert_eq!(status, StatusCode::CREATED, "{taken}");
        let second_id = text(&taken, "id");

        let computers = app.call(Method::GET, "/api/v1/computers", None).await?;
        let ids = snapshots_of(&computers, "laptop-ayse");
        assert_eq!(ids, vec![first_id.clone(), second_id.clone()]);

        // The list comes back as it was sent, and the content as well.
        let uri = format!("/api/v1/computers/laptop-ayse/snapshots/{second_id}");
        let (status, sent) = app.send(Method::GET, &uri, &ayse, None).await?;
        assert_eq!(status, StatusCode::OK);
        let paths: Vec<String> = sent
            .get("files")
            .and_then(Value::as_array)
            .map(|files| files.iter().map(|one| text(one, "path")).collect())
            .unwrap_or_default();
        assert_eq!(paths, ["Documents/letter.txt", "Documents/table.csv"]);
        let chunk = format!("/api/v1/computers/laptop-ayse/chunks/{}", Digest::of(table));
        let (status, content) = raw(&app.router, Method::GET, &chunk, &ayse, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(content, table);

        // Removing the second backup takes its own chunk away, not the shared one.
        let (status, _) = app.send(Method::DELETE, &uri, &ayse, None).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = raw(&app.router, Method::GET, &chunk, &ayse, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let shared = format!(
            "/api/v1/computers/laptop-ayse/chunks/{}",
            Digest::of(letter)
        );
        let (status, content) = raw(&app.router, Method::GET, &shared, &ayse, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(content, letter);

        let (status, _) = app
            .send(Method::DELETE, "/api/v1/computers/laptop-ayse", &ayse, None)
            .await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let computers = app.call(Method::GET, "/api/v1/computers", None).await?;
        assert_eq!(computers, Value::Array(Vec::new()));

        let trail = app.audit_trail().await?;
        for action in [
            "computer.backup",
            "computer.delete_backup",
            "computer.delete",
        ] {
            assert!(
                has_event(&trail, action, "succeeded"),
                "{action}: {trail:?}"
            );
        }
        Ok(())
    })
}

#[test]
fn a_computer_belongs_to_who_sent_it_first() -> TestResult {
    run_async(async {
        let dir = tempfile::tempdir()?;
        let app = app(&dir).await?;
        let ayse = app.user("ayse", "operator", "prod-core").await?;
        let mehmet = app.user("mehmet", "operator", "prod-core").await?;
        let viewer = app.user("guest", "read_only", "prod-core").await?;
        let note: &[u8] = b"a private note";

        let files = [("Notes/note.txt", note)];
        let (status, taken) = back_up(&app, &ayse, "desk", &files).await?;
        assert_eq!(status, StatusCode::CREATED, "{taken}");
        let id = text(&taken, "id");

        // Somebody else neither sees it nor can send under its name.
        let (status, seen) = app
            .send(Method::GET, "/api/v1/computers", &mehmet, None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(seen, Value::Array(Vec::new()));
        let list_uri = format!("/api/v1/computers/desk/snapshots/{id}");
        let (status, _) = app.send(Method::GET, &list_uri, &mehmet, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let chunk = format!("/api/v1/computers/desk/chunks/{}", Digest::of(note));
        let (status, _) = raw(&app.router, Method::GET, &chunk, &mehmet, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = back_up(&app, &mehmet, "desk", &files).await?;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = app
            .send(Method::DELETE, "/api/v1/computers/desk", &mehmet, None)
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Somebody who may only look cannot send anything.
        let (status, _) = back_up(&app, &viewer, "tablet", &files).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // The administrator sees every computer.
        let computers = app.call(Method::GET, "/api/v1/computers", None).await?;
        assert_eq!(snapshots_of(&computers, "desk"), vec![id]);
        Ok(())
    })
}

#[test]
fn a_backup_needs_its_chunks_and_plain_paths() -> TestResult {
    run_async(async {
        let dir = tempfile::tempdir()?;
        let app = app(&dir).await?;
        let uri = "/api/v1/computers/desk/snapshots";

        // The chunk was never sent.
        let unsent = list(vec![file("Notes/a.txt", b"never sent")]);
        let (status, body) = app
            .send(Method::POST, uri, &app.admin, Some(unsent))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(text(&body, "error").contains("is missing"), "{body}");

        for path in ["../etc/passwd", "/etc/passwd", "Notes\\a.txt"] {
            let wrong = list(vec![file(path, b"")]);
            let (status, body) = app.send(Method::POST, uri, &app.admin, Some(wrong)).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        }

        // What arrives must be what its name says.
        let chunk = format!("/api/v1/computers/desk/chunks/{}", Digest::of(b"one"));
        let sent = raw(&app.router, Method::PUT, &chunk, &app.admin, Some(b"two")).await?;
        assert_eq!(sent.0, StatusCode::BAD_REQUEST);

        for name in ["settings", "a b", "-x", ""] {
            let uri = format!("/api/v1/computers/{}/missing", name.replace(' ', "%20"));
            let asked = Some(Value::Array(Vec::new()));
            let (status, _) = app.send(Method::POST, &uri, &app.admin, asked).await?;
            assert_ne!(status, StatusCode::OK, "{name}");
        }
        Ok(())
    })
}

#[test]
fn only_the_newest_backups_of_a_computer_stay() -> TestResult {
    run_async(async {
        let dir = tempfile::tempdir()?;
        let app = app(&dir).await?;
        let uri = "/api/v1/computers/settings";

        let settings = app.call(Method::GET, uri, None).await?;
        assert_eq!(settings.get("keep").and_then(Value::as_u64), Some(30));
        assert!(text(&settings, "current_dir").ends_with("computers"));
        let ayse = app.user("ayse", "operator", "prod-core").await?;
        let (status, _) = app.send(Method::GET, uri, &ayse, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let keep = |keep: u64| Some(json_obj([("keep", Value::from(keep))]));
        let (status, _) = app.send(Method::PUT, uri, &app.admin, keep(0)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let relative = json_obj([("dir", Value::from("backups")), ("keep", Value::from(2u64))]);
        let (status, _) = app
            .send(Method::PUT, uri, &app.admin, Some(relative))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        app.call(Method::PUT, uri, keep(2)).await?;

        let mut ids = Vec::new();
        for round in 0..3u8 {
            let content = [b'a' + round; 16];
            let files = [("Notes/today.txt", content.as_slice())];
            let (status, taken) = back_up(&app, &ayse, "desk", &files).await?;
            assert_eq!(status, StatusCode::CREATED, "{taken}");
            ids.push(text(&taken, "id"));
        }
        let computers = app.call(Method::GET, "/api/v1/computers", None).await?;
        assert_eq!(snapshots_of(&computers, "desk"), ids[1..]);
        // What only the oldest backup needed is gone.
        let chunk = format!("/api/v1/computers/desk/chunks/{}", Digest::of(&[b'a'; 16]));
        let (status, _) = raw(&app.router, Method::GET, &chunk, &ayse, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Another directory starts empty, and the old one keeps what it has.
        let other = dir.path().join("elsewhere");
        let moved = json_obj([
            ("dir", Value::from(other.to_string_lossy().into_owned())),
            ("keep", Value::from(2u64)),
        ]);
        let settings = app.call(Method::PUT, uri, Some(moved)).await?;
        assert_eq!(text(&settings, "current_dir"), other.to_string_lossy());
        assert!(other.is_dir());
        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "computer.settings", "succeeded"));
        Ok(())
    })
}
