//! Passkeys: logging in to the web interface with a fingerprint, a face, or a security key
//! instead of a password.
//!
//! A passkey belongs to one account and to the name under which the browser reached the host.
//! Browsers only offer passkeys on pages that have a name and a certificate they trust, so
//! passkeys do not work by IP address. Nobody vouches for the authenticator: the public key is
//! stored as the browser handed it over, while the person was logged in and had just given their
//! password.

use std::net::IpAddr;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use rand::RngCore;
use rand::rngs::OsRng;
use reqwest::Url;
use ring::signature::{self, UnparsedPublicKey, VerificationAlgorithm};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use whiter_core::{Record, Records, UserAccount};
use zeroize::Zeroizing;

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::cluster::done;
use crate::error::ApiError;
use crate::handlers::accounts::{LoginResponse, verify_current_password};
use crate::request::RequestMeta;
use crate::runtime::LoginKey;

const CHALLENGE_BYTES: usize = 32;
/// Challenges that wait for an answer, from one address and from everyone.
const MAX_WAITING_PER_CLIENT: usize = 16;
const MAX_WAITING: usize = 4096;
const MAX_PER_ACCOUNT: usize = 10;
const MAX_NAME_CHARS: usize = 64;
const MAX_CREDENTIAL_BYTES: usize = 1023;
/// Somebody touched the authenticator.
const FLAG_PRESENT: u8 = 0x01;
/// The authenticator has checked who it was, with a fingerprint, a face, or a PIN.
const FLAG_VERIFIED: u8 = 0x04;
/// The data holds a new credential.
const FLAG_NEW_CREDENTIAL: u8 = 0x40;
const AUDITED_UNKNOWN: &str = "(passkey)";

/// How an authenticator signs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Algorithm {
    Es256,
    Ed25519,
    Rs256,
}

impl Algorithm {
    /// The numbers browsers know them by, most wanted first.
    const OFFERED: [i32; 3] = [-8, -7, -257];

    fn from_number(number: i32) -> Option<Self> {
        match number {
            -7 => Some(Self::Es256),
            -8 => Some(Self::Ed25519),
            -257 => Some(Self::Rs256),
            _ => None,
        }
    }

    /// What names the algorithm in a public key as browsers hand it over.
    fn identifier(self) -> &'static [u8] {
        match self {
            Self::Es256 => &[
                0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48,
                0xce, 0x3d, 0x03, 0x01, 0x07,
            ],
            Self::Ed25519 => &[0x06, 0x03, 0x2b, 0x65, 0x70],
            Self::Rs256 => &[
                0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
            ],
        }
    }

    fn fits(self, key: &[u8]) -> bool {
        match self {
            Self::Es256 => key.len() == 65 && key.first() == Some(&0x04),
            Self::Ed25519 => key.len() == 32,
            Self::Rs256 => (256..=1100).contains(&key.len()),
        }
    }

    fn verifier(self) -> &'static dyn VerificationAlgorithm {
        match self {
            Self::Es256 => &signature::ECDSA_P256_SHA256_ASN1,
            Self::Ed25519 => &signature::ED25519,
            Self::Rs256 => &signature::RSA_PKCS1_2048_8192_SHA256,
        }
    }
}

/// Splits one DER element with this tag off the front. Returns its content and what follows.
fn der(tag: u8, input: &[u8]) -> Option<(&[u8], &[u8])> {
    let (&found, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    if found != tag {
        return None;
    }
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let (bytes, rest) = rest.split_at_checked(usize::from(first & 0x7f))?;
        if bytes.is_empty() || bytes.len() > 2 {
            return None;
        }
        let length = bytes
            .iter()
            .fold(0usize, |sum, byte| (sum << 8) | usize::from(*byte));
        (length, rest)
    };
    rest.split_at_checked(length)
}

