//! Signing in with an account of somebody else.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ed25519_dalek::SigningKey;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::Url;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tower::ServiceExt;

use crate::support::{
    TestApp, TestError, TestResult, has_event, json_obj, run_async, send_json, test_config, text,
};

const SECRET: &str = "s3cret/with+signs";
const ADDRESS: &str = "https://ve.example.com";

/// What the provider says about the person who signs in next.
#[derive(Clone)]
struct Person {
    subject: &'static str,
    email: Option<&'static str>,
    is_verified: bool,
}

#[derive(Default)]
struct Desk {
    person: Option<Person>,
    nonce: String,
    challenge: String,
    audience: String,
    /// Signs with a key nobody knows.
    is_forged: bool,
}

#[derive(Clone)]
struct Provider {
    address: String,
    desk: Arc<Mutex<Desk>>,
}

fn sign(key: u8, claims: &Value) -> Result<String, TestError> {
    // The fixed beginning of every such key.
    let mut der = hex::decode("302e020100300506032b657004220420")?;
    der.extend([key; 32]);
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some("one".to_owned());
    Ok(encode(&header, claims, &EncodingKey::from_ed_der(&der))?)
}

fn pairs(query: &str) -> Result<BTreeMap<String, String>, TestError> {
    let url = Url::parse(&format!("http://localhost/?{query}"))?;
    Ok(url.query_pairs().into_owned().collect())
}

