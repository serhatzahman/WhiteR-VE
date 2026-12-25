//! Several daemons that form a cluster. Their hypervisors are simulated, everything else is real.

use std::path::PathBuf;

use super::*;

const PASSPHRASE: &str = "the same passphrase on all hosts";

struct Host {
    name: &'static str,
    data_dir: PathBuf,
    port: u16,
    cluster_port: u16,
    daemon: Option<Daemon>,
}

fn free_port() -> Result<u16, std::io::Error> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

impl Host {
    fn new(dir: &Path, name: &'static str) -> Result<Self, std::io::Error> {
        Ok(Self {
            name,
            data_dir: dir.join(name),
            port: free_port()?,
            cluster_port: free_port()?,
            daemon: None,
        })
    }

    fn command(&self) -> Command {
        let mut command = whiterd();
        command
            .args(["--dev", "--disable-jit-destructive"])
            .arg("--data-dir")
            .arg(&self.data_dir)
            .args(["--bind", &format!("127.0.0.1:{}", self.port)])
            .args(["--cluster-bind", &self.address()])
            .env("WHITER_VAULT_PASSPHRASE", PASSPHRASE)
            .env("WHITER_ADMIN_PASSWORD", ADMIN_PASSWORD);
        command
    }

    fn address(&self) -> String {
        format!("127.0.0.1:{}", self.cluster_port)
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Runs `whiterd cluster ...` and returns what it says.
    fn cluster(&self, args: &[&str], more: &[(&str, &str)]) -> Result<String, String> {
        let mut command = self.command();
        command.arg("cluster").args(args);
        if matches!(args.first(), Some(&"init" | &"join")) {
            command.args(["--address", &self.address(), "--name", self.name]);
        }
        command.envs(more.iter().copied());
        let output = command.output().map_err(|err| err.to_string())?;
        if output.status.success() {
            Ok(output_text(&output))
        } else {
            Err(output_text(&output))
        }
    }

    async fn start(&mut self, client: &reqwest::Client) -> TestResult {
        let log = fs::File::create(self.data_dir.join("daemon.log"))?;
        let child = self
            .command()
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?;
        self.daemon = Some(Daemon(child));
        wait_until_ready(client, &self.base()).await
    }

    fn kill(&mut self) {
        self.daemon = None;
    }
}

struct Client {
    http: reqwest::Client,
    token: String,
}

impl Client {
    async fn ask(
        &self,
        host: &Host,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(StatusCode, Value), TestError> {
        let url = format!("{}/api/v1{path}", host.base());
        let mut request = self.http.request(method, url).bearer_auth(&self.token);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await?;
        let status = response.status();
        Ok((status, response.json().await.unwrap_or_default()))
    }

    async fn expect(
        &self,
        host: &Host,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, TestError> {
        let (status, answer) = self.ask(host, method, path, body).await?;
        assert!(
            status.is_success(),
            "{path} on {}: {status} {answer}",
            host.name
        );
        Ok(answer)
    }

    async fn wait_for(
        &self,
        host: &Host,
        path: &str,
        what: &str,
        is_reached: impl Fn(&Value) -> bool,
    ) -> Result<Value, TestError> {
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            let (status, answer) = self.ask(host, reqwest::Method::GET, path, None).await?;
            if status.is_success() && is_reached(&answer) {
                return Ok(answer);
            }
            if Instant::now() > deadline {
                return Err(format!("{what}: {status} {answer}").into());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

fn vm(vmid: u32) -> Value {
    let number = |value: u32| Value::from(value);
    let memory = Map::from_iter([
        ("value".to_owned(), number(1)),
        ("unit".to_owned(), Value::from("GB")),
    ]);
    Value::Object(Map::from_iter([
        ("vmid".to_owned(), number(vmid)),
        ("project_id".to_owned(), Value::from("prod-core")),
        ("name".to_owned(), Value::from(format!("vm-{vmid}"))),
        ("kind".to_owned(), Value::from("kvm_vm")),
        ("vcpus".to_owned(), number(1)),
        ("memory".to_owned(), Value::Object(memory)),
    ]))
}

fn online(view: &Value) -> usize {
    let nodes = view.get("nodes").and_then(Value::as_array);
    let is_online = |node: &&Value| node.get("online") == Some(&Value::from(true));
    nodes.map_or(0, |nodes| nodes.iter().filter(is_online).count())
}

async fn life_of_a_cluster(dir: &Path) -> TestResult {
    use reqwest::Method;

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let mut alpha = Host::new(dir, "alpha")?;
    alpha.cluster(&["init"], &[])?;
    assert!(alpha.cluster(&["init"], &[]).is_err(), "only once");
    alpha.start(&http).await?;
    let token = login(&http, &alpha.base(), ADMIN_PASSWORD).await?;
    let client = Client { http, token };
    client
        .expect(&alpha, Method::POST, "/workloads", Some(&vm(300)))
        .await?;
    client
        .expect(&alpha, Method::POST, "/workloads/300/start", None)
        .await?;

    let mut others = [Host::new(dir, "beta")?, Host::new(dir, "gamma")?];
    for host in &mut others {
        let invitation = client
            .expect(&alpha, Method::POST, "/cluster/invitations", None)
            .await?;
        let token = invitation.get("token").and_then(Value::as_str);
        let token = token.ok_or("missing token")?;
        assert!(host.cluster(&["join"], &[]).is_err(), "without a token");
        let stranger = [
            ("WHITER_JOIN_TOKEN", token),
            ("WHITER_VAULT_PASSPHRASE", "another passphrase"),
        ];
        let probe = Host::new(dir, "delta")?;
        let refused = probe.cluster(&["join"], &stranger);
        assert!(refused.is_err_and(|text| text.contains("passphrase")));
        host.cluster(&["join"], &[("WHITER_JOIN_TOKEN", token)])?;
        host.start(&client.http).await?;
    }
    let [mut beta, mut gamma] = others;
    client
        .wait_for(&beta, "/cluster", "three hosts", |view| {
            online(view) == 3 && view.get("voters") == Some(&Value::from(3))
        })
        .await?;

    // The session of one host is good for all of them.
    let to_beta = json_obj([("to", "beta")]);
    client
        .expect(
            &gamma,
            Method::POST,
            "/workloads/300/migrate",
            Some(&to_beta),
        )
        .await?;
    client
        .wait_for(&alpha, "/workloads/300", "the move", |workload| {
            workload.get("node") == Some(&Value::from("beta"))
                && workload.get("status") == Some(&Value::from("running"))
        })
        .await?;

    // The others go on without the first host, which hears about it when it is back.
    alpha.kill();
    client
        .wait_for(&beta, "/cluster", "a new leader", |view| {
            view.get("leader")
                .and_then(Value::as_str)
                .is_some_and(|leader| leader != "alpha")
        })
        .await?;
    client
        .expect(&beta, Method::POST, "/workloads", Some(&vm(301)))
        .await?;
    alpha.start(&client.http).await?;
    client
        .wait_for(&alpha, "/workloads/301", "the news", |workload| {
            workload.get("vmid") == Some(&Value::from(301))
        })
        .await?;

    // One host is enough to save everything.
    for host in [&mut alpha, &mut beta, &mut gamma] {
        host.kill();
    }
    assert!(gamma.cluster(&["recover"], &[]).is_err());
    gamma.cluster(&["recover", "--others-are-gone"], &[])?;
    gamma.start(&client.http).await?;
    client
        .wait_for(&gamma, "/cluster", "a cluster of one host", |view| {
            view.get("leader") == Some(&Value::from("gamma"))
                && view.get("voters") == Some(&Value::from(1))
        })
        .await?;
    client
        .expect(&gamma, Method::GET, "/workloads/300", None)
        .await?;
    client
        .expect(&gamma, Method::POST, "/workloads", Some(&vm(302)))
        .await?;
    Ok(())
}

#[test]
fn daemons_form_a_cluster_and_survive_failures() -> TestResult {
    let dir = tempfile::tempdir()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(life_of_a_cluster(dir.path()));
    if result.is_err() {
        for name in ["alpha", "beta", "gamma"] {
            let log = fs::read_to_string(dir.path().join(name).join("daemon.log"));
            eprintln!("--- {name}\n{}", log.unwrap_or_default());
        }
    }
    result
}
