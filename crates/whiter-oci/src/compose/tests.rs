use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const FULL: &str = r#"
version: "3.9"
name: shop
x-common: &common
  restart: unless-stopped
  security_opt: ["no-new-privileges:true"]
services:
  web:
    <<: *common
    image: nginx:${NGINX:-1.27}
    container_name: shop-web
    ports: ["${PORT}:80", {target: 443, published: "8443", host_ip: 127.0.0.1, protocol: tcp}]
    depends_on:
      db: {condition: service_healthy}
      setup: {condition: service_completed_successfully}
    networks:
      front:
      back: {aliases: [proxy]}
    volumes:
      - assets:/usr/share/nginx/html:ro
      - {type: tmpfs, target: /var/cache, tmpfs: {size: 64m, mode: 0o1777}}
    tmpfs: /run:size=1m,mode=755
    x-ignored: {whatever: 1}
  setup:
    image: ghcr.io/shop/setup@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
    entrypoint: /bin/setup --now "two words"
    command: [1, true, x]
    environment: [A=1=2, PORT, EMPTY=]
    networks: [back]
    restart: "on-failure:3"
    user: 1000:1000
    expose: [80]
  db:
    <<: *common
    image: postgres:17
    environment:
      POSTGRES_PASSWORD_FILE: /run/secrets/password
      TZ: Europe/Istanbul
      LIMIT: 5
      DEBUG: false
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U $${USER}"]
      interval: 1m30s
      retries: 5
    secrets: [password, {source: password, target: copy, uid: "70", mode: 0400}]
    volumes: ["data:/var/lib/postgresql/data", /scratch]
    networks: [back]
    stop_grace_period: 1m
    cap_drop: [ALL]
    cap_add: [CAP_CHOWN, setuid]
    deploy: {replicas: 1, resources: {limits: {cpus: "0.5", memory: 256M, pids: 100}}}
    labels: {team: shop}
    extra_hosts: ["mail:10.0.0.9", "six=::1"]
volumes:
  data:
  assets: {driver: local}
networks:
  front:
  back: {internal: true}
secrets:
  password: {external: true}
"#;

fn variables() -> BTreeMap<String, String> {
    BTreeMap::from([("PORT".to_owned(), "8080".to_owned())])
}

fn service<'a>(stack: &'a Stack, name: &str) -> Result<&'a Service, String> {
    let mut services = stack.services.iter();
    services
        .find(|service| service.name == name)
        .ok_or_else(|| format!("{name} is missing"))
}

#[test]
fn a_typical_file_is_understood() -> TestResult {
    let stack = Stack::parse(FULL, &variables())?;
    let names: Vec<&str> = stack.services.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["db", "setup", "web"]);
    assert_eq!(stack.volumes.len(), 2);
    assert_eq!(stack.secrets, BTreeSet::from(["password".to_owned()]));
    let networks: Vec<_> = stack
        .networks
        .iter()
        .map(|n| (&*n.name, n.internal))
        .collect();
    assert_eq!(networks, [("back", true), ("front", false)]);

    let web = service(&stack, "web")?;
    assert_eq!(web.image.to_string(), "docker.io/library/nginx:1.27");
    assert_eq!(web.restart, RestartPolicy::Always);
    let ports: Vec<String> = web.ports.iter().map(ToString::to_string).collect();
    assert_eq!(ports, ["8080:80/tcp", "127.0.0.1:8443:443/tcp"]);
    assert_eq!(web.depends_on.get("db"), Some(&Condition::Healthy));
    let aliases = web.networks.get("back").ok_or("not connected")?;
    assert_eq!(
        aliases.iter().collect::<Vec<_>>(),
        ["proxy", "shop-web", "web"]
    );
    let mounts: Vec<_> = web
        .mounts
        .iter()
        .map(|m| (&*m.target, m.read_only))
        .collect();
    assert_eq!(
        mounts,
        [
            ("/usr/share/nginx/html", true),
            ("/var/cache", false),
            ("/run", false)
        ]
    );
    let memory = |mib: u64, mode| MountSource::Memory {
        size_bytes: Some(mib << 20),
        mode: Some(mode),
    };
    let sources: Vec<_> = web
        .mounts
        .iter()
        .skip(1)
        .map(|m| m.source.clone())
        .collect();
    assert_eq!(sources, [memory(64, 0o1777), memory(1, 0o755)]);

    let setup = service(&stack, "setup")?;
    let words = |words: [&str; 3]| Some(words.map(str::to_owned).to_vec());
    assert_eq!(
        setup.entrypoint,
        words(["/bin/setup", "--now", "two words"])
    );
    assert_eq!(setup.command, words(["1", "true", "x"]));
    let environment: Vec<_> = setup
        .environment
        .iter()
        .map(|(n, v)| (&**n, &**v))
        .collect();
    assert_eq!(environment, [("A", "1=2"), ("EMPTY", ""), ("PORT", "8080")]);
    assert_eq!(setup.restart, RestartPolicy::OnFailure { retries: Some(3) });

    let db = service(&stack, "db")?;
    assert_eq!(
        db.environment.get("DEBUG").map(String::as_str),
        Some("false")
    );
    let HealthCheck::Custom(health) = &db.health else {
        return Err("no health check".into());
    };
    assert_eq!(
        health.test,
        words(["/bin/sh", "-c", "pg_isready -U ${USER}"])
    );
    assert_eq!(health.interval, Some(Duration::from_secs(90)));
    let secrets: Vec<_> = db
        .secrets
        .iter()
        .map(|s| (&*s.target, s.uid, s.mode))
        .collect();
    assert_eq!(secrets, [("password", 0, 0o444), ("copy", 70, 0o400)]);
    assert_eq!(db.cap_add, ["CHOWN", "SETUID"]);
    assert_eq!(db.limits.memory_bytes, Some(256 << 20));
    assert_eq!(db.limits.cpus.as_deref(), Some("0.5"));
    assert_eq!(db.extra_hosts.len(), 2);
    assert!(db.mounts.iter().any(|m| m.source == MountSource::Unnamed));
    Ok(())
}