/// The key inside a `SubjectPublicKeyInfo`, in the form the verifier takes.
fn key_of(algorithm: Algorithm, public_key: &[u8]) -> Option<&[u8]> {
    let (whole, after) = der(0x30, public_key)?;
    let (identifier, rest) = der(0x30, whole)?;
    let (bits, end) = der(0x03, rest)?;
    let (&unused_bits, key) = bits.split_first()?;
    let is_whole = after.is_empty() && end.is_empty() && unused_bits == 0;
    (is_whole && identifier == algorithm.identifier() && algorithm.fits(key)).then_some(key)
}

/// What an authenticator says about itself with every answer.
struct AuthenticatorData<'a> {
    host_sha256: &'a [u8],
    flags: u8,
    sign_count: u32,
    /// Only with [`FLAG_NEW_CREDENTIAL`].
    credential: Option<&'a [u8]>,
}

impl<'a> AuthenticatorData<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        let (host_sha256, rest) = data.split_at_checked(32)?;
        let (&flags, rest) = rest.split_first()?;
        let (count, rest) = rest.split_first_chunk::<4>()?;
        let credential = if flags & FLAG_NEW_CREDENTIAL == 0 {
            None
        } else {
            // The model of the authenticator comes first. Nobody vouches for it here.
            let (_model, rest) = rest.split_at_checked(16)?;
            let (length, rest) = rest.split_first_chunk::<2>()?;
            let (id, _key) = rest.split_at_checked(usize::from(u16::from_be_bytes(*length)))?;
            Some(id)
        };
        Some(Self {
            host_sha256,
            flags,
            sign_count: u32::from_be_bytes(*count),
            credential,
        })
    }

    fn has(&self, flags: u8) -> bool {
        self.flags & flags == flags
    }
}

/// What the browser adds to an answer, and the authenticator signs with it.
#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    #[serde(default, rename = "crossOrigin")]
    cross_origin: bool,
}

/// A question to an authenticator that has not been answered yet.
#[derive(Clone)]
pub(crate) struct Challenge {
    /// The page that asked.
    origin: String,
    /// The name of the host in it.
    host: String,
    /// The account that adds a passkey. `None` for a login.
    username: Option<String>,
    client: Option<IpAddr>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Passkey {
    /// SHA-256 of the credential, as hexadecimal digits.
    id: String,
    /// What the authenticator knows the passkey by, as base64url.
    credential: String,
    username: String,
    name: String,
    /// The passkey only works when the browser has reached the host under this name.
    host: String,
    algorithm: Algorithm,
    /// As base64url.
    public_key: String,
    /// How often the authenticator says it has signed. Stays 0 for those that do not count.
    sign_count: u32,
    created_utc: DateTime<Utc>,
    #[serde(default)]
    last_used_utc: Option<DateTime<Utc>>,
}

impl Record for Passkey {
    const KIND: &'static str = "passkey";

