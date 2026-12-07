//! Sign in with ChatGPT, the self-serve flow for open-source local apps
//! (developers.openai.com/siwc/token-sharing-open-source).
//!
//! Authorization code + PKCE in the system browser, loopback callback on 127.0.0.1. The first
//! sign-in registers through `client_id=dynamic_agent_client`; the callback returns the issued
//! client id, which is saved and used for every later exchange, refresh and reauthorization.

use crate::pkce::{self, Pkce};
use crate::{AuthFile, AuthStore};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const ISSUER: &str = "https://auth.openai.com";
pub const AUTHORIZE_URL: &str = "https://auth.openai.com/api/accounts/authorize";
pub const TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
pub const DISCOVERY_URL: &str = "https://auth.openai.com/.well-known/openid-configuration";
/// First-time registration entrypoint. Never used for token exchange.
pub const REGISTRATION_CLIENT_ID: &str = "dynamic_agent_client";
pub const RESOURCE: &str = "https://api.openai.com/v1";
pub const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// Scope that grants plan usage.
pub const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
pub const AGENT_NAME: &str = "one";
/// Port used for the first registration (as in the docs).
pub const DEFAULT_PORT: u16 = 1455;
pub const CALLBACK_PATH: &str = "/auth/callback";

/// Refresh this long before the access token expires.
const REFRESH_MARGIN_S: i64 = 300;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ChatGptCredentials {
    /// Issued client id (`oaiapp_…`), bound to this user and workspace.
    pub client_id: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub id_token: Option<String>,
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// Unix seconds; the server asks not to refresh before this.
    #[serde(default)]
    pub earliest_refresh_at: Option<i64>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub saved_at: Option<i64>,
}

impl ChatGptCredentials {
    pub fn signed_in(&self) -> bool {
        self.access_token.is_some()
    }

    pub fn has_plan_scope(&self) -> bool {
        self.scopes.iter().any(|s| s == PLAN_SCOPE)
    }

    fn needs_refresh(&self, now: i64) -> bool {
        let Some(exp) = self.expires_at else {
            return true;
        };
        let due = exp - REFRESH_MARGIN_S <= now;
        let allowed = self.earliest_refresh_at.is_none_or(|t| now >= t) || exp <= now;
        due && allowed
    }
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    earliest_refresh_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct OAuthError {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
    #[serde(default)]
    detail: Option<String>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("one/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .build()
        .expect("http client")
}

/// Everything needed for one authorization attempt.
pub struct AuthorizeRequest {
    pub url: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub state: String,
    pub nonce: String,
    pub pkce: Pkce,
}

/// Build the authorize URL. `saved` is the previous sign-in, if any (reauthorization).
pub fn authorize_request(
    saved: Option<&ChatGptCredentials>,
    host_id: &str,
    port: u16,
) -> AuthorizeRequest {
    let pkce = Pkce::new();
    let state = pkce::random_token();
    let nonce = pkce::random_token();
    let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
    let reauth = saved.filter(|c| !c.client_id.is_empty());
    let client_id = reauth
        .map(|c| c.client_id.clone())
        .unwrap_or_else(|| REGISTRATION_CLIENT_ID.into());

    let mut url = url::Url::parse(AUTHORIZE_URL).expect("static url");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", &client_id);
        match reauth {
            None => {
                q.append_pair("agent_name_hint", AGENT_NAME);
            }
            Some(c) => {
                if let Some(t) = &c.id_token {
                    q.append_pair("id_token_hint", t);
                }
                if let Some(e) = &c.email {
                    q.append_pair("login_hint", e);
                }
            }
        }
        q.append_pair("ext_agent_host_id", host_id);
        q.append_pair("response_type", "code");
        q.append_pair("redirect_uri", &redirect_uri);
        q.append_pair("scope", SCOPES);
        q.append_pair("resource", RESOURCE);
        q.append_pair("state", &state);
        q.append_pair("nonce", &nonce);
        q.append_pair("code_challenge", &pkce.challenge);
        q.append_pair("code_challenge_method", "S256");
    }
    AuthorizeRequest {
        url: url.into(),
        client_id,
        redirect_uri,
        state,
        nonce,
        pkce,
    }
}

/// Validate the callback query. Returns (code, issued client id if present).
pub fn check_callback(
    params: &HashMap<String, String>,
    expected_state: &str,
    saved_client_id: Option<&str>,
) -> anyhow::Result<(String, Option<String>)> {
    if params.get("state").map(String::as_str) != Some(expected_state) {
        anyhow::bail!(
            "sign-in failed: the callback's state did not match (possible CSRF); try again"
        );
    }
    if let Some(err) = params.get("error") {
        if err == "access_denied" {
            anyhow::bail!("sign-in was cancelled in the browser");
        }
        let desc = params.get("error_description").cloned().unwrap_or_default();
        anyhow::bail!("sign-in failed: {err} {desc}");
    }
    let code = params
        .get("code")
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("sign-in failed: no code in callback"))?;
    let returned = params.get("client_id").cloned();
    match (saved_client_id, &returned) {
        (Some(saved), Some(r)) if saved != r => {
            anyhow::bail!(
                "sign-in failed: callback client_id {r} differs from the saved client id {saved}"
            )
        }
        (None, None) => anyhow::bail!(
            "registration incomplete: the callback did not return an issued client id"
        ),
        _ => {}
    }
    Ok((code, returned))
}

