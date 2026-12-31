//! Logging in with a passkey instead of a password.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tower::ServiceExt;

use crate::support::{
    ADMIN_PASSWORD, TestApp, TestError, TestResult, USER_PASSWORD, has_event, json_obj, run_async,
    test_config, text,
};

const PAGE: &str = "https://whiter.example:8443";
const HOST: &str = "whiter.example";
const PASSKEYS: &str = "/api/v1/auth/passkeys";
const NEW_OPTIONS: &str = "/api/v1/auth/passkeys/options";
const LOGIN_OPTIONS: &str = "/api/v1/auth/passkey/options";
const LOGIN: &str = "/api/v1/auth/passkey";
/// How the public key of this kind starts in the form browsers hand over.
const P256_START: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];
const PRESENT_AND_VERIFIED: u8 = 0x05;
const NEW_CREDENTIAL: u8 = 0x40;

fn encoded(bytes: &[u8]) -> Value {
    Value::from(URL_SAFE_NO_PAD.encode(bytes))
}

/// A request as a browser sends it from a page.
async fn send(
    router: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    page: Option<&str>,
    body: Option<Value>,
) -> Result<(StatusCode, Value), TestError> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(page) = page {
        builder = builder.header(header::ORIGIN, page);
    }
    let request = match body {
        Some(value) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&value)?))?,
        None => builder.body(Body::empty())?,
    };
    let response = router.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

/// Stands in for a fingerprint reader or a security key.
struct Authenticator {
    random: SystemRandom,
    key: EcdsaKeyPair,
    credential: Vec<u8>,
    signed: u32,
    /// What it claims to have checked.
    flags: u8,
}

impl Authenticator {
    fn new(credential: &[u8]) -> Result<Self, TestError> {
        let random = SystemRandom::new();
        let algorithm = &ECDSA_P256_SHA256_ASN1_SIGNING;
        let made = EcdsaKeyPair::generate_pkcs8(algorithm, &random);
        let document = made.map_err(|_| "no key could be made")?;
        let key = EcdsaKeyPair::from_pkcs8(algorithm, document.as_ref(), &random);
        Ok(Self {
            key: key.map_err(|_| "the key could not be read")?,
            random,
            credential: credential.to_vec(),
            signed: 0,
            flags: PRESENT_AND_VERIFIED,
        })
    }

    fn client_data(kind: &str, challenge: &str, page: &str) -> Result<Vec<u8>, TestError> {
        let data = json_obj([
            ("type", Value::from(kind)),
            ("challenge", Value::from(challenge)),
            ("origin", Value::from(page)),
            ("crossOrigin", Value::from(false)),
        ]);
        Ok(serde_json::to_vec(&data)?)
    }

    fn data(&self, host: &str, flags: u8) -> Vec<u8> {
        let mut data = Sha256::digest(host.as_bytes()).to_vec();
        data.push(flags);
        data.extend(self.signed.to_be_bytes());
        data
    }

    /// What a browser hands over after it has made a passkey.
    fn made(
        &self,
        name: &str,
        challenge: &str,
        page: &str,
        host: &str,
    ) -> Result<Value, TestError> {
        let mut data = self.data(host, self.flags | NEW_CREDENTIAL);
        data.extend([0u8; 16]);
        data.extend(u16::try_from(self.credential.len())?.to_be_bytes());
        data.extend(&self.credential);
        // The key follows in another form. Nobody reads it there.
        data.extend([0xa5, 0x01, 0x02]);
        let public_key = [&P256_START[..], self.key.public_key().as_ref()].concat();
        Ok(json_obj([
            ("name", Value::from(name)),
            (
                "client_data",
                encoded(&Self::client_data("webauthn.create", challenge, page)?),
            ),
            ("authenticator_data", encoded(&data)),
            ("public_key", encoded(&public_key)),
            ("algorithm", Value::from(-7)),
        ]))
    }

