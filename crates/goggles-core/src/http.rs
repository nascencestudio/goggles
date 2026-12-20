//! The one HTTP client. TLS via rustls with the OS trust store, HTTPS only,
//! bounded redirects, timeouts everywhere.

use std::time::Duration;

use reqwest::redirect;
use url::Url;

use crate::error::{Error, Result};

pub const USER_AGENT: &str = concat!("goggles/", env!("CARGO_PKG_VERSION"));

pub fn client() -> Result<reqwest::Client> {
    let policy = redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 8 {
            attempt.error("too many redirects")
        } else if attempt.url().scheme() != "https" {
            attempt.error("refusing non-HTTPS redirect")
        } else {
            attempt.follow()
        }
    });
    Ok(reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .https_only(true)
        .tls_version_min(reqwest::tls::Version::TLS_1_2)
        .redirect(policy)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(30))
        .build()?)
}

/// Hosts that receive our bearer token. Anything else gets no credentials.
pub fn is_gog_api_host(url: &Url) -> bool {
    url.scheme() == "https"
        && matches!(
            url.host_str(),
            Some(
                "embed.gog.com"
                    | "api.gog.com"
                    | "auth.gog.com"
                    | "menu.gog.com"
                    | "gameplay.gog.com"
                    | "content-system.gog.com"
            )
        )
}

/// Hosts we fetch cover art from.
pub fn is_gog_image_host(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str().is_some_and(|h| {
            h == "images.gog-statics.com"
                || (h.ends_with(".gog-statics.com") && h.starts_with("images"))
        })
}

pub fn parse_https(raw: &str) -> Result<Url> {
    // GOG often hands out protocol-relative URLs ("//images-1...").
    let raw = if let Some(rest) = raw.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        raw.to_owned()
    };
    let url = Url::parse(&raw).map_err(|_| Error::Api("malformed URL".into()))?;
    if url.scheme() != "https" {
        return Err(Error::UntrustedUrl);
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_allowlists() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert!(is_gog_api_host(&u("https://api.gog.com/products/1")));
        assert!(!is_gog_api_host(&u("http://api.gog.com/products/1")));
        assert!(!is_gog_api_host(&u("https://api.gog.com.evil.net/")));
        assert!(!is_gog_api_host(&u("https://evil.net/?api.gog.com")));
        assert!(is_gog_image_host(&u(
            "https://images-4.gog-statics.com/abc_392.jpg"
        )));
        assert!(!is_gog_image_host(&u(
            "https://evil.gog-statics.com.example/"
        )));
        assert!(!is_gog_image_host(&u(
            "https://images.gog-statics.com.evil.net/"
        )));
    }

    #[test]
    fn protocol_relative() {
        assert_eq!(
            parse_https("//images-1.gog-statics.com/x")
                .unwrap()
                .as_str(),
            "https://images-1.gog-statics.com/x"
        );
        assert!(parse_https("http://example.com").is_err());
        assert!(parse_https("javascript:alert(1)").is_err());
    }
}