impl Provider {
    async fn start() -> Result<Self, TestError> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let provider = Self {
            address: format!("http://{}", listener.local_addr()?),
            desk: Arc::default(),
        };
        let address = provider.address.clone();
        let at = |path: &str| Value::from(format!("{address}/{path}"));
        let about = json_obj([
            ("issuer", Value::from(address.clone())),
            ("authorization_endpoint", at("authorize?prompt=login")),
            ("token_endpoint", at("token")),
            ("jwks_uri", at("keys")),
            ("userinfo_endpoint", at("me")),
        ]);
        let public = SigningKey::from_bytes(&[7; 32]).verifying_key().to_bytes();
        let key = json_obj([
            ("kty", Value::from("OKP")),
            ("crv", Value::from("Ed25519")),
            ("kid", Value::from("one")),
            ("x", Value::from(URL_SAFE_NO_PAD.encode(public))),
        ]);
        let keys = json_obj([("keys", Value::from(vec![key]))]);
        let teller = provider.clone();
        let router = Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(move || std::future::ready(about.to_string())),
            )
            .route("/keys", get(move || std::future::ready(keys.to_string())))
            .route(
                "/token",
                post(move |headers: HeaderMap, body: Bytes| {
                    let answer = teller.token(&headers, &body);
                    std::future::ready(answer.map_err(|err| {
                        let error = json_obj([("error", Value::from(err.to_string()))]);
                        (StatusCode::BAD_REQUEST, error.to_string())
                    }))
                }),
            );
        tokio::spawn(async move { axum::serve(listener, router).await });
        Ok(provider)
    }

    fn token(&self, headers: &HeaderMap, body: &Bytes) -> Result<String, TestError> {
        let desk = self.desk.lock().unwrap_or_else(PoisonError::into_inner);
        let form = pairs(std::str::from_utf8(body)?)?;
        let field = |name: &str| form.get(name).cloned().unwrap_or_default();
        let given = headers.get(header::AUTHORIZATION);
        let given = given.ok_or("no secret")?.to_str()?.to_owned();
        let expected = STANDARD.encode("whiter:s3cret%2Fwith%2Bsigns");
        if given != format!("Basic {expected}") {
            return Err("invalid_client".into());
        }
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(field("code_verifier")));
        if field("code") != "good-code" || challenge != desk.challenge {
            return Err("invalid_grant".into());
        }
        let person = desk.person.clone().ok_or("nobody")?;
        let mut claims = json_obj([
            ("iss", Value::from(self.address.clone())),
            ("sub", Value::from(person.subject)),
            ("aud", Value::from(desk.audience.clone())),
            ("nonce", Value::from(desk.nonce.clone())),
            (
                "exp",
                Value::from(chrono::Utc::now().timestamp().saturating_add(300)),
            ),
            ("email_verified", Value::from(person.is_verified)),
        ]);
        if let (Some(email), Some(claims)) = (person.email, claims.as_object_mut()) {
            claims.insert("email".to_owned(), Value::from(email));
        }
        let key = if desk.is_forged { 8 } else { 7 };
        let answer = json_obj([("id_token", Value::from(sign(key, &claims)?))]);
        Ok(answer.to_string())
    }

    /// Somebody signs in at the page the server has sent them to. Returns where they go next.
    fn visit(&self, url: &str, person: Person) -> Result<String, TestError> {
        let url = Url::parse(url)?;
        assert_eq!(url.path(), "/authorize");
        let asked = pairs(url.query().unwrap_or_default())?;
        let field = |name: &str| asked.get(name).cloned().unwrap_or_default();
        assert_eq!(field("prompt"), "login");
        assert_eq!(field("response_type"), "code");
        assert_eq!(field("code_challenge_method"), "S256");
        assert_eq!(field("client_id"), "whiter");
        let back = format!("{ADDRESS}/api/v1/auth/sso/callback");
        assert_eq!(field("redirect_uri"), back);
        let mut desk = self.desk.lock().unwrap_or_else(PoisonError::into_inner);
        desk.person = Some(person);
        desk.nonce = field("nonce");
        desk.challenge = field("code_challenge");
        if desk.audience.is_empty() {
            desk.audience = "whiter".to_owned();
        }
        let state = field("state");
        Ok(format!(
            "/api/v1/auth/sso/callback?code=good-code&state={state}"
        ))
    }

    fn change(&self, change: impl FnOnce(&mut Desk)) {
        change(&mut self.desk.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

fn settings(provider: &Provider, new_users: bool) -> Value {
    let mut settings = json_obj([
        ("name", Value::from("Example")),
        ("issuer", Value::from(provider.address.clone())),
        ("client_id", Value::from("whiter")),
        ("client_secret", Value::from(SECRET)),
        ("address", Value::from(ADDRESS)),
        ("domains", Value::from(vec!["example.com"])),
    ]);
    if let Some(settings) = settings.as_object_mut().filter(|_| new_users) {
        let new_users = json_obj([
            ("role", Value::from("read_only")),
            ("allowed_projects", Value::from(vec!["prod-core"])),
        ]);
        settings.insert("new_users".to_owned(), new_users);
    }
    settings
}

struct Page {
    status: StatusCode,
    headers: HeaderMap,
    text: String,
}

/// Does what a browser does.
async fn browse(
    app: &TestApp,
    method: Method,
    uri: &str,
    headers: &[(header::HeaderName, &str)],
) -> Result<Page, TestError> {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(name, *value);
    }
    let response = app
        .router
        .clone()
        .oneshot(request.body(Body::empty())?)
        .await?;
    let (status, headers) = (response.status(), response.headers().clone());
    let content = to_bytes(response.into_body(), 1024 * 1024).await?;
    Ok(Page {
        status,
        headers,
        text: String::from_utf8(content.to_vec())?,
    })
}

async fn begin(app: &TestApp) -> Result<Value, TestError> {
    let uri = "/api/v1/auth/sso/start";
    let (status, begun) = send_json(&app.router, Method::POST, uri, None, None).await?;
    assert_eq!(status, StatusCode::OK, "{begun}");
    Ok(begun)
}

async fn finish(app: &TestApp, begun: &Value) -> Result<(StatusCode, Value), TestError> {
    let uri = format!("/api/v1/auth/sso/finish?ticket={}", text(begun, "ticket"));
    send_json(&app.router, Method::POST, &uri, None, None).await
}

/// Signs in with a program that is not the browser.
async fn sign_in(
    app: &TestApp,
    provider: &Provider,
    person: Person,
) -> Result<(StatusCode, Value), TestError> {
    let begun = begin(app).await?;
    let back = provider.visit(&text(&begun, "url"), person)?;
    let page = browse(app, Method::GET, &back, &[]).await?;
    if page.status == StatusCode::OK {
        assert!(page.text.contains(&text(&begun, "code")), "{}", page.text);
        let (waiting, _) = finish(app, &begun).await?;
        assert_eq!(waiting, StatusCode::ACCEPTED);
        browse(app, Method::POST, &back, &[]).await?;
    }
    finish(app, &begun).await
}

const AYSE: Person = Person {
    subject: "17",
    email: Some("Ayse@example.com"),
    is_verified: true,
};

#[test]
fn people_sign_in_with_an_account_of_the_provider() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let provider = Provider::start().await?;
        let offer = "/api/v1/auth/sso";
        let (_, offered) = send_json(&app.router, Method::GET, offer, None, None).await?;
        assert_eq!(offered.get("name"), Some(&Value::Null));
        let uri = "/api/v1/auth/sso/settings";
        let set = app.call(Method::PUT, uri, Some(settings(&provider, false)));
        let set = set.await?;
        assert!(!set.to_string().contains("s3cret"));
        assert_eq!(
            text(&set, "redirect_uri"),
            format!("{ADDRESS}/api/v1/auth/sso/callback")
        );
        let (_, offered) = send_json(&app.router, Method::GET, offer, None, None).await?;
        assert_eq!(text(&offered, "name"), "Example");

        // Nobody gets an account without the administrator.
        let (status, refused) = sign_in(&app, &provider, AYSE).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(text(&refused, "error").contains("ayse@example.com"));

        app.user("ayse@example.com", "operator", "prod-core")
            .await?;
        let (status, session) = sign_in(&app, &provider, AYSE).await?;
        assert_eq!(status, StatusCode::OK, "{session}");
        let token = text(&session, "access_token");
        let (status, _) = app
            .send(Method::GET, "/api/v1/workloads", &token, None)
            .await?;
        assert_eq!(status, StatusCode::OK);

        // The address now belongs to somebody else at the provider.
        let other = Person {
            subject: "18",
            ..AYSE
        };
        let (status, _) = sign_in(&app, &provider, other).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // The address has changed, the person has not.
        let renamed = Person {
            email: Some("ayse.new@example.com"),
            ..AYSE
        };
        let (status, session) = sign_in(&app, &provider, renamed).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            session.pointer("/user/username"),
            Some(&Value::from("ayse@example.com"))
        );
        for person in [
            Person {
                email: Some("ayse@evil.com"),
                ..AYSE
            },
            Person {
                is_verified: false,
                ..AYSE
            },
            Person {
                email: None,
                ..AYSE
            },
        ] {
            let (status, _) = sign_in(&app, &provider, person).await?;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }
        app.post("/api/v1/auth/users/ayse@example.com/disable", &app.admin)
            .await?;
        let (status, _) = sign_in(&app, &provider, AYSE).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        app.call(Method::DELETE, uri, None).await?;
        let start = "/api/v1/auth/sso/start";
        let (status, _) = send_json(&app.router, Method::POST, start, None, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        Ok(())
    })
}

