use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;

use axum::body::Body;
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use whiter_core::{
    NetworkBackend, NetworkStore, RedbStateStore, StubNetworkBackend, TailnetSettings, Tunnel,
    TunnelPeer, VaultArgon2Params, VaultCipher, generate_tunnel_keys,
};

use super::*;

type TestResult = Result<(), Box<dyn Error>>;

fn run(test: impl Future<Output = TestResult>) -> TestResult {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(test)
}

struct Site {
    router: Router,
}

impl Site {
    async fn new(access: WebAccess) -> Result<Self, Box<dyn Error>> {
        let cipher = VaultCipher::with_params("vault", VaultArgon2Params::fast_for_tests())?;
        let store = RedbStateStore::in_memory(cipher)?;
        store.put_tunnel(&Tunnel {
            name: "wg0".to_owned(),
            node: None,
            address: "10.99.0.1/24".parse()?,
            listen_port: 51820,
            mtu: None,
            public_key: generate_tunnel_keys().1,
            peers: vec![TunnelPeer {
                name: "office".to_owned(),
                public_key: generate_tunnel_keys().1,
                endpoint: None,
                allowed_ips: vec!["10.50.0.0/16".parse()?],
                keepalive_secs: None,
            }],
        })?;
        let network = StubNetworkBackend::default();
        network
            .join_tailnet(&TailnetSettings::default(), Some("tskey"))
            .await?;
        let gate = Gate::new(access, Arc::new(store), Some(Arc::new(network)));
        Ok(Self {
            router: router(gate),
        })
    }

    async fn get(&self, path: &str, peer: &str, local: &str) -> Result<Response, Box<dyn Error>> {
        let mut request = Request::get(path)
            .header(ACCEPT_ENCODING, "br, gzip")
            .body(Body::empty())?;
        let addr = |ip: &str| -> Result<_, Box<dyn Error>> { Ok(SocketAddr::new(ip.parse()?, 9)) };
        request.extensions_mut().insert(ConnectInfo(addr(peer)?));
        request.extensions_mut().insert(LocalAddr(addr(local)?));
        Ok(self.router.clone().oneshot(request).await?)
    }

    async fn status(&self, peer: &str, local: &str) -> Result<StatusCode, Box<dyn Error>> {
        Ok(self.get("/", peer, local).await?.status())
    }
}

async fn text(response: Response) -> Result<String, Box<dyn Error>> {
    let content = response.into_body().collect().await?.to_bytes();
    Ok(String::from_utf8(content.to_vec())?)
}

#[test]
fn only_a_vpn_or_the_host_itself_is_let_in() -> TestResult {
    run(async {
        let site = Site::new(WebAccess::Vpn).await?;
        let tailnet = StubNetworkBackend::default();
        tailnet
            .join_tailnet(&TailnetSettings::default(), Some("tskey"))
            .await?;
        let tailnet = tailnet.tailnet_status().await?.addresses;
        let own = tailnet.first().ok_or("no address")?.to_string();
        for (peer, local) in [
            ("127.0.0.1", "127.0.0.1"),
            ("::1", "::1"),
            ("::ffff:127.0.0.1", "::ffff:127.0.0.1"),
            ("100.101.102.103", own.as_str()),
            ("10.99.0.2", "10.99.0.1"),
            ("::ffff:10.99.0.2", "::ffff:10.99.0.1"),
            // A network behind the other end of the tunnel.
            ("10.50.3.4", "10.99.0.1"),
        ] {
            let status = site.status(peer, local).await?;
            assert_eq!(status, StatusCode::OK, "{peer} -> {local}");
        }
        for (peer, local) in [
            ("192.168.1.20", "192.168.1.10"),
            ("203.0.113.5", "198.51.100.7"),
            // From the network of the host to the address of the VPN.
            ("192.168.1.20", "10.99.0.1"),
            ("192.168.1.20", own.as_str()),
            // From the VPN's range to another address.
            ("100.101.102.103", "192.168.1.10"),
            ("10.99.0.2", "192.168.1.10"),
            // An internet provider that uses the range of Tailscale.
            ("100.101.102.103", "100.90.0.1"),
            ("2001:db8::2", "2001:db8::1"),
        ] {
            let status = site.status(peer, local).await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{peer} -> {local}");
        }
        let refusal = site.get("/", "192.168.1.20", "192.168.1.10").await?;
        assert!(text(refusal).await?.contains("Tailscale"));
        Ok(())
    })
}

#[test]
fn a_connection_without_addresses_is_refused() -> TestResult {
    run(async {
        let site = Site::new(WebAccess::Vpn).await?;
        let request = Request::get("/").body(Body::empty())?;
        let response = site.router.clone().oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        Ok(())
    })
}

#[test]
fn it_can_be_opened_up_or_switched_off() -> TestResult {
    run(async {
        let lan = Site::new(WebAccess::Lan).await?;
        let status = lan.status("192.168.1.20", "192.168.1.10").await?;
        assert_eq!(status, StatusCode::OK);
        let off = Site::new(WebAccess::Off).await?;
        let status = off.status("127.0.0.1", "127.0.0.1").await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        for access in [WebAccess::Vpn, WebAccess::Lan, WebAccess::Off] {
            assert_eq!(access.name().parse(), Ok(access));
        }
        assert!("everyone".parse::<WebAccess>().is_err());
        Ok(())
    })
}