    /// What a browser hands over after somebody has used the passkey.
    fn answer(&mut self, challenge: &str, page: &str, host: &str) -> Result<Value, TestError> {
        self.signed += 1;
        let client_data = Self::client_data("webauthn.get", challenge, page)?;
        let data = self.data(host, self.flags);
        let message = [data.as_slice(), Sha256::digest(&client_data).as_slice()].concat();
        let signature = self.key.sign(&self.random, &message);
        let signature = signature.map_err(|_| "nothing could be signed")?;
        Ok(json_obj([
            ("id", encoded(&self.credential)),
            ("client_data", encoded(&client_data)),
            ("authenticator_data", encoded(&data)),
            ("signature", encoded(signature.as_ref())),
        ]))
    }
}

/// Asks for a challenge to add a passkey with.
async fn question(app: &TestApp, token: &str, password: &str) -> Result<Value, TestError> {
    let body = Some(json_obj([("password", Value::from(password))]));
    let sent = send(
        &app.router,
        Method::POST,
        NEW_OPTIONS,
        Some(token),
        Some(PAGE),
        body,
    );
    let (status, options) = sent.await?;
    assert_eq!(status, StatusCode::OK, "{options}");
    Ok(options)
}

/// Gives the account of `token` a passkey, and returns its id.
async fn add(
    app: &TestApp,
    token: &str,
    password: &str,
    authenticator: &Authenticator,
) -> Result<String, TestError> {
    let options = question(app, token, password).await?;
    let made = authenticator.made("laptop", &text(&options, "challenge"), PAGE, HOST)?;
    let sent = send(
        &app.router,
        Method::POST,
        PASSKEYS,
        Some(token),
        Some(PAGE),
        Some(made),
    );
    let (status, created) = sent.await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    Ok(text(&created, "id"))
}

/// Tries to log in with the passkey of `authenticator`.
async fn log_in(
    app: &TestApp,
    authenticator: &mut Authenticator,
) -> Result<(StatusCode, Value), TestError> {
    let router = &app.router;
    let (status, options) =
        send(router, Method::POST, LOGIN_OPTIONS, None, Some(PAGE), None).await?;
    assert_eq!(status, StatusCode::OK, "{options}");
    assert_eq!(text(&options, "host"), HOST);
    let answer = authenticator.answer(&text(&options, "challenge"), PAGE, HOST)?;
    send(router, Method::POST, LOGIN, None, Some(PAGE), Some(answer)).await
}