#[test]
fn proofs_are_used_once_and_have_to_be_genuine() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let provider = Provider::start().await?;
        let uri = "/api/v1/auth/sso/settings";
        app.call(Method::PUT, uri, Some(settings(&provider, true)))
            .await?;

        let begun = begin(&app).await?;
        let back = provider.visit(&text(&begun, "url"), AYSE)?;
        // Nobody can skip the comparison of the codes, or what comes before it.
        let early = browse(&app, Method::POST, &back, &[]).await?;
        assert_eq!(early.status, StatusCode::FORBIDDEN);
        let turkish = [(header::ACCEPT_LANGUAGE, "tr-TR,tr;q=0.9")];
        let page = browse(&app, Method::GET, &back, &turkish).await?;
        assert!(page.text.contains("lang=\"tr\""), "{}", page.text);
        let policy = page.headers.get(header::CONTENT_SECURITY_POLICY);
        assert!(policy.is_some_and(|p| p.as_bytes().starts_with(b"default-src 'none'")));
        let again = browse(&app, Method::GET, &back, &[]).await?;
        assert_eq!(again.status, StatusCode::FORBIDDEN);
        let (status, _) = finish(&app, &begun).await?;
        assert_eq!(status, StatusCode::ACCEPTED);
        // What is in the address of the page is not enough to get the token.
        let ticket = text(&begun, "ticket");
        let node = ticket.split_once('.').map(|(_, node)| node);
        let guess = format!(
            "{}{}.{}",
            ticket.get(..32).unwrap_or_default(),
            "0".repeat(64),
            node.unwrap_or_default()
        );
        let guess = json_obj([("ticket", Value::from(guess))]);
        assert_eq!(finish(&app, &guess).await?.0, StatusCode::NOT_FOUND);
        browse(&app, Method::POST, &back, &[]).await?;
        let (status, session) = finish(&app, &begun).await?;
        assert_eq!(status, StatusCode::OK, "{session}");
        assert_eq!(
            session.pointer("/user/role"),
            Some(&Value::from("read_only"))
        );
        assert_eq!(finish(&app, &begun).await?.0, StatusCode::NOT_FOUND);
        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "user.create", "succeeded"));

        provider.change(|desk| desk.is_forged = true);
        let (status, refused) = sign_in(&app, &provider, AYSE).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(text(&refused, "error").contains("not valid"), "{refused}");
        provider.change(|desk| {
            desk.is_forged = false;
            desk.audience = "another-program".to_owned();
        });
        assert_eq!(
            sign_in(&app, &provider, AYSE).await?.0,
            StatusCode::FORBIDDEN
        );
        provider.change(|desk| desk.audience = "whiter".to_owned());
        // The proof was made for another sign-in.
        let begun = begin(&app).await?;
        let back = provider.visit(&text(&begun, "url"), AYSE)?;
        provider.change(|desk| desk.nonce = "0".repeat(64));
        browse(&app, Method::GET, &back, &[]).await?;
        assert_eq!(finish(&app, &begun).await?.0, StatusCode::FORBIDDEN);
        assert_eq!(sign_in(&app, &provider, AYSE).await?.0, StatusCode::OK);

        let mut changed = settings(&provider, false);
        if let Some(changed) = changed.as_object_mut() {
            changed.insert("issuer".to_owned(), Value::from("http://127.0.0.1:1"));
        }
        let refused = app.call(Method::PUT, uri, Some(changed)).await;
        assert!(refused.is_err_and(|err| err.starts_with("503")));
        Ok(())
    })
}