#[test]
fn files_of_this_version_can_be_kept() -> TestResult {
    run(async {
        let site = Site::new(WebAccess::Vpn).await?;
        let get = |path: String| {
            let site = &site;
            async move { site.get(&path, "127.0.0.1", "127.0.0.1").await }
        };
        let index = get("/".to_owned()).await?;
        let headers = index.headers();
        assert_eq!(headers.get(CACHE_CONTROL).ok_or("missing")?, "no-store");
        let policy = headers.get(CONTENT_SECURITY_POLICY).ok_or("missing")?;
        assert!(policy.to_str()?.contains("script-src 'self';"));
        let page = text(index).await?;
        assert!(!page.contains("{{"), "a placeholder was not replaced");
        assert!(page.contains(r#"content="vpn""#));

        let script = get(format!("/web/{}/js/app.js", *BUILD)).await?;
        assert_eq!(script.status(), StatusCode::OK);
        let headers = script.headers();
        let kind = headers.get(CONTENT_TYPE).ok_or("missing")?;
        assert_eq!(kind, "text/javascript; charset=utf-8");
        assert_eq!(headers.get(CONTENT_ENCODING).ok_or("missing")?, "gzip");
        let image = get(format!("/web/{}/img/emblem.webp", *BUILD)).await?;
        assert!(image.headers().get(CONTENT_ENCODING).is_none());

        for path in [
            "/web/0000000000000000/js/app.js".to_owned(),
            format!("/web/{}/js/none.js", *BUILD),
            format!("/web/{}/index.html", *BUILD),
            format!("/web/{}/../Cargo.toml", *BUILD),
        ] {
            let status = get(path.clone()).await?.status();
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
        Ok(())
    })
}

/// Texts between quotes that come right after `before`.
fn quoted_after<'a>(source: &'a str, before: &str) -> Vec<&'a str> {
    source
        .match_indices(before)
        .filter_map(|(at, _)| {
            let rest = &source[at + before.len()..];
            let quote = rest.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
            rest[1..].split_once(quote).map(|(text, _)| text)
        })
        .collect()
}

fn own_scripts() -> impl Iterator<Item = (&'static str, &'static str)> {
    files::File::all()
        .filter(|(name, _)| name.starts_with("js/"))
        .filter_map(|(name, content)| Some((name, std::str::from_utf8(content).ok()?)))
}

#[test]
fn both_languages_have_all_texts() -> TestResult {
    let mut languages = Vec::new();
    for language in ["tr", "en"] {
        let name = format!("js/i18n/{language}.js");
        let file = File::find(&name).and_then(File::text).ok_or("no texts")?;
        let json = file
            .trim_start_matches("export default ")
            .trim_end()
            .trim_end_matches(';');
        languages.push(serde_json::from_str::<BTreeMap<String, Value>>(json)?);
    }
    let [tr, en] = languages.as_slice() else {
        return Err("two languages were expected".into());
    };
    let keys = |texts: &BTreeMap<String, Value>| texts.keys().cloned().collect::<BTreeSet<_>>();
    assert_eq!(keys(tr), keys(en));
    let placeholders = |text: &Value| {
        let text = text.as_str().unwrap_or_default().to_owned();
        let parts = text.split('{').skip(1);
        parts
            .filter_map(|part| part.split_once('}'))
            // A name can be followed by its singular and plural.
            .filter_map(|(part, _)| part.split('|').next().map(str::to_owned))
            .collect::<BTreeSet<_>>()
    };
    for (key, text) in tr {
        assert_eq!(
            Some(placeholders(text)),
            en.get(key).map(placeholders),
            "{key}"
        );
        assert!(text.as_str().is_some_and(|text| !text.is_empty()), "{key}");
    }
    for (name, source) in own_scripts() {
        // Other functions end with a "t" too.
        let starts = [" t(", "(t(", "[t(", "{t(", "\nt("];
        for key in starts.iter().flat_map(|start| quoted_after(source, start)) {
            assert!(tr.contains_key(key), "{name} uses the unknown text {key:?}");
        }
    }
    Ok(())
}

#[test]
fn imports_exist_and_nothing_comes_from_elsewhere() -> TestResult {
    for (name, source) in own_scripts() {
        assert!(
            !source.contains("innerHTML"),
            "{name} could run foreign code"
        );
        let imports = [
            quoted_after(source, "from "),
            quoted_after(source, "import("),
        ];
        for import in imports.concat() {
            let mut path = name.split('/').collect::<Vec<_>>();
            path.pop();
            for part in import.split('/') {
                match part {
                    "." => {}
                    ".." => drop(path.pop()),
                    part => path.push(part),
                }
            }
            let path = path.join("/");
            assert!(
                File::find(&path).is_some(),
                "{name} imports the missing {path}"
            );
        }
    }
    let page = File::find("index.html")
        .and_then(File::text)
        .ok_or("no page")?;
    for link in [quoted_after(page, "src="), quoted_after(page, "href=")].concat() {
        let path = link.strip_prefix("/web/{{build}}/").ok_or(link)?;
        assert!(File::find(path).is_some(), "the missing {path} is used");
    }
    assert!(!page.contains("<style") && !page.contains("style="));
    Ok(())
}
