//! Over the standard streams.

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};

use crate::common::{Server, TestError, TestResult, approve_everything, run};
use crate::{META, PATIENCE, SHOP, audited, start, text_at};

struct Program {
    child: Child,
    input: Option<ChildStdin>,
    output: Lines<BufReader<ChildStdout>>,
}

impl Program {
    fn start(server: &Server, arguments: &[&str]) -> Result<Self, TestError> {
        let mut child = start(server, arguments)?;
        let output = child.stdout.take().ok_or("no output")?;
        Ok(Self {
            input: child.stdin.take(),
            output: BufReader::new(output).lines(),
            child,
        })
    }

    async fn send(&mut self, message: &str) -> TestResult {
        let input = self.input.as_mut().ok_or("the input is closed")?;
        input.write_all(format!("{message}\n").as_bytes()).await?;
        Ok(input.flush().await?)
    }

    async fn next(&mut self) -> Result<Value, TestError> {
        let line = tokio::time::timeout(PATIENCE, self.output.next_line()).await??;
        Ok(serde_json::from_str(&line.ok_or("the program has ended")?)?)
    }

    async fn ask(&mut self, method: &str, params: &str) -> Result<Value, TestError> {
        let message =
            format!(r#"{{"jsonrpc":"2.0","id":7,"method":"{method}","params":{{{params}}}}}"#);
        self.send(&message).await?;
        self.next().await
    }

    /// Returns the text of the answer, or that of the failure.
    async fn call(
        &mut self,
        tool: &str,
        arguments: &str,
    ) -> Result<Result<String, String>, TestError> {
        let params = format!(r#"{META},"name":"{tool}","arguments":{arguments}"#);
        let answer = self.ask("tools/call", &params).await?;
        let text = text_at(&answer, "/result/content/0/text").to_owned();
        match answer.pointer("/result/isError") {
            Some(Value::Bool(false)) => Ok(Ok(text)),
            Some(Value::Bool(true)) => Ok(Err(text)),
            _ => Err(answer.to_string().into()),
        }
    }
}

fn names(answer: &Value) -> Vec<&str> {
    let tools = answer.pointer("/result/tools").and_then(Value::as_array);
    tools
        .into_iter()
        .flatten()
        .map(|tool| text_at(tool, "/name"))
        .collect()
}

fn describe(text: &str) -> String {
    Value::from_iter([("description", text)]).to_string()
}

#[test]
fn clients_of_both_eras_are_served() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let mut program = Program::start(&server, &[])?;

        // As it was until 2025.
        let hello = r#""protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"old","version":"1"}"#;
        let answer = program.ask("initialize", hello).await?;
        assert_eq!(text_at(&answer, "/result/protocolVersion"), "2025-06-18");
        assert_eq!(text_at(&answer, "/result/serverInfo/name"), "whiter-mcp");
        assert!(answer.pointer("/result/resultType").is_none());
        program
            .send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .await?;
        let old_tools = program.ask("tools/list", "").await?;
        assert!(names(&old_tools).contains(&"list_workloads"), "{old_tools}");
        let unknown = program
            .ask("initialize", r#""protocolVersion":"1999-01-01""#)
            .await?;
        assert_eq!(text_at(&unknown, "/result/protocolVersion"), "2025-11-25");

        // As it is now.
        let answer = program.ask("server/discover", META).await?;
        assert_eq!(text_at(&answer, "/result/resultType"), "complete");
        assert_eq!(
            text_at(&answer, "/result/supportedVersions/0"),
            "2026-07-28"
        );
        assert!(text_at(&answer, "/result/instructions").contains("change nothing"));
        let tools = program.ask("tools/list", META).await?;
        assert_eq!(names(&tools), names(&old_tools));
        assert_eq!(text_at(&tools, "/result/cacheScope"), "private");
        let listed = tools.pointer("/result/tools").and_then(Value::as_array);
        for tool in listed.into_iter().flatten() {
            assert_eq!(
                tool.pointer("/annotations/readOnlyHint"),
                Some(&Value::Bool(true))
            );
            assert_eq!(text_at(tool, "/inputSchema/type"), "object");
        }
        let future = META.replace("2026-07-28", "2099-01-01");
        let answer = program.ask("tools/list", &future).await?;
        assert_eq!(answer.pointer("/error/code"), Some(&Value::from(-32022)));
        assert_eq!(text_at(&answer, "/error/data/supported/0"), "2026-07-28");

        // Without the right mode, a tool does not even exist.
        let params = format!(r#"{META},"name":"stop_workload","arguments":{{"vmid":1}}"#);
        let answer = program.ask("tools/call", &params).await?;
        assert_eq!(answer.pointer("/error/code"), Some(&Value::from(-32602)));

        program.send("nonsense").await?;
        let answer = program.next().await?;
        assert_eq!(answer.pointer("/error/code"), Some(&Value::from(-32700)));
        drop(program.input.take());
        let status = tokio::time::timeout(PATIENCE, program.child.wait()).await??;
        assert!(status.success());
        Ok(())
    })
}

#[test]
fn a_model_creates_a_workload_and_needs_a_person_to_delete_it() -> TestResult {
    run(async {
        // The cluster itself does not ask for an approval, but the program does.
        let server = Server::start(false).await?;
        let mut program = Program::start(&server, &["--mode", "operator"])?;
        let plan = program.call("plan_changes", &describe(SHOP)).await??;
        assert!(plan.contains(r#""action":"create","#), "{plan}");
        assert!(server.client.list_workloads().await?.is_empty());
        program.call("apply_changes", &describe(SHOP)).await??;
        let list = program
            .call("list_workloads", r#"{"project":"web"}"#)
            .await??;
        assert!(
            list.contains(r#""name":"shop""#) && !list.contains("template"),
            "{list}"
        );
        assert_eq!(
            program
                .call("list_workloads", r#"{"status":"stopped"}"#)
                .await??,
            "[]"
        );
        let exported = program
            .call("export_description", r#"{"vmids":[210]}"#)
            .await??;
        let again = program.call("plan_changes", &describe(&exported)).await??;
        assert!(again.contains(r#""steps":[]"#), "{exported}{again}");

        // Mistakes that a model can correct are answers, and change nothing.
        for (tool, arguments, reason) in [
            ("delete_workload", r#"{"vmid":210}"#, "'name' is missing"),
            (
                "delete_workload",
                r#"{"vmid":210,"name":"other"}"#,
                "is called shop, not other",
            ),
            ("get_workload", r#"{"vmid":999}"#, "404"),
            (
                "plan_changes",
                r#"{"description":"workloads: [{vmid: 1, nam: x}]"}"#,
                "nam",
            ),
        ] {
            let failure = program
                .call(tool, arguments)
                .await?
                .err()
                .unwrap_or_default();
            assert!(failure.contains(reason), "{tool}: {failure}");
        }
        let repository = "settings: { backup_repositories: { vault: { path: /srv/backup } } }";
        let refused = program.call("apply_changes", &describe(repository)).await?;
        assert!(refused.is_err_and(|text| text.contains("a person has to create it")));

        let before = r#"{"vmid":210,"snapshot":"first","about":"before the update"}"#;
        program.call("take_snapshot", before).await??;
        let vmid = r#"{"vmid":210}"#;
        let known = program.call("list_snapshots", vmid).await??;
        assert!(known.contains("before the update"), "{known}");
        let copy = r#"{"vmid":210,"new_vmid":219,"name":"copy","snapshot":"first"}"#;
        assert!(program.call("clone_workload", copy).await??.contains("219"));
        let grow = r#"{"vmid":219,"size_gib":99}"#;
        let grown = program.call("grow_disk", grow).await??;
        assert!(grown.contains("has 99 GiB"), "{grown}");
        let past = program.call("usage_history", vmid).await??;
        assert!(past.starts_with("time_utc,cpu"), "{past}");

        // The client gives up, but the request for the approval stays.
        let delete = r#"{"vmid":210,"name":"shop"}"#;
        let message = format!(
            r#"{{"jsonrpc":"2.0","id":"x","method":"tools/call","params":{{"name":"delete_workload","arguments":{delete},"_meta":{{"progressToken":5}}}}}}"#
        );
        program.send(&message).await?;
        let progress = program.next().await?;
        assert_eq!(text_at(&progress, "/method"), "notifications/progress");
        assert_eq!(
            progress.pointer("/params/progressToken"),
            Some(&Value::from(5))
        );
        let waiting = text_at(&progress, "/params/message");
        assert!(waiting.contains("workload.delete"), "{waiting}");
        let cancel =
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"x"}}"#;
        program.send(cancel).await?;
        // The workload and its copy.
        assert_eq!(server.client.list_workloads().await?.len(), 2);

        let approved = approve_everything(server.colleague().await?, 1).await?;
        assert_eq!(approved, ["workload.delete"]);
        let done = program.call("delete_workload", delete).await??;
        assert_eq!(done, "Workload 210 (shop) is deleted.");
        assert_eq!(server.client.list_workloads().await?.len(), 1);

        let audited = audited(&server).await?;
        let has = |action: &str, target: &str| {
            let mut entries = audited.iter();
            entries.any(|(known, about)| known == action && about.contains(target))
        };
        assert!(has("mcp.delete_workload", "vmid:210"), "{audited:?}");
        assert!(
            has("workload.delete", "") && has("mcp.list_workloads", ""),
            "{audited:?}"
        );
        Ok(())
    })
}

#[test]
fn a_model_installs_an_application() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let mut program = Program::start(&server, &["--mode", "operator"])?;
        let one = program.call("list_apps", r#"{"app":"grafana"}"#).await??;
        assert!(one.contains("admin_password") && !one.contains("compose"));
        assert!(!one.contains("jellyfin"), "{one}");

        // The user has to choose the password.
        let place = r#""app":"grafana","project":"web","pool":"local""#;
        let failure = program
            .call("install_app", &format!("{{{place}}}"))
            .await?
            .err()
            .ok_or("it works without a password")?;
        assert!(failure.contains("'admin_password' is missing"), "{failure}");
        let settings = r#""settings":{"admin_password":"correct horse"}"#;
        let created = program
            .call("install_app", &format!("{{{place},{settings}}}"))
            .await??;
        assert!(created.contains(r#""vmid":100"#), "{created}");
        assert!(!created.contains("correct horse"));
        program.call("update_stack", r#"{"vmid":100}"#).await??;
        let seen = audited(&server).await?;
        assert!(seen.iter().all(|(_, target)| !target.contains("horse")));
        Ok(())
    })
}

#[test]
fn a_denied_operation_does_not_happen() -> TestResult {
    run(async {
        let server = Server::start(true).await?;
        // Even without its own check, the cluster insists.
        let arguments = ["--mode", "operator", "--require-jit-destructive=false"];
        let mut program = Program::start(&server, &arguments)?;
        program.call("apply_changes", &describe(SHOP)).await??;
        let colleague = server.colleague().await?;
        let denying = tokio::spawn(async move {
            loop {
                let open: Vec<whiter_client::JitApproval> =
                    colleague.get(&["jit", "requests"]).await?;
                if let Some(ticket) = open.first() {
                    let path = ["jit", "requests", &ticket.id.to_string(), "deny"];
                    let request =
                        whiter_client::ApiRequest::new(whiter_client::Method::POST, &path);
                    return colleague.call(&request).await;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        });
        let failure = program.call("stop_workload", r#"{"vmid":210}"#).await?;
        assert!(
            failure
                .as_ref()
                .is_err_and(|text| text.contains("it was denied")),
            "{failure:?}"
        );
        denying.await??;
        let shop = server.client.workload(210).await?;
        assert_eq!(shop.status, whiter_core::WorkloadStatus::Running);
        Ok(())
    })
}