#[test]
fn somebody_logs_in_with_their_passkey() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let router = &app.router;
        let admin = Some(app.admin.as_str());
        let mut authenticator = Authenticator::new(b"credential-of-the-laptop")?;

        // Only with the password, and only on a page with a name.
        let wrong = Some(json_obj([("password", Value::from("not-the-password"))]));
        let sent = send(router, Method::POST, NEW_OPTIONS, admin, Some(PAGE), wrong);
        assert_eq!(sent.await?.0, StatusCode::UNAUTHORIZED);
        let password = || Some(json_obj([("password", Value::from(ADMIN_PASSWORD))]));
        let by_address = Some("https://192.0.2.10:8443");
        let sent = send(
            router,
            Method::POST,
            NEW_OPTIONS,
            admin,
            by_address,
            password(),
        );
        let (status, refusal) = sent.await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
        assert!(text(&refusal, "error").contains("IP address"), "{refusal}");
        let sent = send(router, Method::POST, LOGIN_OPTIONS, None, by_address, None);
        assert_eq!(sent.await?.0, StatusCode::BAD_REQUEST);

        let id = add(&app, &app.admin, ADMIN_PASSWORD, &authenticator).await?;
        let (_, listed) = send(router, Method::GET, PASSKEYS, admin, None, None).await?;
        let listed = listed.as_array().ok_or("no list")?;
        assert_eq!(listed.len(), 1);
        let only = listed.first().ok_or("empty")?;
        assert_eq!(
            (text(only, "name"), text(only, "host")),
            ("laptop".to_owned(), HOST.to_owned())
        );
        assert!(only.get("public_key").is_none() && only.get("credential").is_none());
        // The authenticator is told not to make a second passkey of the account.
        let options = question(&app, &app.admin, ADMIN_PASSWORD).await?;
        let excluded = options.get("exclude").and_then(Value::as_array);
        assert_eq!(excluded.map(Vec::len), Some(1), "{options}");

        let (status, session) = log_in(&app, &mut authenticator).await?;
        assert_eq!(status, StatusCode::OK, "{session}");
        let token = text(&session, "access_token");
        let (status, own) = send(router, Method::GET, PASSKEYS, Some(&token), None, None).await?;
        assert_eq!(status, StatusCode::OK, "{own}");
        let used = own
            .as_array()
            .and_then(|all| all.first())
            .ok_or("no passkey")?;
        assert!(
            used.get("last_used_utc").is_some_and(Value::is_string),
            "{used}"
        );

        // An answer counts once.
        let (_, options) =
            send(router, Method::POST, LOGIN_OPTIONS, None, Some(PAGE), None).await?;
        let answer = authenticator.answer(&text(&options, "challenge"), PAGE, HOST)?;
        let sent = send(
            router,
            Method::POST,
            LOGIN,
            None,
            Some(PAGE),
            Some(answer.clone()),
        );
        assert_eq!(sent.await?.0, StatusCode::OK);
        let sent = send(router, Method::POST, LOGIN, None, Some(PAGE), Some(answer));
        assert_eq!(sent.await?.0, StatusCode::UNAUTHORIZED);

        // A copy of the passkey has not counted as far as the original.
        authenticator.signed = 0;
        let (status, refusal) = log_in(&app, &mut authenticator).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{refusal}");
        authenticator.signed = 10;
        assert_eq!(log_in(&app, &mut authenticator).await?.0, StatusCode::OK);

        // Nobody was asked who they are.
        authenticator.flags = 0x01;
        assert_eq!(
            log_in(&app, &mut authenticator).await?.0,
            StatusCode::UNAUTHORIZED
        );
        authenticator.flags = PRESENT_AND_VERIFIED;

        // Somebody else with the same credential but another key.
        let mut stranger = Authenticator::new(b"credential-of-the-laptop")?;
        stranger.signed = 100;
        assert_eq!(
            log_in(&app, &mut stranger).await?.0,
            StatusCode::UNAUTHORIZED
        );
        let mut unknown = Authenticator::new(b"credential-nobody-knows")?;
        assert_eq!(
            log_in(&app, &mut unknown).await?.0,
            StatusCode::UNAUTHORIZED
        );

        // An answer made for another page.
        let (_, options) =
            send(router, Method::POST, LOGIN_OPTIONS, None, Some(PAGE), None).await?;
        let challenge = text(&options, "challenge");
        let elsewhere = authenticator.answer(&challenge, "https://evil.example", "evil.example")?;
        let sent = send(
            router,
            Method::POST,
            LOGIN,
            None,
            Some(PAGE),
            Some(elsewhere),
        );
        assert_eq!(sent.await?.0, StatusCode::UNAUTHORIZED);

        let uri = format!("{PASSKEYS}/{id}");
        let (status, body) = send(router, Method::DELETE, &uri, admin, None, None).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            log_in(&app, &mut authenticator).await?.0,
            StatusCode::UNAUTHORIZED
        );

        let trail = app.audit_trail().await?;
        assert!(
            has_event(&trail, "passkey.create", "succeeded"),
            "{trail:?}"
        );
        assert!(
            has_event(&trail, "passkey.delete", "succeeded"),
            "{trail:?}"
        );
        Ok(())
    })
}