#[test]
fn the_page_needs_no_code_and_accounts_can_be_connected() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let provider = Provider::start().await?;
        let uri = "/api/v1/auth/sso/settings";
        app.call(Method::PUT, uri, Some(settings(&provider, false)))
            .await?;

        // The administrator connects their account while they are signed in.
        let links = "/api/v1/auth/sso/links";
        let begun = app.call(Method::POST, links, None).await?;
        let back = provider.visit(&text(&begun, "url"), AYSE)?;
        let page = browse(&app, Method::GET, &back, &[]).await?;
        assert!(page.text.contains("admin"), "{}", page.text);
        browse(&app, Method::POST, &back, &[]).await?;
        let (status, connected) = finish(&app, &begun).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(text(&connected, "status"), "connected");

        let origin = [(header::ORIGIN, ADDRESS)];
        let start = "/api/v1/auth/sso/start";
        let page = browse(&app, Method::POST, start, &origin).await?;
        let cookie = page.headers.get(header::SET_COOKIE);
        let cookie = cookie.ok_or("no cookie")?.to_str()?.to_owned();
        for part in ["HttpOnly", "Secure", "SameSite=Lax"] {
            assert!(cookie.contains(part), "{cookie}");
        }
        let begun: Value = serde_json::from_str(&page.text)?;
        assert_eq!(begun.get("code"), Some(&Value::Null));
        let back = provider.visit(&text(&begun, "url"), AYSE)?;
        // A link somebody else has sent.
        let stranger = browse(&app, Method::GET, &back, &[]).await?;
        assert_eq!(stranger.status, StatusCode::FORBIDDEN);
        let cookie = cookie.split(';').next().unwrap_or_default().to_owned();
        let cookies = format!("theme=dark; {cookie}");
        let page = browse(&app, Method::GET, &back, &[(header::COOKIE, &cookies)]).await?;
        assert_eq!(page.status, StatusCode::SEE_OTHER);
        let (status, session) = finish(&app, &begun).await?;
        assert_eq!(status, StatusCode::OK, "{session}");
        assert_eq!(
            session.pointer("/user/username"),
            Some(&Value::from("admin"))
        );

        // Somebody else cannot connect the same account, nor see it.
        let other = app.user("mehmet", "operator", "prod-core").await?;
        let (_, begun) = app.send(Method::POST, links, &other, None).await?;
        let back = provider.visit(&text(&begun, "url"), AYSE)?;
        browse(&app, Method::GET, &back, &[]).await?;
        browse(&app, Method::POST, &back, &[]).await?;
        assert_eq!(finish(&app, &begun).await?.0, StatusCode::FORBIDDEN);
        let (_, seen) = app.send(Method::GET, links, &other, None).await?;
        assert_eq!(seen, Value::Array(Vec::new()));
        let all = app.call(Method::GET, links, None).await?;
        let id = text(all.pointer("/0").ok_or("no connection")?, "id");
        let link = format!("{links}/{id}");
        let (status, _) = app.send(Method::DELETE, &link, &other, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        app.call(Method::DELETE, &link, None).await?;
        assert_eq!(
            sign_in(&app, &provider, AYSE).await?.0,
            StatusCode::FORBIDDEN
        );
        Ok(())
    })
}