/// Run the browser sign-in and save the credentials. `print` shows progress to the user.
pub async fn login(store: &AuthStore, print: impl Fn(&str)) -> anyhow::Result<ChatGptCredentials> {
    let host_id = store.host_id()?;
    let saved = store.load()?.chatgpt.filter(|c| !c.client_id.is_empty());

    // The first registration uses the documented port; later sign-ins may use any loopback port.
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", DEFAULT_PORT)).await {
        Ok(l) => l,
        Err(e) if saved.is_some() => {
            let _ = e;
            tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?
        }
        Err(e) => {
            anyhow::bail!("cannot listen on 127.0.0.1:{DEFAULT_PORT} for the sign-in callback: {e}")
        }
    };
    let port = listener.local_addr()?.port();
    let req = authorize_request(saved.as_ref(), &host_id, port);

    print("Opening your browser to sign in with ChatGPT. If it does not open, visit:");
    print(&req.url);
    let _ = open::that_detached(&req.url);

    let params = tokio::time::timeout(Duration::from_secs(600), wait_for_callback(&listener))
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for the browser sign-in"))??;
    let (code, issued) = check_callback(
        &params,
        &req.state,
        saved.as_ref().map(|c| c.client_id.as_str()),
    )?;
    let client_id = issued
        .or_else(|| saved.as_ref().map(|c| c.client_id.clone()))
        .expect("checked above");

    let client = http();
    let resp = client
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", client_id.as_str()),
            ("code", code.as_str()),
            ("code_verifier", req.pkce.verifier.as_str()),
            ("redirect_uri", req.redirect_uri.as_str()),
            ("resource", RESOURCE),
        ])
        .send()
        .await?;
    let tokens = parse_token_response(resp).await?;
    let id_token = tokens
        .id_token
        .clone()
        .ok_or_else(|| anyhow::anyhow!("sign-in failed: no id_token in the token response"))?;
    let claims = verify_id_token(&client, &id_token, &client_id, &req.nonce).await?;

    let mut creds = ChatGptCredentials {
        client_id,
        email: claims.email,
        subject: Some(claims.sub),
        ..Default::default()
    };
    apply_tokens(&mut creds, tokens);
    store.update(|f: &mut AuthFile| {
        f.chatgpt = Some(creds.clone());
        Ok(())
    })?;
    if !creds.has_plan_scope() {
        print(
            "Signed in, but plan usage was not granted (chatgpt.tokens.use.direct missing). Plan usage is disabled; use an API key instead.",
        );
    }
    Ok(creds)
}

fn apply_tokens(creds: &mut ChatGptCredentials, t: TokenResponse) {
    let n = now();
    creds.access_token = Some(t.access_token);
    if let Some(r) = t.refresh_token {
        creds.refresh_token = Some(r);
    }
    if let Some(i) = t.id_token {
        creds.id_token = Some(i);
    }
    creds.expires_at = Some(n + t.expires_in.unwrap_or(3600));
    creds.earliest_refresh_at = t.earliest_refresh_at;
    if let Some(s) = t.scope {
        creds.scopes = s.split_whitespace().map(String::from).collect();
    }
    creds.saved_at = Some(n);
}