    fn key(&self) -> String {
        self.id.clone()
    }
}

#[derive(Serialize)]
pub(crate) struct PasskeyView {
    id: String,
    name: String,
    host: String,
    created_utc: DateTime<Utc>,
    last_used_utc: Option<DateTime<Utc>>,
}

impl From<Passkey> for PasskeyView {
    fn from(passkey: Passkey) -> Self {
        Self {
            id: passkey.id,
            name: passkey.name,
            host: passkey.host,
            created_utc: passkey.created_utc,
            last_used_utc: passkey.last_used_utc,
        }
    }
}

fn refused() -> ApiError {
    ApiError::Unauthorized("this passkey was not accepted".to_owned())
}

fn malformed() -> ApiError {
    ApiError::BadRequest("this is not the answer of a passkey".to_owned())
}

fn decoded(text: &str) -> Result<Vec<u8>, ApiError> {
    URL_SAFE_NO_PAD.decode(text).map_err(|_| malformed())
}

fn id_of(credential: &[u8]) -> String {
    hex::encode(Sha256::digest(credential))
}

/// The page that asks, and the name of the host in it.
fn page(headers: &HeaderMap) -> Result<(String, String), ApiError> {
    let origin = headers.get(header::ORIGIN);
    let origin = origin.and_then(|value| value.to_str().ok());
    let origin = origin.and_then(|text| Url::parse(text).ok());
    let named = origin
        .filter(|url| url.scheme() == "https")
        .and_then(|url| {
            let host = url.domain()?.to_ascii_lowercase();
            Some((url.origin().ascii_serialization(), host))
        });
    named.ok_or_else(|| {
        ApiError::BadRequest(
            "passkeys need a browser that has opened the web interface under a name, with a \
             certificate it trusts, and not by IP address"
                .to_owned(),
        )
    })
}

/// Checks what every answer has to contain, and returns the question it answers.
fn answered(
    state: &AppState,
    kind: &str,
    client_data: &[u8],
    authenticator: &AuthenticatorData<'_>,
    flags: u8,
) -> Result<Challenge, ApiError> {
    let client: ClientData = serde_json::from_slice(client_data).map_err(|_| malformed())?;
    // Whoever takes it is the only one, so no answer can be used twice.
    let challenges = &state.runtime.passkey_challenges;
    let challenge = challenges.take(&client.challenge).ok_or_else(refused)?;
    let host_sha256 = Sha256::digest(challenge.host.as_bytes());
    let is_right = client.kind == kind
        && client.origin == challenge.origin
        && !client.cross_origin
        && authenticator.host_sha256 == host_sha256.as_slice()
        && authenticator.has(flags);
    is_right.then_some(challenge).ok_or_else(refused)
}

impl AppState {
    fn ask(&self, challenge: Challenge) -> Result<String, ApiError> {
        let challenges = &self.runtime.passkey_challenges;
        let client = challenge.client;
        let from_client = challenges.count(|waiting| waiting.client == client);
        if from_client >= MAX_WAITING_PER_CLIENT || challenges.count(|_| true) >= MAX_WAITING {
            return Err(ApiError::TooManyRequests {
                retry_after_secs: 60,
            });
        }
        let mut bytes = [0u8; CHALLENGE_BYTES];
        OsRng.fill_bytes(&mut bytes);
        let text = URL_SAFE_NO_PAD.encode(bytes);
        challenges.insert(text.clone(), challenge);
        Ok(text)
    }

    fn passkeys_of(&self, username: &str) -> Result<Vec<Passkey>, ApiError> {
        let mut passkeys: Vec<Passkey> = self.store.records()?;
        passkeys.retain(|passkey| passkey.username == username);
        passkeys.sort_by_key(|passkey| passkey.created_utc);
        Ok(passkeys)
    }

    /// For people who have lost what held their passkeys.
    pub(crate) fn forget_passkeys(&self, username: &str) -> Result<(), ApiError> {
        for passkey in self.passkeys_of(username)? {
            self.store.delete_record::<Passkey>(&passkey.id)?;
        }
        Ok(())
    }

