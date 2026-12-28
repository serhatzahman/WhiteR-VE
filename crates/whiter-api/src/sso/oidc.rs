//! The part of OpenID Connect that a sign-in needs: the authorization code flow with PKCE.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use reqwest::{RequestBuilder, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use super::SsoSettings;

const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_ANSWER_BYTES: usize = 512 * 1024;
/// Clocks are never quite the same.
const LEEWAY_SECS: u64 = 60;
/// Signatures that anybody with the public key can check. The others would accept a token made
/// with the client secret or none at all.
const ALGORITHMS: [Algorithm; 9] = [
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::EdDSA,
];

/// Reasons are meant for people.
type Outcome<T> = Result<T, String>;

/// `https`, or `http` to this computer.
pub(super) fn is_safe(url: &Url) -> bool {
    let is_local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    url.scheme() == "https" || (url.scheme() == "http" && is_local)
}

/// An address of the provider that is safe to use.
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "String")]
struct Endpoint(Url);

impl TryFrom<String> for Endpoint {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let url = Url::parse(&text).ok().filter(is_safe);
        url.map(Self).ok_or("an address has to begin with https://")
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct Provider {
    issuer: String,
    authorization_endpoint: Endpoint,
    token_endpoint: Endpoint,
    jwks_uri: Endpoint,
    #[serde(default)]
    userinfo_endpoint: Option<Endpoint>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Vec<String>,
}

/// What a sign-in has to bring back.
#[derive(Clone)]
pub(super) struct Proof {
    pub(super) nonce: String,
    pub(super) verifier: String,
}

/// Who somebody is according to the provider.
#[derive(Debug, Clone)]
pub(super) struct Identity {
    pub(super) subject: String,
    pub(super) email: Option<String>,
    pub(super) is_email_verified: bool,
}

#[derive(Deserialize)]
struct TokenAnswer {
    id_token: String,
    #[serde(default)]
    access_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Flag {
    Bool(bool),
    /// Some providers write it like this.
    Text(String),
}

impl Flag {
    fn is_set(&self) -> bool {
        match self {
            Self::Bool(value) => *value,
            Self::Text(value) => value == "true",
        }
    }
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    azp: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    email_verified: Option<Flag>,
}

#[derive(Deserialize)]
struct UserInfo {
    sub: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    email_verified: Option<Flag>,
}

fn client() -> Outcome<reqwest::Client> {
    // An answer from somewhere else would not be from the provider.
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIMEOUT)
        .build();
    client.map_err(|err| err.to_string())
}

async fn ask<T: DeserializeOwned>(request: RequestBuilder, what: &str) -> Outcome<T> {
    let lost = |err: reqwest::Error| format!("{what} cannot be reached: {}", err.without_url());
    let mut answer = request
        .header("accept", "application/json")
        .send()
        .await
        .map_err(lost)?;
    let status = answer.status();
    let mut content = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(lost)? {
        if content.len() + chunk.len() > MAX_ANSWER_BYTES {
            return Err(format!("the answer of {what} is too long"));
        }
        content.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        #[derive(Deserialize)]
        struct Refusal {
            error: String,
        }
        let refusal: Option<Refusal> = serde_json::from_slice(&content).ok();
        let reason = refusal.map(|refusal| refusal.error);
        let reason = reason.filter(|reason| reason.len() <= 100);
        let reason = reason.map(|reason| format!(" ({reason})"));
        return Err(format!(
            "{what} answers with {status}{}",
            reason.unwrap_or_default()
        ));
    }
    serde_json::from_slice(&content).map_err(|_| format!("{what} gives an unexpected answer"))
}

/// Encodes one value the way forms do.
fn encode_part(value: &str) -> String {
    let mut encoder = Url::parse("http://localhost/").ok();
    if let Some(url) = &mut encoder {
        url.query_pairs_mut().append_key_only(value);
    }
    let encoded = encoder.as_ref().and_then(Url::query);
    encoded.unwrap_or_default().to_owned()
}

impl Provider {
    /// Asks the provider how it works.
    pub(super) async fn discover(issuer: &str) -> Outcome<Self> {
        let url = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        let provider: Self = ask(client()?.get(url), "the sign-in service").await?;
        if provider.issuer.trim_end_matches('/') != issuer.trim_end_matches('/') {
            return Err(format!(
                "the sign-in service calls itself '{}'",
                provider.issuer.chars().take(200).collect::<String>()
            ));
        }
        Ok(provider)
    }