async fn parse_token_response(resp: reqwest::Response) -> anyhow::Result<TokenResponse> {
    let status = resp.status();
    let body = resp.text().await?;
    if status.is_success() {
        return serde_json::from_str(&body)
            .map_err(|e| anyhow::anyhow!("unexpected token response: {e}"));
    }
    let err: OAuthError = serde_json::from_str(&body).unwrap_or(OAuthError {
        error: None,
        error_description: None,
        detail: Some(body.chars().take(300).collect()),
    });
    Err(TokenError {
        status: status.as_u16(),
        code: err.error.unwrap_or_default(),
        message: err.error_description.or(err.detail).unwrap_or_default(),
    }
    .into())
}

#[derive(Debug)]
pub struct TokenError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "token endpoint returned {} {}: {}",
            self.status, self.code, self.message
        )
    }
}

impl std::error::Error for TokenError {}

impl TokenError {
    /// Errors that mean the sign-in is gone and must be redone.
    pub fn needs_login(&self) -> bool {
        matches!(
            self.code.as_str(),
            "invalid_grant"
                | "invalid_refresh_token"
                | "token_expired"
                | "refresh_token_expired"
                | "refresh_token_invalidated"
                | "refresh_token_reused"
        )
    }
}

#[derive(Debug, Deserialize)]
struct IdClaims {
    sub: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    nonce: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Discovery {
    jwks_uri: String,
    #[serde(default)]
    revocation_endpoint: Option<String>,
}

async fn discovery(client: &reqwest::Client) -> anyhow::Result<Discovery> {
    Ok(client
        .get(DISCOVERY_URL)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

/// Verify the ID token's signature (JWKS from discovery), issuer, audience, expiry and nonce.
async fn verify_id_token(
    client: &reqwest::Client,
    token: &str,
    client_id: &str,
    nonce: &str,
) -> anyhow::Result<IdClaims> {
    let disc = discovery(client).await?;
    let jwks: jsonwebtoken::jwk::JwkSet = client
        .get(&disc.jwks_uri)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let header = jsonwebtoken::decode_header(token)?;
    let jwk = match &header.kid {
        Some(kid) => jwks.find(kid),
        None => jwks.keys.first(),
    }
    .ok_or_else(|| anyhow::anyhow!("ID token signed with an unknown key"))?;
    let key = jsonwebtoken::DecodingKey::from_jwk(jwk)?;
    let mut v = jsonwebtoken::Validation::new(header.alg);
    v.set_audience(&[client_id]);
    v.set_issuer(&[ISSUER]);
    let data = jsonwebtoken::decode::<IdClaims>(token, &key, &v)
        .map_err(|e| anyhow::anyhow!("ID token validation failed: {e}"))?;
    if data.claims.nonce.as_deref() != Some(nonce) {
        anyhow::bail!("ID token validation failed: nonce mismatch");
    }
    Ok(data.claims)
}

/// Accept connections until the callback path arrives; answer the browser; return the query.
async fn wait_for_callback(
    listener: &tokio::net::TcpListener,
) -> anyhow::Result<HashMap<String, String>> {
    loop {
        let (mut sock, _) = listener.accept().await?;
        let mut buf = vec![0u8; 8192];
        let mut len = 0;
        // Read until the end of the request line/headers (or the buffer is full).
        while len < buf.len() {
            let n = tokio::time::timeout(Duration::from_secs(10), sock.read(&mut buf[len..]))
                .await
                .unwrap_or(Ok(0))?;
            if n == 0 {
                break;
            }
            len += n;
            if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let head = String::from_utf8_lossy(&buf[..len]);
        let target = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("");
        let parsed = url::Url::parse(&format!("http://127.0.0.1{target}")).ok();
        match parsed {
            Some(u) if u.path() == CALLBACK_PATH => {
                let params: HashMap<String, String> = u.query_pairs().into_owned().collect();
                let ok = params.contains_key("code");
                let body = if ok {
                    "<html><body style=\"font-family:sans-serif\"><h2>Signed in to one.</h2><p>You can close this tab and return to the terminal.</p></body></html>"
                } else {
                    "<html><body style=\"font-family:sans-serif\"><h2>Sign-in did not complete.</h2><p>Return to the terminal for details.</p></body></html>"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
                return Ok(params);
            }
            _ => {
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
            }
        }
    }
}

/// Supplies fresh access tokens, refreshing (under a file lock) when they are close to expiry.
#[derive(Debug, Clone)]
pub struct ChatGptAuth {
    store: AuthStore,
}

impl ChatGptAuth {
    pub fn new(store: AuthStore) -> Self {
        Self { store }
    }

    pub fn credentials(&self) -> anyhow::Result<Option<ChatGptCredentials>> {
        Ok(self.store.load()?.chatgpt.filter(|c| c.signed_in()))
    }

    /// A valid access token, refreshed if needed.
    pub async fn access_token(&self) -> anyhow::Result<String> {
        self.token(false).await
    }

    /// Refresh even if the token looks valid (e.g. after a 401).
    pub async fn force_refresh(&self) -> anyhow::Result<String> {
        self.token(true).await
    }

    async fn token(&self, force: bool) -> anyhow::Result<String> {
        let not_signed_in =
            || anyhow::anyhow!("not signed in with ChatGPT; run `one login chatgpt`");
        let creds = self.credentials()?.ok_or_else(not_signed_in)?;
        if !force && !creds.needs_refresh(now()) {
            return creds.access_token.ok_or_else(not_signed_in);
        }
        // Serialize refreshes across processes; another process may have refreshed already.
        let store = self.store.clone();
        let stale_token = creds.access_token.clone();
        let _lock = tokio::task::spawn_blocking(move || store.lock()).await??;
        let mut file = self.store.load()?;
        let mut creds = file
            .chatgpt
            .clone()
            .filter(|c| c.signed_in())
            .ok_or_else(not_signed_in)?;
        let refreshed_elsewhere = creds.access_token != stale_token;
        if refreshed_elsewhere && !creds.needs_refresh(now()) {
            return creds.access_token.ok_or_else(not_signed_in);
        }
        let refresh = creds
            .refresh_token
            .clone()
            .ok_or_else(|| anyhow::anyhow!("ChatGPT session expired; run `one login chatgpt`"))?;
        let resp = http()
            .post(TOKEN_URL)
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", creds.client_id.as_str()),
                ("refresh_token", refresh.as_str()),
                ("resource", RESOURCE),
            ])
            .send()
            .await?;
        match parse_token_response(resp).await {
            Ok(t) => {
                apply_tokens(&mut creds, t);
                file.chatgpt = Some(creds.clone());
                self.store.save(&file)?;
                creds.access_token.ok_or_else(not_signed_in)
            }
            Err(e) => {
                if let Some(te) = e.downcast_ref::<TokenError>()
                    && te.needs_login()
                {
                    // Keep the client id (needed for reauthorization), drop the tokens.
                    creds.access_token = None;
                    creds.refresh_token = None;
                    file.chatgpt = Some(creds);
                    self.store.save(&file)?;
                    anyhow::bail!(
                        "ChatGPT session expired ({}); run `one login chatgpt`",
                        te.code
                    );
                }
                Err(e)
            }
        }
    }
}

/// Revoke the refresh token and forget the tokens (the client id is kept for the next sign-in).
pub async fn logout(store: &AuthStore) -> anyhow::Result<bool> {
    let Some(creds) = store.load()?.chatgpt else {
        return Ok(false);
    };
    if let Some(refresh) = &creds.refresh_token {
        let client = http();
        if let Ok(disc) = discovery(&client).await
            && let Some(endpoint) = disc.revocation_endpoint
        {
            for attempt in 0..3 {
                let r = client
                    .post(&endpoint)
                    .form(&[
                        ("token", refresh.as_str()),
                        ("token_type_hint", "refresh_token"),
                        ("client_id", creds.client_id.as_str()),
                    ])
                    .send()
                    .await;
                match r {
                    Ok(r) if !r.status().is_server_error() => break,
                    _ => tokio::time::sleep(Duration::from_millis(500 << attempt)).await,
                }
            }
        }
    }
    store.update(|f| {
        if let Some(c) = f.chatgpt.as_mut() {
            *c = ChatGptCredentials {
                client_id: c.client_id.clone(),
                email: c.email.clone(),
                ..Default::default()
            };
        }
        Ok(())
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(url: &str) -> HashMap<String, String> {
        url::Url::parse(url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    #[test]
    fn first_registration_url() {
        let r = authorize_request(None, "urn:uuid:abc", 1455);
        let q = query(&r.url);
        assert!(r.url.starts_with(AUTHORIZE_URL));
        assert_eq!(q["client_id"], "dynamic_agent_client");
        assert_eq!(q["agent_name_hint"], "one");
        assert_eq!(q["ext_agent_host_id"], "urn:uuid:abc");
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:1455/auth/callback");
        assert_eq!(
            q["scope"],
            "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct"
        );
        assert_eq!(q["resource"], "https://api.openai.com/v1");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["code_challenge"], pkce::challenge(&r.pkce.verifier));
        assert_eq!(q["state"], r.state);
        assert_eq!(q["nonce"], r.nonce);
        assert!(!q.contains_key("id_token_hint"));
        // Spaces are encoded, not left raw.
        assert!(!r.url.contains(' '));
    }

    #[test]
    fn reauthorization_url_uses_saved_client() {
        let saved = ChatGptCredentials {
            client_id: "oaiapp_x".into(),
            id_token: Some("idt".into()),
            email: Some("u@example.com".into()),
            ..Default::default()
        };
        let r = authorize_request(Some(&saved), "urn:uuid:abc", 50000);
        let q = query(&r.url);
        assert_eq!(q["client_id"], "oaiapp_x");
        assert_eq!(q["id_token_hint"], "idt");
        assert_eq!(q["login_hint"], "u@example.com");
        assert!(!q.contains_key("agent_name_hint"));
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:50000/auth/callback");
    }

    #[test]
    fn callback_checks() {
        let mk = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let ok = mk(&[("code", "c"), ("state", "s"), ("client_id", "oaiapp_1")]);
        assert_eq!(
            check_callback(&ok, "s", None).unwrap(),
            ("c".into(), Some("oaiapp_1".into()))
        );
        assert!(check_callback(&ok, "other", None).is_err());
        assert!(check_callback(&ok, "s", Some("oaiapp_2")).is_err());
        let reauth = mk(&[("code", "c"), ("state", "s")]);
        assert!(check_callback(&reauth, "s", Some("oaiapp_1")).is_ok());
        assert!(
            check_callback(&reauth, "s", None).is_err(),
            "new registration must return a client id"
        );
        let denied = mk(&[("error", "access_denied"), ("state", "s")]);
        assert!(
            check_callback(&denied, "s", None)
                .unwrap_err()
                .to_string()
                .contains("cancelled")
        );
    }

    #[test]
    fn refresh_timing() {
        let mut c = ChatGptCredentials {
            expires_at: Some(10_000),
            ..Default::default()
        };
        assert!(!c.needs_refresh(9_000));
        assert!(c.needs_refresh(9_800));
        c.earliest_refresh_at = Some(9_900);
        assert!(!c.needs_refresh(9_800));
        assert!(c.needs_refresh(10_001), "expired tokens refresh regardless");
    }

    #[tokio::test]
    async fn callback_server_parses_query() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move { wait_for_callback(&listener).await });
        let client = reqwest::Client::new();
        let _ = client
            .get(format!("http://127.0.0.1:{port}/favicon.ico"))
            .send()
            .await;
        let r = client
            .get(format!(
                "http://127.0.0.1:{port}/auth/callback?code=abc&state=xyz&client_id=oaiapp_1"
            ))
            .send()
            .await
            .unwrap();
        assert!(r.text().await.unwrap().contains("Signed in"));
        let q = server.await.unwrap().unwrap();
        assert_eq!(q["code"], "abc");
        assert_eq!(q["client_id"], "oaiapp_1");
    }
}
