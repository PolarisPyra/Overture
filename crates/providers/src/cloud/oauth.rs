//! OAuth 2.0 authorization code flow with PKCE and a loopback redirect (RFC 8252).
//!
//! [`AuthorizationRequest::begin`] binds a listener on `127.0.0.1` (a random port unless the
//! service needs a fixed one), builds the authorization URL to open in the user's browser, and
//! [`AuthorizationRequest::finish`] waits for the redirect, checks the `state` and exchanges
//! the code for tokens. [`refresh`] renews an access token.

// Rust guideline compliant 2026-10-09

use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::credentials::{HttpConfig, Secret};
use crate::error::{ProviderError, Result};
use crate::http::{Http, build_url};
use crate::json::{s, u};
use crate::provider::CancelToken;
use crate::util::{now_unix, random_bytes};

/// Endpoints and scopes of an OAuth provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthEndpoints {
    /// Authorization page opened in the browser.
    pub authorize_url: String,
    /// Token endpoint.
    pub token_url: String,
    /// Space separated scopes; empty when the service has none.
    pub scopes: String,
    /// Extra authorization parameters (offline access and similar).
    pub extra_params: Vec<(String, String)>,
}

/// The OAuth client registered by the user (see the crate documentation for where).
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthClient {
    /// Client (application) id.
    pub client_id: String,
    /// Client secret for services that require one even for desktop apps (Google, Box, pCloud).
    pub client_secret: Option<Secret>,
    /// Fixed loopback port for services that match redirect URIs exactly; `None` picks a free one.
    pub redirect_port: Option<u16>,
}

impl fmt::Debug for OAuthClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthClient")
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret)
            .field("redirect_port", &self.redirect_port)
            .finish()
    }
}

/// Tokens returned by the token endpoint. Persist them; [`fmt::Debug`] redacts them.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct OAuthTokens {
    /// Bearer access token.
    pub access_token: Secret,
    /// Refresh token, when the service issues one.
    pub refresh_token: Option<Secret>,
    /// Unix time the access token expires; `None` when it does not.
    pub expires_at: Option<i64>,
    /// API host chosen by the service for this account (pCloud EU/US data regions).
    pub api_host: Option<String>,
}

impl fmt::Debug for OAuthTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthTokens")
            .field("access_token", &self.access_token)
            .field("refresh_token", &self.refresh_token)
            .field("expires_at", &self.expires_at)
            .field("api_host", &self.api_host)
            .finish()
    }
}

impl OAuthTokens {
    /// Returns `true` when the access token expires within `margin` seconds.
    #[must_use]
    pub fn expires_soon(&self, margin: i64) -> bool {
        self.expires_at.is_some_and(|at| at - margin <= now_unix())
    }
}

/// Computes the PKCE S256 challenge for a verifier.
///
/// # Examples
///
/// ```
/// // Test vector from RFC 7636, appendix B.
/// let challenge = overture_providers::cloud::oauth::pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
/// assert_eq!(challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
/// ```
#[must_use]
pub fn pkce_challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Generates a random PKCE verifier (43 characters, the RFC minimum, from 32 random bytes).
///
/// # Errors
///
/// [`ProviderError::Io`] when the system random source fails.
pub fn pkce_verifier() -> Result<String> {
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes(32)?))
}

/// A pending authorization: open [`AuthorizationRequest::url`], then call
/// [`AuthorizationRequest::finish`].
pub struct AuthorizationRequest {
    url: String,
    redirect_uri: String,
    state: String,
    verifier: Secret,
    listener: TcpListener,
    endpoints: OAuthEndpoints,
    client: OAuthClient,
}

impl fmt::Debug for AuthorizationRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthorizationRequest")
            .field("redirect_uri", &self.redirect_uri)
            .field("endpoints", &self.endpoints)
            .finish_non_exhaustive()
    }
}