    /// Finds out whose passkey has answered. `Err` holds the name for the audit log as well.
    fn passkey_owner(&self, answer: &Assertion) -> Result<UserAccount, (String, ApiError)> {
        let unknown = |err: ApiError| (AUDITED_UNKNOWN.to_owned(), err);
        let client_data = decoded(&answer.client_data).map_err(unknown)?;
        let data = decoded(&answer.authenticator_data).map_err(unknown)?;
        let signature = decoded(&answer.signature).map_err(unknown)?;
        let credential = decoded(&answer.id).map_err(unknown)?;
        let authenticator = AuthenticatorData::parse(&data).ok_or_else(|| unknown(malformed()))?;
        let flags = FLAG_PRESENT | FLAG_VERIFIED;
        let challenge = answered(self, "webauthn.get", &client_data, &authenticator, flags);
        let challenge = challenge.map_err(unknown)?;
        let id = id_of(&credential);
        let known = self.store.record::<Passkey>(&id);
        let known = known.map_err(|err| unknown(err.into()))?;
        let passkey = known.ok_or_else(|| unknown(refused()))?;
        let named = |err: ApiError| (passkey.username.clone(), err);

        let key = decoded(&passkey.public_key).map_err(named)?;
        let signed = [data.as_slice(), Sha256::digest(&client_data).as_slice()].concat();
        let key = UnparsedPublicKey::new(passkey.algorithm.verifier(), key);
        let is_theirs = challenge.username.is_none()
            && challenge.host == passkey.host
            && key.verify(&signed, &signature).is_ok();
        if !is_theirs {
            return Err(named(refused()));
        }
        // A counter that does not grow means that somebody has made a copy of the passkey.
        let count = authenticator.sign_count;
        let used = self.store.change_record(&id, |stored: &mut Passkey| {
            if count <= stored.sign_count && (count, stored.sign_count) != (0, 0) {
                return Err(whiter_core::CoreError::Conflict("copied".to_owned()));
            }
            stored.sign_count = count;
            stored.last_used_utc = Some(Utc::now());
            Ok(())
        });
        used.map_err(|_| named(refused()))?;
        let user = self.store.get_user(&passkey.username);
        let user = user.map_err(|err| named(err.into()))?;
        user.filter(|user| !user.disabled)
            .ok_or_else(|| named(refused()))
    }
}

#[derive(Serialize)]
pub(crate) struct LoginOptions {
    challenge: String,
    host: String,
}

/// Anybody may ask. The answer is only worth something with a passkey of this host.
pub(crate) async fn login_options(
    State(state): State<AppState>,
    request: RequestMeta,
    headers: HeaderMap,
) -> Result<Json<LoginOptions>, ApiError> {
    let (origin, host) = page(&headers)?;
    let challenge = state.ask(Challenge {
        origin,
        host: host.clone(),
        username: None,
        client: request.client.map(|addr| addr.ip()),
    })?;
    Ok(Json(LoginOptions { challenge, host }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Assertion {
    /// The credential, as base64url like everything else here.
    id: String,
    client_data: String,
    authenticator_data: String,
    signature: String,
}

/// Lets in the owner of the passkey that has signed the challenge. A passkey that checks who
/// holds it counts as two factors, so no code is asked for.
pub(crate) async fn login(
    State(state): State<AppState>,
    request: RequestMeta,
    Json(answer): Json<Assertion>,
) -> Result<Json<LoginResponse>, ApiError> {
    let key = LoginKey::new(request.client.map(|addr| addr.ip()), None);
    let limiter = &state.runtime.login_limiter;
    limiter
        .begin(&key)
        .inspect_err(|_| state.runtime.counters.auth_failure())?;
    match state.passkey_owner(&answer) {
        Ok(user) => {
            limiter.reset(&key);
            state.audit_login(&user.username, &request, false, true)?;
            Ok(Json(LoginResponse::new(&state, &user)?))
        }
        Err((name, refusal)) => {
            state.runtime.counters.auth_failure();
            state.audit_login(&name, &request, false, false)?;
            Err(refusal)
        }
    }
}

/// The passkeys of the account that asks.
pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<PasskeyView>>, ApiError> {
    let passkeys = state.passkeys_of(&auth.username)?;
    Ok(Json(passkeys.into_iter().map(PasskeyView::from).collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewPasskeyQuestion {
    /// Somebody who finds an open session must not be able to add their own passkey.
    password: Zeroizing<String>,
}

#[derive(Serialize)]
pub(crate) struct NewPasskeyOptions {
    challenge: String,
    host: String,
    /// The same for every passkey of the account, so that an authenticator keeps one of them.
    user_id: String,
    username: String,
    algorithms: [i32; 3],
    /// Authenticators that hold one of these already have a passkey of the account.
    exclude: Vec<String>,
}

pub(crate) async fn new_options(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Json(req): Json<NewPasskeyQuestion>,
) -> Result<Json<NewPasskeyOptions>, ApiError> {
    auth.require_person()?;
    let (origin, host) = page(&headers)?;
    verify_current_password(&state, &auth, req.password).await?;
    let known = state.passkeys_of(&auth.username)?;
    if known.len() >= MAX_PER_ACCOUNT {
        return Err(ApiError::Conflict(format!(
            "an account can have up to {MAX_PER_ACCOUNT} passkeys"
        )));
    }
    let challenge = state.ask(Challenge {
        origin,
        host: host.clone(),
        username: Some(auth.username.clone()),
        client: auth.request.client.map(|addr| addr.ip()),
    })?;
    let here = known.into_iter().filter(|passkey| passkey.host == host);
    Ok(Json(NewPasskeyOptions {
        challenge,
        exclude: here.map(|passkey| passkey.credential).collect(),
        host,
        user_id: URL_SAFE_NO_PAD.encode(Sha256::digest(auth.username.as_bytes())),
        username: auth.username.clone(),
        algorithms: Algorithm::OFFERED,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewPasskey {
    name: String,
    client_data: String,
    authenticator_data: String,
    /// As the browser hands it over: a `SubjectPublicKeyInfo`.
    public_key: String,
    algorithm: i32,
}

pub(crate) async fn create(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<NewPasskey>,
) -> Result<(StatusCode, Json<PasskeyView>), ApiError> {
    const ACTION: &str = "passkey.create";
    auth.require_person()?;
    let name = req.name.trim();
    let length = name.chars().count();
    if !(1..=MAX_NAME_CHARS).contains(&length) || name.chars().any(char::is_control) {
        return Err(ApiError::BadRequest(format!(
            "a passkey needs a name of up to {MAX_NAME_CHARS} characters"
        )));
    }
    let client_data = decoded(&req.client_data)?;
    let data = decoded(&req.authenticator_data)?;
    let public_key = decoded(&req.public_key)?;
    let authenticator = AuthenticatorData::parse(&data).ok_or_else(malformed)?;
    let algorithm = Algorithm::from_number(req.algorithm);
    let key = algorithm.and_then(|algorithm| Some((algorithm, key_of(algorithm, &public_key)?)));
    let (algorithm, key) = key
        .ok_or_else(|| ApiError::BadRequest("this kind of passkey is not supported".to_owned()))?;
    let credential = authenticator
        .credential
        .filter(|credential| (1..=MAX_CREDENTIAL_BYTES).contains(&credential.len()));
    let credential = credential.ok_or_else(malformed)?;

    let flags = FLAG_PRESENT | FLAG_VERIFIED | FLAG_NEW_CREDENTIAL;
    let kind = "webauthn.create";
    // Not the answer of a failed login: the session of whoever asks is fine.
    let not_added = || ApiError::BadRequest("the passkey was not accepted, try again".to_owned());
    let challenge = answered(&state, kind, &client_data, &authenticator, flags);
    let challenge = challenge.map_err(|_| not_added())?;
    if challenge.username.as_deref() != Some(auth.username.as_str()) {
        return Err(not_added());
    }
    let passkey = Passkey {
        id: id_of(credential),
        credential: URL_SAFE_NO_PAD.encode(credential),
        username: auth.username.clone(),
        name: name.to_owned(),
        host: challenge.host,
        algorithm,
        public_key: URL_SAFE_NO_PAD.encode(key),
        sign_count: authenticator.sign_count,
        created_utc: Utc::now(),
        last_used_utc: None,
    };
    let target = format!("passkey/{}", passkey.id);
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    let created = if state.passkeys_of(&auth.username)?.len() >= MAX_PER_ACCOUNT {
        Err(ApiError::Conflict(format!(
            "an account can have up to {MAX_PER_ACCOUNT} passkeys"
        )))
    } else {
        state.store.create_record(&passkey).map_err(ApiError::from)
    };
    scope.finish(created)?;
    Ok((StatusCode::CREATED, Json(passkey.into())))
}

pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    const ACTION: &str = "passkey.delete";
    auth.require_person()?;
    let is_id = id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
    let known: Option<Passkey> = match is_id {
        true => state.store.record(&id)?,
        false => None,
    };
    let own = known.filter(|passkey| passkey.username == auth.username);
    let passkey = own.ok_or_else(|| ApiError::NotFound("there is no such passkey".to_owned()))?;
    let target = format!("passkey/{}", passkey.id);
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    let deleted = state.store.delete_record::<Passkey>(&passkey.id);
    scope
        .finish(deleted.map_err(ApiError::from))
        .map(|_| done())
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const P256_POINT: [u8; 65] = [4; 65];

    fn wrapped(identifier: &[u8], key: &[u8]) -> Vec<u8> {
        let element = |tag: u8, content: &[u8]| {
            let mut bytes = vec![tag];
            match u8::try_from(content.len()) {
                Ok(short) if short < 0x80 => bytes.push(short),
                Ok(short) => bytes.extend([0x81, short]),
                Err(_) => {
                    let length = u16::try_from(content.len()).unwrap_or(u16::MAX);
                    bytes.push(0x82);
                    bytes.extend(length.to_be_bytes());
                }
            }
            bytes.extend(content);
            bytes
        };
        let bits = [&[0u8][..], key].concat();
        let inner = [element(0x30, identifier), element(0x03, &bits)].concat();
        element(0x30, &inner)
    }

    #[test]
    fn the_key_is_taken_out_of_what_browsers_hand_over() -> TestResult {
        let es256 = wrapped(Algorithm::Es256.identifier(), &P256_POINT);
        assert_eq!(
            key_of(Algorithm::Es256, &es256),
            Some(P256_POINT.as_slice())
        );
        let ed25519 = wrapped(Algorithm::Ed25519.identifier(), &[7; 32]);
        assert_eq!(
            key_of(Algorithm::Ed25519, &ed25519),
            Some([7; 32].as_slice())
        );
        let rsa = wrapped(Algorithm::Rs256.identifier(), &[1; 270]);
        assert_eq!(key_of(Algorithm::Rs256, &rsa).map(<[u8]>::len), Some(270));

        // A key of another kind than it claims to be.
        assert_eq!(key_of(Algorithm::Ed25519, &es256), None);
        assert_eq!(key_of(Algorithm::Es256, &ed25519), None);
        // Cut off, or with something behind it.
        let cut = es256.get(..es256.len() - 1).ok_or("empty")?;
        assert_eq!(key_of(Algorithm::Es256, cut), None);
        assert_eq!(
            key_of(Algorithm::Es256, &[es256.as_slice(), &[0]].concat()),
            None
        );
        assert_eq!(key_of(Algorithm::Es256, &[]), None);
        Ok(())
    }

    #[test]
    fn the_data_of_an_authenticator_is_read() -> TestResult {
        let mut data = vec![9u8; 32];
        data.push(FLAG_PRESENT | FLAG_VERIFIED);
        data.extend(7u32.to_be_bytes());
        let read = AuthenticatorData::parse(&data).ok_or("not read")?;
        assert_eq!((read.sign_count, read.credential), (7, None));
        assert!(read.has(FLAG_PRESENT | FLAG_VERIFIED));
        assert!(!read.has(FLAG_NEW_CREDENTIAL));

        let mut new = vec![9u8; 32];
        new.push(FLAG_PRESENT | FLAG_NEW_CREDENTIAL);
        new.extend(0u32.to_be_bytes());
        new.extend([0u8; 16]);
        new.extend(3u16.to_be_bytes());
        new.extend([1, 2, 3, 0xa5, 0x01]);
        let read = AuthenticatorData::parse(&new).ok_or("not read")?;
        assert_eq!(read.credential, Some([1u8, 2, 3].as_slice()));

        // A credential that claims to be longer than the data.
        let cut = new.get(..new.len() - 3).ok_or("empty")?;
        assert!(AuthenticatorData::parse(cut).is_none());
        assert!(AuthenticatorData::parse(&[0; 36]).is_none());
        Ok(())
    }

    #[test]
    fn passkeys_need_a_page_with_a_name() {
        let page_of = |origin: &str| {
            let mut headers = HeaderMap::new();
            if let Ok(value) = origin.parse() {
                headers.insert(header::ORIGIN, value);
            }
            page(&headers).ok()
        };
        let named = (
            "https://whiter.example:8443".to_owned(),
            "whiter.example".to_owned(),
        );
        assert_eq!(page_of("https://Whiter.Example:8443"), Some(named));
        assert_eq!(page_of("https://192.0.2.10:8443"), None);
        assert_eq!(page_of("https://[fd00::1]:8443"), None);
        assert_eq!(page_of("http://whiter.example"), None);
        assert_eq!(page_of("null"), None);
        assert!(page(&HeaderMap::new()).is_err());
    }
}