#[test]
fn a_passkey_belongs_to_one_account() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let router = &app.router;
        let admin = Some(app.admin.as_str());
        let operator = app.user("olive", "operator", "prod-core").await?;
        let mut authenticator = Authenticator::new(b"credential-of-olive")?;

        // A challenge of one account does not make a passkey for another.
        let options = question(&app, &operator, USER_PASSWORD).await?;
        let made = authenticator.made("phone", &text(&options, "challenge"), PAGE, HOST)?;
        let sent = send(
            router,
            Method::POST,
            PASSKEYS,
            admin,
            Some(PAGE),
            Some(made.clone()),
        );
        assert_eq!(sent.await?.0, StatusCode::BAD_REQUEST);
        // And it was used up by that.
        let sent = send(
            router,
            Method::POST,
            PASSKEYS,
            Some(&operator),
            Some(PAGE),
            Some(made),
        );
        assert_eq!(sent.await?.0, StatusCode::BAD_REQUEST);
        // Neither does a challenge for logging in.
        let (_, options) =
            send(router, Method::POST, LOGIN_OPTIONS, None, Some(PAGE), None).await?;
        let made = authenticator.made("phone", &text(&options, "challenge"), PAGE, HOST)?;
        let sent = send(
            router,
            Method::POST,
            PASSKEYS,
            Some(&operator),
            Some(PAGE),
            Some(made),
        );
        assert_eq!(sent.await?.0, StatusCode::BAD_REQUEST);

        let id = add(&app, &operator, USER_PASSWORD, &authenticator).await?;
        let (status, session) = log_in(&app, &mut authenticator).await?;
        assert_eq!(status, StatusCode::OK, "{session}");
        let user = session.get("user").ok_or("no user")?;
        assert_eq!(text(user, "username"), "olive");

        // Others neither see it nor can they delete it. Programs cannot add any.
        let (_, listed) = send(router, Method::GET, PASSKEYS, admin, None, None).await?;
        assert_eq!(listed.as_array().map(Vec::len), Some(0), "{listed}");
        let uri = format!("{PASSKEYS}/{id}");
        let sent = send(router, Method::DELETE, &uri, admin, None, None);
        assert_eq!(sent.await?.0, StatusCode::NOT_FOUND);
        let token = Some(json_obj([
            ("name", Value::from("script")),
            ("scope", Value::from("admin")),
        ]));
        let created = app.call(Method::POST, "/api/v1/auth/tokens", token).await?;
        let program = text(&created, "token");
        let password = Some(json_obj([("password", Value::from(ADMIN_PASSWORD))]));
        let sent = send(
            router,
            Method::POST,
            NEW_OPTIONS,
            Some(&program),
            Some(PAGE),
            password,
        );
        assert_eq!(sent.await?.0, StatusCode::FORBIDDEN);

        // A disabled account does not get in, whatever it holds.
        app.call(Method::POST, "/api/v1/auth/users/olive/disable", None)
            .await?;
        assert_eq!(
            log_in(&app, &mut authenticator).await?.0,
            StatusCode::UNAUTHORIZED
        );
        Ok(())
    })
}

#[test]
fn passkeys_go_with_a_lost_second_factor() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let operator = app.user("olive", "operator", "prod-core").await?;
        let mut authenticator = Authenticator::new(b"credential-of-olive")?;
        add(&app, &operator, USER_PASSWORD, &authenticator).await?;

        let reset = |forget: bool| {
            Some(json_obj([
                ("password", Value::from("a-password-for-once")),
                ("forget_second_factor", Value::from(forget)),
            ]))
        };
        let uri = "/api/v1/auth/users/olive/reset";
        app.call(Method::POST, uri, reset(false)).await?;
        assert_eq!(log_in(&app, &mut authenticator).await?.0, StatusCode::OK);
        app.call(Method::POST, uri, reset(true)).await?;
        assert_eq!(
            log_in(&app, &mut authenticator).await?.0,
            StatusCode::UNAUTHORIZED
        );
        Ok(())
    })
}