impl AuthorizationRequest {
    /// Binds the loopback listener and builds the authorization URL.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Io`] when the port cannot be bound.
    pub fn begin(endpoints: OAuthEndpoints, client: OAuthClient) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", client.redirect_port.unwrap_or(0)))?;
        let port = listener.local_addr()?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}");
        let state = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes(16)?);
        let verifier = pkce_verifier()?;
        let mut query = vec![
            ("response_type".to_owned(), "code".to_owned()),
            ("client_id".to_owned(), client.client_id.clone()),
            ("redirect_uri".to_owned(), redirect_uri.clone()),
            ("state".to_owned(), state.clone()),
            ("code_challenge".to_owned(), pkce_challenge(&verifier)),
            ("code_challenge_method".to_owned(), "S256".to_owned()),
        ];
        if !endpoints.scopes.is_empty() {
            query.push(("scope".into(), endpoints.scopes.clone()));
        }
        query.extend(endpoints.extra_params.iter().cloned());
        Ok(Self {
            url: build_url(&endpoints.authorize_url, &query)?,
            redirect_uri,
            state,
            verifier: Secret::new(verifier),
            listener,
            endpoints,
            client,
        })
    }

    /// The URL to open in the user's browser.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The loopback redirect URI in use.
    #[must_use]
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Waits for the browser redirect and exchanges the code for tokens.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Auth`] when the user denies access or the state does not match,
    /// [`ProviderError::Cancelled`] on cancel or timeout, network errors from the exchange.
    pub fn finish(
        self,
        http: &HttpConfig,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<OAuthTokens> {
        let params = wait_for_redirect(&self.listener, timeout, cancel)?;
        let code = check_callback(&params, &self.state)?;
        // pCloud answers on the API host of the account's data region (US or EU), which the
        // redirect names; endpoints mark that with a `{hostname}` placeholder.
        let validated_host = params
            .get("hostname")
            .filter(|host| is_valid_pcloud_host(host))
            .cloned();
        let token_url = if self.endpoints.token_url.contains("{hostname}") {
            let host = validated_host.as_deref().ok_or_else(|| {
                ProviderError::protocol("authorization response without a valid hostname")
            })?;
            self.endpoints.token_url.replace("{hostname}", host)
        } else {
            self.endpoints.token_url.clone()
        };
        let mut tokens = exchange_code(
            &Http::new(http),
            &token_url,
            &self.client,
            &code,
            self.verifier.expose(),
            &self.redirect_uri,
        )?;
        // pCloud reports the account's API host in the redirect.
        if tokens.api_host.is_none() {
            tokens.api_host = validated_host;
        }
        Ok(tokens)
    }
}

/// Validates that `host` is a strict single-label `*.pcloud.com` API hostname
/// (e.g. `api.pcloud.com` or `eapi.pcloud.com`), rejecting URL authority/path tricks.
pub(crate) fn is_valid_pcloud_host(host: &str) -> bool {
    let Some(label) = host.strip_suffix(".pcloud.com") else {
        return false;
    };
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Validates the redirect parameters and returns the authorization code.
pub(crate) fn check_callback(params: &HashMap<String, String>, state: &str) -> Result<String> {
    if let Some(error) = params.get("error") {
        let detail = params
            .get("error_description")
            .map_or(String::new(), |d| format!(": {d}"));
        return Err(ProviderError::Auth(format!(
            "authorization failed ({error}){detail}"
        )));
    }
    if params.get("state").map(String::as_str) != Some(state) {
        return Err(ProviderError::Auth("authorization state mismatch".into()));
    }
    params
        .get("code")
        .cloned()
        .ok_or_else(|| ProviderError::Auth("authorization response without code".into()))
}

/// Parses the query of an HTTP request line (`GET /?a=b HTTP/1.1`).
pub(crate) fn parse_request_line(line: &str) -> Option<(String, HashMap<String, String>)> {
    let mut parts = line.split_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    let target = parts.next()?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let params = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    Some((path.to_owned(), params))
}

fn wait_for_redirect(
    listener: &TcpListener,
    timeout: Duration,
    cancel: &CancelToken,
) -> Result<HashMap<String, String>> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + timeout;
    loop {
        cancel.check()?;
        if Instant::now() >= deadline {
            return Err(ProviderError::Cancelled);
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if let Some(params) = handle_connection(stream)? {
                    return Ok(params);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// Serves one browser request; returns the parameters when it carried the OAuth response.
fn handle_connection(mut stream: TcpStream) -> Result<Option<HashMap<String, String>>> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 1024];
    while !buffer.windows(4).any(|w| w == b"\r\n\r\n") && buffer.len() < 16 * 1024 {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let text = String::from_utf8_lossy(&buffer);
    let parsed = text.lines().next().and_then(parse_request_line);
    let params = parsed.and_then(|(path, params)| {
        (path == "/" && (params.contains_key("code") || params.contains_key("error")))
            .then_some(params)
    });
    let (status, body) = if params.is_some() {
        (
            "200 OK",
            "<!doctype html><title>Overture</title><p>Authorization complete. You can close this window and return to Overture.</p>",
        )
    } else {
        ("404 Not Found", "Not found")
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    // The browser may already have closed the tab; the code is what matters.
    drop(stream.write_all(response.as_bytes()));
    Ok(params)
}

fn token_request(http: &Http, token_url: &str, form: &[(&str, &str)]) -> Result<OAuthTokens> {
    let response = http
        .post(token_url)
        .header("Accept", "application/json")
        .form(form)
        .send_unchecked()?;
    let status = response.status();
    let body: Value = response.json().unwrap_or(Value::Null);
    if !(200..300).contains(&status) || body.get("error").is_some_and(|e| !e.is_null() && e != 0) {
        let error = s(&body, "error").unwrap_or_else(|| format!("HTTP {status}"));
        let detail = s(&body, "error_description").map_or(String::new(), |d| format!(": {d}"));
        return Err(ProviderError::Auth(format!(
            "token request failed ({error}){detail}"
        )));
    }
    parse_token_response(&body)
}

/// Parses a token endpoint response.
pub(crate) fn parse_token_response(body: &Value) -> Result<OAuthTokens> {
    let access = s(body, "access_token")
        .ok_or_else(|| ProviderError::protocol("token response without access_token"))?;
    Ok(OAuthTokens {
        access_token: Secret::new(access),
        refresh_token: s(body, "refresh_token").map(Secret::new),
        expires_at: u(body, "expires_in")
            .map(|secs| now_unix() + i64::try_from(secs).unwrap_or(i64::MAX / 2)),
        api_host: s(body, "hostname").filter(|host| is_valid_pcloud_host(host)),
    })
}

/// Exchanges an authorization code for tokens.
pub(crate) fn exchange_code(
    http: &Http,
    token_url: &str,
    client: &OAuthClient,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<OAuthTokens> {
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", client.client_id.as_str()),
        ("code_verifier", verifier),
    ];
    if let Some(secret) = &client.client_secret {
        form.push(("client_secret", secret.expose()));
    }
    token_request(http, token_url, &form)
}

/// Uses a refresh token to obtain a new access token.
///
/// Services that rotate refresh tokens return a new one; otherwise the old one is kept.
///
/// # Errors
///
/// [`ProviderError::Auth`] when the refresh token was revoked or no refresh token exists.
pub fn refresh(
    http: &HttpConfig,
    token_url: &str,
    client: &OAuthClient,
    tokens: &OAuthTokens,
) -> Result<OAuthTokens> {
    let refresh_token = tokens.refresh_token.clone().ok_or_else(|| {
        ProviderError::Auth("access expired and no refresh token is available".into())
    })?;
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token.expose()),
        ("client_id", client.client_id.as_str()),
    ];
    if let Some(secret) = &client.client_secret {
        form.push(("client_secret", secret.expose()));
    }
    let mut renewed = token_request(&Http::new(http), token_url, &form)?;
    if renewed.refresh_token.is_none() {
        renewed.refresh_token = Some(refresh_token);
    }
    if renewed.api_host.is_none() {
        renewed.api_host.clone_from(&tokens.api_host);
    }
    Ok(renewed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_rfc7636() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let verifier = pkce_verifier().unwrap();
        assert_eq!(verifier.len(), 43);
        assert!(
            verifier
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_ne!(verifier, pkce_verifier().unwrap());
    }

    #[test]
    fn parses_redirect() {
        let (path, params) = parse_request_line("GET /?code=abc%2Fd&state=xyz HTTP/1.1").unwrap();
        assert_eq!(path, "/");
        assert_eq!(check_callback(&params, "xyz").unwrap(), "abc/d");
        assert!(check_callback(&params, "other").unwrap_err().is_auth());
        let (_, denied) =
            parse_request_line("GET /?error=access_denied&state=xyz HTTP/1.1").unwrap();
        assert!(check_callback(&denied, "xyz").unwrap_err().is_auth());
        assert!(parse_request_line("POST / HTTP/1.1").is_none());
    }

    #[test]
    fn parses_tokens_and_redacts() {
        let body =
            serde_json::json!({"access_token": "AT", "refresh_token": "RT", "expires_in": 3600});
        let tokens = parse_token_response(&body).unwrap();
        assert_eq!(tokens.access_token.expose(), "AT");
        assert!(!tokens.expires_soon(60));
        assert!(tokens.expires_soon(7200));
        let debug = format!("{tokens:?}");
        assert!(!debug.contains("AT\"") && !debug.contains("RT"));
    }

    #[test]
    fn validates_pcloud_hosts_strictly() {
        assert!(is_valid_pcloud_host("api.pcloud.com"));
        assert!(is_valid_pcloud_host("eapi.pcloud.com"));
        assert!(!is_valid_pcloud_host("evil.com@.pcloud.com"));
        assert!(!is_valid_pcloud_host("evil.com/x?.pcloud.com"));
        assert!(!is_valid_pcloud_host("evil.com#.pcloud.com"));
        assert!(!is_valid_pcloud_host("a.b.pcloud.com"));
        assert!(!is_valid_pcloud_host(".pcloud.com"));
        assert!(!is_valid_pcloud_host("pcloud.com"));
    }

    #[test]
    fn loopback_round_trip() {
        let endpoints = OAuthEndpoints {
            authorize_url: "https://auth.example/authorize".into(),
            token_url: "http://127.0.0.1:9/token".into(),
            scopes: "files".into(),
            extra_params: Vec::new(),
        };
        let client = OAuthClient {
            client_id: "cid".into(),
            client_secret: None,
            redirect_port: None,
        };
        let request = AuthorizationRequest::begin(endpoints, client).unwrap();
        assert!(request.url().contains("code_challenge_method=S256"));
        assert!(request.url().contains("client_id=cid"));
        let state = request.state.clone();
        let target = request
            .redirect_uri()
            .trim_start_matches("http://")
            .to_owned();
        let browser = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(&target).unwrap();
            write!(
                stream,
                "GET /?code=C0DE&state={state} HTTP/1.1\r\nHost: x\r\n\r\n"
            )
            .unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).unwrap();
            reply
        });
        let params = wait_for_redirect(
            &request.listener,
            Duration::from_secs(10),
            &CancelToken::new(),
        )
        .unwrap();
        assert_eq!(check_callback(&params, &request.state).unwrap(), "C0DE");
        assert!(browser.join().unwrap().starts_with("HTTP/1.1 200"));
    }
}
