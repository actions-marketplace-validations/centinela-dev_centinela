//! GitHub Actions OIDC token verification against GitHub's published signing keys.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::{Client, ClientBuilder, redirect};
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::Instant;

const ISSUER: &str = "https://token.actions.githubusercontent.com";
const JWKS_URL: &str = "https://token.actions.githubusercontent.com/.well-known/jwks";
const JWKS_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_JWKS_BYTES: usize = 64 * 1024;
const KEYS_TTL: Duration = Duration::from_secs(60 * 60);
const REFETCH_INTERVAL: Duration = Duration::from_secs(30);
const LEEWAY_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcSettings {
    pub audience: String,
    /// Numeric ids, because a renamed or deleted owner's name can be taken by someone else.
    pub owner_ids: HashSet<i64>,
}

/// The repository a verified token was issued to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepositoryIdentity {
    pub repository_id: i64,
    pub owner_id: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum OidcError {
    Invalid(&'static str),
    OwnerNotAllowed,
    Unavailable,
}

pub type JwksFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send + 'a>>;

/// Where the signing keys come from; tests replace GitHub with their own.
pub trait JwksSource: Send + Sync + 'static {
    fn fetch(&self) -> JwksFuture<'_>;
}

pub struct GithubJwks(Client);

impl GithubJwks {
    pub fn new() -> Result<Self, String> {
        let client = jwks_client().https_only(true).build();
        client.map(Self).map_err(|err| format!("cannot create the OIDC HTTP client: {err}"))
    }
}

impl JwksSource for GithubJwks {
    fn fetch(&self) -> JwksFuture<'_> {
        Box::pin(fetch_bounded(&self.0, JWKS_URL))
    }
}

fn jwks_client() -> ClientBuilder {
    Client::builder().redirect(redirect::Policy::none()).timeout(JWKS_TIMEOUT)
}