    /// Where people sign in.
    pub(super) fn sign_in_url(&self, settings: &SsoSettings, state: &str, proof: &Proof) -> Url {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(proof.verifier.as_bytes()));
        let mut url = self.authorization_endpoint.0.clone();
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &settings.client_id)
            .append_pair("redirect_uri", &settings.redirect_uri())
            .append_pair("scope", "openid email")
            .append_pair("state", state)
            .append_pair("nonce", &proof.nonce)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        url
    }

    /// Exchanges the code people come back with for who they are.
    pub(super) async fn identify(
        &self,
        settings: &SsoSettings,
        secret: Option<&str>,
        code: &str,
        proof: &Proof,
    ) -> Outcome<Identity> {
        let client = client()?;
        let redirect_uri = settings.redirect_uri();
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &redirect_uri),
            ("client_id", &settings.client_id),
            ("code_verifier", &proof.verifier),
        ];
        let mut request = client.post(self.token_endpoint.0.clone());
        if let Some(secret) = secret {
            let methods = &self.token_endpoint_auth_methods_supported;
            if methods.iter().any(|method| method == "client_secret_post") {
                form.push(("client_secret", secret));
            } else {
                let name = encode_part(&settings.client_id);
                request = request.basic_auth(name, Some(encode_part(secret)));
            }
        }
        let tokens: TokenAnswer = ask(request.form(&form), "the sign-in service").await?;
        let keys: JwkSet = ask(client.get(self.jwks_uri.0.clone()), "the sign-in service").await?;
        let claims = self.check(settings, &tokens.id_token, &keys, proof)?;
        let mut identity = Identity {
            subject: claims.sub,
            email: claims.email,
            is_email_verified: claims.email_verified.is_some_and(|flag| flag.is_set()),
        };
        // Some providers tell the address only on request.
        if let (None, Some(url), Some(token)) = (
            &identity.email,
            &self.userinfo_endpoint,
            &tokens.access_token,
        ) {
            let request = client.get(url.0.clone()).bearer_auth(token);
            let info: UserInfo = ask(request, "the sign-in service").await?;
            if info.sub != identity.subject {
                return Err("the sign-in service speaks of somebody else".to_owned());
            }
            identity.email = info.email;
            identity.is_email_verified = info.email_verified.is_some_and(|flag| flag.is_set());
        }
        Ok(identity)
    }

    fn check(
        &self,
        settings: &SsoSettings,
        token: &str,
        keys: &JwkSet,
        proof: &Proof,
    ) -> Outcome<Claims> {
        let broken = |_| "the proof of the sign-in service is not valid".to_owned();
        let header = decode_header(token).map_err(broken)?;
        if !ALGORITHMS.contains(&header.alg) {
            return Err("the sign-in service signs in a way that is not safe".to_owned());
        }
        let key = match &header.kid {
            Some(id) => keys.find(id),
            None if keys.keys.len() == 1 => keys.keys.first(),
            None => None,
        };
        let key = key.ok_or("the key of the sign-in service is not known")?;
        let key = DecodingKey::from_jwk(key).map_err(broken)?;
        let mut rules = Validation::new(header.alg);
        rules.leeway = LEEWAY_SECS;
        rules.validate_nbf = true;
        rules.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        rules.set_issuer(&[&self.issuer]);
        rules.set_audience(&[&settings.client_id]);
        let claims = decode::<Claims>(token, &key, &rules)
            .map_err(broken)?
            .claims;
        if claims.nonce.as_deref() != Some(proof.nonce.as_str()) {
            return Err("the proof belongs to another sign-in".to_owned());
        }
        if claims.azp.is_some_and(|azp| azp != settings.client_id) {
            return Err("the proof was made for another program".to_owned());
        }
        if claims.sub.is_empty() || claims.sub.len() > 255 {
            return Err("the sign-in service does not say who it is".to_owned());
        }
        Ok(Claims {
            azp: None,
            ..claims
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_encoded_like_in_forms() {
        assert_eq!(encode_part("a b:c/%"), "a+b%3Ac%2F%25");
    }

    #[test]
    fn addresses_have_to_be_encrypted() {
        for (url, expected) in [
            ("https://accounts.example.com", true),
            ("http://127.0.0.1:8080", true),
            ("http://localhost/x", true),
            ("http://accounts.example.com", false),
            ("ftp://localhost", false),
        ] {
            assert_eq!(Url::parse(url).is_ok_and(|url| is_safe(&url)), expected);
        }
    }
}
