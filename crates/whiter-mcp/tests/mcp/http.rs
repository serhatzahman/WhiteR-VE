//! Over HTTP.

use reqwest::StatusCode;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;

use crate::common::{Server, TestError, TestResult, approve_everything, run};
use crate::{META, PATIENCE, SHOP, start, text_at};

struct Program {
    _child: Child,
    url: String,
}

struct Ask<'a> {
    method: &'a str,
    params: String,
    headers: Vec<(&'a str, &'a str)>,
}

impl Program {
    async fn start(server: &Server) -> Result<Self, TestError> {
        let arguments = ["--mode", "operator", "--http", "127.0.0.1:0"];
        let mut child = start(server, &arguments)?;
        let errors = child.stderr.take().ok_or("no output")?;
        let mut lines = BufReader::new(errors).lines();
        let line = tokio::time::timeout(PATIENCE, lines.next_line()).await??;
        let line = line.ok_or("the program has ended")?;
        let (_, url) = line
            .split_once("listening on ")
            .ok_or_else(|| line.clone())?;
        Ok(Self {
            url: url.to_owned(),
            _child: child,
        })
    }

    async fn send(&self, ask: &Ask<'_>) -> Result<(StatusCode, String), TestError> {
        let (method, params) = (ask.method, &ask.params);
        let body =
            format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{{{params}}}}}"#);
        let mut request = reqwest::Client::new()
            .post(&self.url)
            .timeout(PATIENCE)
            .bearer_auth("a-token-for-the-tests")
            .body(body);
        for (name, value) in &ask.headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await?;
        Ok((response.status(), response.text().await?))
    }
}

fn modern<'a>(method: &'a str, params: &str) -> Ask<'a> {
    let params = if params.is_empty() {
        META.to_owned()
    } else {
        format!("{META},{params}")
    };
    Ask {
        method,
        params,
        headers: vec![
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", method),
        ],
    }
}

#[test]
fn requests_are_checked_before_they_are_answered() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let program = Program::start(&server).await?;
        let anonymous = reqwest::Client::new()
            .post(&program.url)
            .body("{}")
            .send()
            .await?;
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        let get = reqwest::Client::new().get(&program.url).send().await?;
        assert_eq!(get.status(), StatusCode::METHOD_NOT_ALLOWED);

        let call = r#""name":"list_workloads""#;
        let with = |mut ask: Ask<'static>, name, value| {
            ask.headers.retain(|(known, _)| *known != name);
            ask.headers.push((name, value));
            ask
        };
        let legacy = |method, version| Ask {
            method,
            params: String::new(),
            headers: Vec::from_iter(version),
        };
        let version = "mcp-protocol-version";
        for (ask, status, code) in [
            (modern("server/discover", ""), 200, None),
            (modern("no/such", ""), 404, Some(-32601)),
            (
                with(modern("tools/list", ""), "mcp-method", "ping"),
                400,
                Some(-32020),
            ),
            (
                with(modern("tools/list", ""), version, "2025-11-25"),
                400,
                Some(-32020),
            ),
            (modern("tools/call", call), 400, Some(-32020)),
            (
                with(modern("tools/call", call), "mcp-name", "list_workloads"),
                200,
                None,
            ),
            (
                with(
                    modern("tools/call", call),
                    "mcp-name",
                    "=?base64?bGlzdF93b3JrbG9hZHM=?=",
                ),
                200,
                None,
            ),
            (legacy("initialize", None), 200, None),
            (legacy("tools/list", None), 200, None),
            (
                legacy("tools/list", Some((version, "2025-06-18"))),
                200,
                None,
            ),
            (
                legacy("tools/list", Some((version, "1999-01-01"))),
                400,
                Some(-32022),
            ),
            (
                with(modern("tools/list", ""), "origin", "https://example.com"),
                403,
                None,
            ),
            (
                with(modern("tools/list", ""), "origin", "http://localhost:3000"),
                200,
                None,
            ),
        ] {
            let (found, text) = program.send(&ask).await?;
            let answer: Value = serde_json::from_str(&text).unwrap_or_default();
            let what = format!("{} {:?}: {text}", ask.method, ask.headers);
            assert_eq!(found.as_u16(), status, "{what}");
            let error = answer.pointer("/error/code").and_then(Value::as_i64);
            assert_eq!(error, code, "{what}");
        }
        Ok(())
    })
}

#[test]
fn progress_arrives_before_the_answer() -> TestResult {
    run(async {
        let server = Server::start(true).await?;
        let program = Program::start(&server).await?;
        let description = Value::from(SHOP);
        let with_name = |name: &'static str, arguments: String, token: &str| {
            let meta = META.replacen('{', &format!(r#"{{"progressToken":"{token}","#), 1);
            Ask {
                params: format!(r#"{meta},"name":"{name}","arguments":{arguments}"#),
                method: "tools/call",
                headers: vec![
                    ("mcp-protocol-version", "2026-07-28"),
                    ("mcp-method", "tools/call"),
                    ("mcp-name", name),
                ],
            }
        };
        let create = with_name(
            "apply_changes",
            format!(r#"{{"description":{description}}}"#),
            "a",
        );
        let (_, text) = program.send(&create).await?;
        assert!(text.contains("creating"), "{text}");

        let approving = tokio::spawn(approve_everything(server.colleague().await?, 1));
        let stop = with_name("stop_workload", r#"{"vmid":210}"#.to_owned(), "b");
        let (status, text) = program.send(&stop).await?;
        assert_eq!(status, StatusCode::OK);
        let events = text.lines().filter_map(|line| line.strip_prefix("data: "));
        let events: Vec<Value> = events.map(serde_json::from_str).collect::<Result<_, _>>()?;
        let [progress @ .., answer] = events.as_slice() else {
            return Err("there is no event".into());
        };
        assert!(!progress.is_empty());
        for event in progress {
            assert_eq!(text_at(event, "/params/progressToken"), "b");
        }
        assert_eq!(
            text_at(answer, "/result/content/0/text"),
            "Workload 210 is stopped.",
            "{answer}"
        );
        assert_eq!(approving.await??, ["workload.stop"]);
        Ok(())
    })
}