async fn fetch_bounded(client: &Client, url: &str) -> Result<Vec<u8>, String> {
    let mut response = client.get(url).send().await.map_err(|err| err.to_string())?;
    if response.status() != 200 {
        return Err(format!("answered {}", response.status()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|err| err.to_string())? {
        if body.len() + chunk.len() > MAX_JWKS_BYTES {
            return Err(format!("answered more than {MAX_JWKS_BYTES} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

type PublicKey = RsaPublicKeyComponents<Vec<u8>>;

#[derive(Default)]
struct KeyCache {
    keys: HashMap<String, PublicKey>,
    fetched_at: Option<Instant>,
    attempted_at: Option<Instant>,
}

impl KeyCache {
    fn fresh_key(&self, kid: &str) -> Option<PublicKey> {
        self.fetched_at.filter(|at| at.elapsed() < KEYS_TTL)?;
        self.keys.get(kid).cloned()
    }
}

struct SigningKeys {
    source: Box<dyn JwksSource>,
    cache: Mutex<KeyCache>,
    refresh: tokio::sync::Mutex<()>,
}

impl SigningKeys {
    fn cache(&self) -> MutexGuard<'_, KeyCache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn get(self: &Arc<Self>, kid: &str) -> Result<PublicKey, OidcError> {
        if let Some(key) = self.cache().fresh_key(kid) {
            return Ok(key);
        }
        // A separate task, so a client that disconnects cannot cancel a refresh it used up.
        let (this, kid) = (self.clone(), kid.to_owned());
        tokio::spawn(async move { this.refresh(&kid).await })
            .await
            .unwrap_or(Err(OidcError::Unavailable))
    }

    /// Fetches the keys again, at most once per `REFETCH_INTERVAL` whatever tokens arrive.
    async fn refresh(&self, kid: &str) -> Result<PublicKey, OidcError> {
        const UNKNOWN: OidcError = OidcError::Invalid("unknown signing key");
        let _one_at_a_time = self.refresh.lock().await;
        let now = Instant::now();
        {
            let mut cache = self.cache();
            if let Some(key) = cache.fresh_key(kid) {
                return Ok(key);
            }
            if cache.attempted_at.is_some_and(|at| now.duration_since(at) < REFETCH_INTERVAL) {
                let last_succeeded = cache.fetched_at == cache.attempted_at;
                return Err(if last_succeeded { UNKNOWN } else { OidcError::Unavailable });
            }
            cache.attempted_at = Some(now);
        }
        match self.source.fetch().await.and_then(|body| parse_jwks(&body)) {
            Ok(keys) => {
                let mut cache = self.cache();
                cache.keys = keys;
                cache.fetched_at = Some(now);
                cache.keys.get(kid).cloned().ok_or(UNKNOWN)
            }
            Err(err) => {
                eprintln!("centinela-server: cannot refresh GitHub's OIDC keys: {err}");
                Err(OidcError::Unavailable)
            }
        }
    }
}

fn parse_jwks(body: &[u8]) -> Result<HashMap<String, PublicKey>, String> {
    let jwks: Value = serde_json::from_slice(body).map_err(|_| "the key set is not JSON")?;
    let keys: HashMap<_, _> = jwks["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|key| key["kty"] == "RSA" && key["alg"] == "RS256" && key["use"] == "sig")
        .filter_map(|key| {
            let part = |name: &str| URL_SAFE_NO_PAD.decode(key[name].as_str()?).ok();
            let public = RsaPublicKeyComponents { n: part("n")?, e: part("e")? };
            Some((key["kid"].as_str()?.to_owned(), public))
        })
        .collect();
    if keys.is_empty() {
        return Err("the key set has no RS256 signing key".to_owned());
    }
    Ok(keys)
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: String,
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    exp: u64,
    nbf: u64,
    iat: u64,
    repository_id: String,
    repository_owner_id: String,
}

fn decode_json<T: DeserializeOwned>(part: &str) -> Option<T> {
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).ok()?).ok()
}

pub struct OidcVerifier {
    settings: OidcSettings,
    keys: Arc<SigningKeys>,
}

impl OidcVerifier {
    pub fn new(settings: OidcSettings, source: impl JwksSource) -> Self {
        let keys = SigningKeys {
            source: Box::new(source),
            cache: Mutex::default(),
            refresh: tokio::sync::Mutex::default(),
        };
        Self { settings, keys: Arc::new(keys) }
    }

    /// Verifies a token and returns the repository it speaks for. Claims are read only once the
    /// signature is known to be GitHub's.
    pub async fn verify(&self, token: &str) -> Result<RepositoryIdentity, OidcError> {
        const MALFORMED: OidcError = OidcError::Invalid("the bearer token is not valid");
        let (signed, signature) = token.rsplit_once('.').ok_or(MALFORMED)?;
        let (header, claims) = signed.split_once('.').ok_or(MALFORMED)?;
        let header: Header = decode_json(header).ok_or(MALFORMED)?;
        if header.alg != "RS256" {
            return Err(OidcError::Invalid("the OIDC token must be signed with RS256"));
        }
        let signature = URL_SAFE_NO_PAD.decode(signature).map_err(|_| MALFORMED)?;
        let key = self.keys.get(&header.kid).await?;
        key.verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &signature)
            .map_err(|_| OidcError::Invalid("the OIDC token has a wrong signature"))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| OidcError::Unavailable)?
            .as_secs();
        self.check_claims(&decode_json(claims).ok_or(MALFORMED)?, now)
    }

    fn check_claims(&self, claims: &Claims, now: u64) -> Result<RepositoryIdentity, OidcError> {
        if claims.iss != ISSUER {
            return Err(OidcError::Invalid("the OIDC token has another issuer"));
        }
        if claims.aud != self.settings.audience {
            return Err(OidcError::Invalid("the OIDC token is for another audience"));
        }
        if claims.exp.saturating_add(LEEWAY_SECS) <= now {
            return Err(OidcError::Invalid("the OIDC token has expired"));
        }
        if claims.nbf.max(claims.iat) > now.saturating_add(LEEWAY_SECS) {
            return Err(OidcError::Invalid("the OIDC token is not valid yet"));
        }
        let id = |raw: &str| raw.parse::<i64>().ok().filter(|id| *id > 0);
        let (Some(repository_id), Some(owner_id)) =
            (id(&claims.repository_id), id(&claims.repository_owner_id))
        else {
            return Err(OidcError::Invalid("the OIDC token has no repository ids"));
        };
        if !self.settings.owner_ids.contains(&owner_id) {
            return Err(OidcError::OwnerNotAllowed);
        }
        Ok(RepositoryIdentity { repository_id, owner_id })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn fetch_answer(answer: ResponseTemplate) -> Result<Vec<u8>, String> {
        let server = MockServer::start().await;
        Mock::given(path("/jwks")).respond_with(answer).mount(&server).await;
        let other = ResponseTemplate::new(200).set_body_string("redirected");
        Mock::given(path("/other")).respond_with(other).mount(&server).await;
        let client = jwks_client().build().unwrap();
        fetch_bounded(&client, &format!("{}/jwks", server.uri())).await
    }

    #[tokio::test]
    async fn the_key_download_is_bounded_and_never_redirected() {
        let full = ResponseTemplate::new(200).set_body_bytes(vec![b'a'; MAX_JWKS_BYTES]);
        assert_eq!(fetch_answer(full).await.unwrap().len(), MAX_JWKS_BYTES);

        let too_big = ResponseTemplate::new(200).set_body_bytes(vec![b'a'; MAX_JWKS_BYTES + 1]);
        assert!(fetch_answer(too_big).await.unwrap_err().contains("more than"));
        let redirect = ResponseTemplate::new(302).insert_header("location", "/other");
        assert!(fetch_answer(redirect).await.unwrap_err().contains("302"));
        let slow = ResponseTemplate::new(200).set_delay(JWKS_TIMEOUT * 2);
        assert!(fetch_answer(slow).await.is_err());
    }

    #[tokio::test]
    async fn the_github_client_refuses_plain_http() {
        let server = MockServer::start().await;
        let github = GithubJwks::new().unwrap();
        assert!(fetch_bounded(&github.0, &server.uri()).await.is_err());
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}