#[test]
fn settings_that_reach_the_host_are_refused() -> TestResult {
    for setting in [
        "privileged: true",
        "network_mode: host",
        "pid: host",
        "ipc: host",
        "userns_mode: host",
        "cgroup_parent: /",
        "devices: [/dev/kvm]",
        "volumes: [/etc:/etc]",
        "volumes: [./data:/data]",
        "volumes: [~/x:/data]",
        "volumes: [{type: bind, source: /, target: /host}]",
        "volumes: ['data:/proc/x']",
        "volumes: ['data:/a/../../b']",
        "volumes: ['data:/a:shared']",
        "volumes: ['other:/a']",
        "volumes: ['data:/a', 'data:/a/']",
        "tmpfs: ['/a:exec']",
        "cap_add: [SYS_ADMIN]",
        "cap_add: [ALL]",
        "security_opt: [apparmor=unconfined]",
        "security_opt: ['no-new-privileges:false']",
        "sysctls: {kernel.x: 1}",
        "env_file: .env",
        "build: .",
        "ports: ['80:80']",
        "ports: ['80']",
        "ports: ['8080:80', '127.0.0.1:8080:81']",
        "networks: [other]",
        "secrets: [other]",
        "environment: {A: \"x\\ny\"}",
        "environment: [UNKNOWN]",
        "environment: {'A B': 1}",
        "labels: {whiter.hash: x}",
        "user: '-x'",
        "stop_signal: --x",
        "hostname: 'a b'",
        "extra_hosts: ['a:host-gateway']",
        "deploy: {replicas: 2}",
        "restart: sometimes",
        "healthcheck: {test: [ls]}",
        "depends_on: [nobody]",
        "depends_on: [a]",
        "image: Bad",
        "surprise: 1",
    ] {
        let file = format!("volumes: {{data: }}\nservices:\n  a:\n    image: x\n    {setting}\n");
        // The duplicate key of the one test that replaces the image is a mistake, too.
        assert!(Stack::parse(&file, &variables()).is_err(), "{setting}");
    }
    let harmless = "services: {a: {image: x, privileged: false}}";
    Stack::parse(harmless, &variables())?;
    Ok(())
}

#[test]
fn mistakes_outside_of_services_are_found() {
    for file in [
        "",
        "[]",
        "services: {}",
        "services: {a: }",
        "services: {a: {command: x}}",
        "services: {'../a': {image: x}}",
        "services: {a: {image: x}}\nvolumes: {d: {external: true, name: ../x}}",
        "services: {a: {image: x}}\nvolumes: {d: {driver: nfs}}",
        "services: {a: {image: x}}\nvolumes: {d: {driver_opts: {device: /}}}",
        "services: {a: {image: x}}\nnetworks: {n: {external: true}}",
        "services: {a: {image: x}}\nnetworks: {n: {driver: host}}",
        "services: {a: {image: x}}\nsecrets: {s: {file: /etc/shadow}}",
        "services: {a: {image: x}}\nconfigs: {}",
        "include: [other.yml]\nservices: {a: {image: x}}",
        "services: {a: {image: x, depends_on: [b]}, b: {image: x, depends_on: [a]}}",
        "services: {a: {image: x}, a: {image: y}}",
        "services: {a: {image: '${MISSING}'}}",
    ] {
        assert!(Stack::parse(file, &variables()).is_err(), "{file}");
    }
}

#[test]
fn sizes_of_stacks_are_limited() -> TestResult {
    let file = |count: usize, settings: &str| {
        (0..count).fold("services:\n".to_owned(), |file, number| {
            file + &format!("  s{number}: {{image: x{settings}}}\n")
        })
    };
    Stack::parse(&file(MAX_SERVICES_PER_NETWORK, ""), &variables())?;
    assert!(Stack::parse(&file(MAX_SERVICES_PER_NETWORK + 1, ""), &variables()).is_err());
    // Without a network they only count as services.
    Stack::parse(&file(MAX_SERVICES, ", networks: []"), &variables())?;
    let too_many = file(MAX_SERVICES + 1, ", networks: []");
    assert!(Stack::parse(&too_many, &variables()).is_err());
    Ok(())
}

#[test]
fn aliases_cannot_be_used_to_exhaust_memory() {
    let mut file = "x-a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n".to_owned();
    for level in 1..12 {
        let previous = format!("*a{}, ", level - 1).repeat(10);
        file += &format!("x-a{level}: &a{level} [{previous}]\n");
    }
    file += "services: {a: {image: x}}\n";
    assert!(Stack::parse(&file, &variables()).is_err());
}
