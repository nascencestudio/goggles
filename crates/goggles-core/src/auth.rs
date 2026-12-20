//! GOG OAuth2.
//!
//! GOG has no public developer OAuth program; every third-party client uses
//! the GOG Galaxy client credentials below. Their redirect is fixed to GOG's
//! `on_login_success` page, so the user signs in on GOG's own page in their
//! own browser and hands us that page's address; we never see the password,
//! only the one-time `code` in the redirect.
//!
//! Only the refresh token is persisted, in the OS credential store (Secret
//! Service / Keychain / Credential Manager). Access tokens live in memory.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use url::Url;

use crate::error::{Error, Result};

// GOG Galaxy's own public client credentials. GOG doesn't issue credentials
// to third-party clients, so every one of them (Heroic, Minigalaxy,
// lgogdownloader…) uses these; they're widely published and not a secret.
pub const CLIENT_ID: &str = "46899977096215655";
pub const CLIENT_SECRET: &str = "9d85c43b1482497dbbce61f6e4aa173a433796eeae2ca8c5f6129f2dc4de46d9";
pub const REDIRECT_URI: &str = "https://embed.gog.com/on_login_success?origin=client";
const TOKEN_URL: &str = "https://auth.gog.com/token";

#[allow(clippy::expect_used)] // constant input
pub fn login_url() -> Url {
    let mut url = Url::parse("https://auth.gog.com/auth").expect("static URL is valid");
    url.query_pairs_mut()
        .append_pair("client_id", CLIENT_ID)
        .append_pair("redirect_uri", REDIRECT_URI)
        .append_pair("response_type", "code")
        .append_pair("layout", "client2");
    url
}

/// True for the URL GOG redirects to after login (success or failure).
pub fn is_login_redirect(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("embed.gog.com")
        && url.path() == "/on_login_success"
}

/// Extract the authorization code from the post-login redirect. Strict: exact
/// scheme/host/path, and a code of bounded length and conservative charset.
pub fn extract_code(url: &Url) -> Option<String> {
    if !is_login_redirect(url) {
        return None;
    }
    let code = url.query_pairs().find(|(k, _)| k == "code")?.1.into_owned();
    let ok = !code.is_empty()
        && code.len() <= 4096
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'));
    ok.then_some(code)
}

#[derive(Clone)]
pub struct Token {
    pub access_token: String,
    pub refresh_token: String,
    pub user_id: String,
    /// Unix seconds.
    pub expires_at: u64,
}

// Never print tokens, even in debug logs.
impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Token")
            .field("user_id", &self.user_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl Token {
    /// Expired, or within a minute of it.
    pub fn is_stale(&self) -> bool {
        now() + 60 >= self.expires_at
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
    #[serde(default)]
    user_id: String,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

async fn token_request(http: &reqwest::Client, params: &[(&str, &str)]) -> Result<Token> {
    let resp = http.get(TOKEN_URL).query(params).send().await?;
    let status = resp.status();
    if status == reqwest::StatusCode::BAD_REQUEST || status == reqwest::StatusCode::UNAUTHORIZED {
        // OAuth error bodies are {"error": "...", "error_description": "..."}
        // and contain no secrets. Only a rejected grant on a refresh means the
        // session expired; anything else is a real error worth showing.
        #[derive(Deserialize, Default)]
        struct OAuthError {
            #[serde(default)]
            error: String,
            #[serde(default)]
            error_description: String,
        }
        let body: OAuthError = resp.json().await.unwrap_or_default();
        let is_refresh = params
            .iter()
            .any(|(k, v)| *k == "grant_type" && *v == "refresh_token");
        if is_refresh && body.error == "invalid_grant" {
            return Err(Error::AuthExpired);
        }
        let detail = if body.error_description.is_empty() {
            body.error
        } else {
            body.error_description
        };
        let detail: String = detail
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect();
        return Err(Error::Api(format!(
            "GOG rejected the sign-in ({}): {detail}",
            status.as_u16()
        )));
    }
    if !status.is_success() {
        return Err(Error::Status(status.as_u16()));
    }
    let t: TokenResponse = resp.json().await?;
    if t.access_token.is_empty() || t.refresh_token.is_empty() {
        return Err(Error::Api("token response missing tokens".into()));
    }
    Ok(Token {
        access_token: t.access_token,
        refresh_token: t.refresh_token,
        user_id: t.user_id,
        expires_at: now() + t.expires_in.min(24 * 3600),
    })
}

pub async fn exchange_code(http: &reqwest::Client, code: &str) -> Result<Token> {
    token_request(
        http,
        &[
            ("client_id", CLIENT_ID),
            ("client_secret", CLIENT_SECRET),
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", REDIRECT_URI),
        ],
    )
    .await
}

pub async fn refresh(http: &reqwest::Client, refresh_token: &str) -> Result<Token> {
    token_request(
        http,
        &[
            ("client_id", CLIENT_ID),
            ("client_secret", CLIENT_SECRET),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ],
    )
    .await
}

/// A token for one game's own GOG client (its cloud saves), made from the
/// session's refresh token. `without_new_session` leaves the session and
/// its refresh token as they are.
pub async fn game_token(
    http: &reqwest::Client,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> Result<Token> {
    token_request(
        http,
        &[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("without_new_session", "1"),
        ],
    )
    .await
}

/// Refresh-token persistence in the OS credential store. If no store is
/// available (e.g. no Secret Service daemon), we fail closed: the session
/// works but is not remembered. We never fall back to a plaintext file.
pub struct TokenStore {
    service: String,
}

const ACCOUNT: &str = "gog-refresh-token";

impl TokenStore {
    pub fn new(service: impl Into<String>) -> Self {
        TokenStore {
            service: service.into(),
        }
    }

    fn entry(&self) -> Result<keyring::Entry> {
        keyring::Entry::new(&self.service, ACCOUNT).map_err(|e| Error::Keyring(e.to_string()))
    }

    // The keyring backends do blocking D-Bus / OS calls: keep them off the
    // async worker threads.
    pub async fn load(&self) -> Result<Option<String>> {
        let this = self.service.clone();
        tokio::task::spawn_blocking(move || {
            let entry = TokenStore { service: this }.entry()?;
            match entry.get_password() {
                Ok(t) => Ok(Some(t)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(e) => Err(Error::Keyring(e.to_string())),
            }
        })
        .await?
    }

    pub async fn save(&self, refresh_token: &str) -> Result<()> {
        let this = self.service.clone();
        let tok = refresh_token.to_owned();
        tokio::task::spawn_blocking(move || {
            TokenStore { service: this }
                .entry()?
                .set_password(&tok)
                .map_err(|e| Error::Keyring(e.to_string()))
        })
        .await?
    }

    pub async fn clear(&self) -> Result<()> {
        let this = self.service.clone();
        tokio::task::spawn_blocking(move || {
            match (TokenStore { service: this }).entry()?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(e) => Err(Error::Keyring(e.to_string())),
            }
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_extraction_is_strict() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert_eq!(
            extract_code(&u(
                "https://embed.gog.com/on_login_success?origin=client&code=abc-DEF_123"
            ))
            .as_deref(),
            Some("abc-DEF_123")
        );
        assert_eq!(
            extract_code(&u("http://embed.gog.com/on_login_success?code=abc")),
            None
        );
        assert_eq!(
            extract_code(&u(
                "https://embed.gog.com.evil.io/on_login_success?code=abc"
            )),
            None
        );
        assert_eq!(
            extract_code(&u("https://embed.gog.com/other?code=abc")),
            None
        );
        assert_eq!(
            extract_code(&u("https://embed.gog.com/on_login_success?code=a%22b")),
            None
        );
        assert_eq!(
            extract_code(&u("https://embed.gog.com/on_login_success?code=")),
            None
        );
    }

    #[test]
    fn login_url_shape() {
        let u = login_url();
        assert_eq!(u.host_str(), Some("auth.gog.com"));
        assert!(
            u.query_pairs()
                .any(|(k, v)| k == "redirect_uri" && v == REDIRECT_URI)
        );
    }

    #[test]
    fn debug_redacts_tokens() {
        let t = Token {
            access_token: "SECRET1".into(),
            refresh_token: "SECRET2".into(),
            user_id: "u".into(),
            expires_at: 0,
        };
        let s = format!("{t:?}");
        assert!(!s.contains("SECRET"));
    }
}
