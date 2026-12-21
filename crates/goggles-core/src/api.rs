//! GOG web API client. Owns the session and refreshes it transparently.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use url::Url;

use crate::auth::{self, Token, TokenStore};
use crate::error::{Error, Result};
use crate::http;

pub struct GogClient {
    http: reqwest::Client,
    session: Mutex<Option<Token>>,
    store: TokenStore,
}

#[derive(Debug, Clone, Serialize)]
pub struct Account {
    pub user_id: String,
    pub username: String,
    /// False if the OS credential store was unavailable and the login will
    /// not survive a restart.
    pub remembered: bool,
    /// ISO country code GOG has for the account ("US"), for store prices.
    pub country: Option<String>,
}

impl GogClient {
    pub fn new(http: reqwest::Client, store: TokenStore) -> Arc<Self> {
        Arc::new(GogClient {
            http,
            session: Mutex::new(None),
            store,
        })
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Try to restore a session from the credential store.
    pub async fn restore(&self) -> Result<bool> {
        let Some(refresh) = self.store.load().await.unwrap_or_else(|e| {
            tracing::warn!("credential store unavailable: {e}");
            None
        }) else {
            return Ok(false);
        };
        match auth::refresh(&self.http, &refresh).await {
            Ok(tok) => {
                self.persist(&tok).await;
                *self.session.lock().await = Some(tok);
                Ok(true)
            }
            Err(Error::AuthExpired) => {
                let _ = self.store.clear().await;
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// Complete login with the code caught from the login webview.
    pub async fn login_with_code(&self, code: &str) -> Result<bool> {
        let tok = auth::exchange_code(&self.http, code).await?;
        let remembered = self.persist(&tok).await;
        *self.session.lock().await = Some(tok);
        Ok(remembered)
    }

    async fn persist(&self, tok: &Token) -> bool {
        match self.store.save(&tok.refresh_token).await {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("could not save session to credential store: {e}");
                false
            }
        }
    }

    pub async fn logout(&self) -> Result<()> {
        *self.session.lock().await = None;
        self.store.clear().await
    }

    pub async fn is_signed_in(&self) -> bool {
        self.session.lock().await.is_some()
    }

    /// A valid access token, refreshing if needed. The lock is held across
    /// the refresh so concurrent callers do not refresh twice (GOG rotates
    /// refresh tokens, so a double refresh would invalidate one of them).
    async fn access_token(&self, force_refresh: bool) -> Result<String> {
        let mut guard = self.session.lock().await;
        let tok = guard.as_ref().ok_or(Error::NotAuthenticated)?;
        if !force_refresh && !tok.is_stale() {
            return Ok(tok.access_token.clone());
        }
        match auth::refresh(&self.http, &tok.refresh_token).await {
            Ok(new) => {
                let access = new.access_token.clone();
                self.persist(&new).await;
                *guard = Some(new);
                Ok(access)
            }
            Err(Error::AuthExpired) => {
                *guard = None;
                drop(guard);
                let _ = self.store.clear().await;
                Err(Error::AuthExpired)
            }
            Err(e) => Err(e),
        }
    }

    /// A short-lived token for one game's GOG client, for its cloud saves.
    /// Never stored. The session lock is held so a concurrent refresh can't
    /// rotate the refresh token mid-request; a refusal here never ends the
    /// session.
    pub async fn game_token(&self, client_id: &str, client_secret: &str) -> Result<Token> {
        let guard = self.session.lock().await;
        let tok = guard.as_ref().ok_or(Error::NotAuthenticated)?;
        match auth::game_token(&self.http, client_id, client_secret, &tok.refresh_token).await {
            Err(Error::AuthExpired) => Err(Error::Api(
                "GOG didn't give Goggles access to this game's cloud saves".into(),
            )),
            r => r,
        }
    }

    /// GET with the bearer token. Only ever sent to GOG API hosts.
    pub async fn get_authed(&self, url: Url) -> Result<reqwest::Response> {
        if !http::is_gog_api_host(&url) {
            return Err(Error::UntrustedUrl);
        }
        for attempt in 0..2 {
            let token = self.access_token(attempt > 0).await?;
            let resp = self
                .http
                .get(url.clone())
                .bearer_auth(&token)
                .send()
                .await?;
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED && attempt == 0 {
                continue;
            }
            if !resp.status().is_success() {
                return Err(Error::Status(resp.status().as_u16()));
            }
            return Ok(resp);
        }
        Err(Error::AuthExpired)
    }

    pub async fn get_json<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        let bytes = self.get_authed(url).await?.bytes().await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub async fn account(&self) -> Result<Account> {
        #[derive(Deserialize)]
        struct UserData {
            #[serde(default)]
            username: String,
            #[serde(default, rename = "userId")]
            user_id: String,
            #[serde(default)]
            country: Option<String>,
        }
        let u: UserData = self
            .get_json(url("https://embed.gog.com/userData.json")?)
            .await?;
        let remembered = self.store.load().await.ok().flatten().is_some();
        Ok(Account {
            user_id: u.user_id,
            username: u.username,
            remembered,
            country: u.country.filter(|c| !c.is_empty()),
        })
    }

    /// IDs of everything the account owns, games and DLC alike. A small,
    /// single request: used to notice new purchases without fetching the
    /// whole library.
    pub async fn owned_ids(&self) -> Result<Vec<u64>> {
        #[derive(Deserialize)]
        struct Owned {
            owned: Vec<u64>,
        }
        let o: Owned = self
            .get_json(url("https://embed.gog.com/user/data/games")?)
            .await?;
        Ok(o.owned)
    }

    /// Every game the user owns. Page 1 tells us the page count; the rest are
    /// fetched concurrently.
    pub async fn owned_games(&self) -> Result<Vec<OwnedProduct>> {
        let first = self.library_page(1).await?;
        let total_pages = first.total_pages.clamp(1, 500);
        let mut products = first.products;
        let limit = tokio::sync::Semaphore::new(6);
        let rest = futures_util::future::try_join_all((2..=total_pages).map(|p| {
            let limit = &limit;
            async move {
                let _permit = limit.acquire().await.map_err(|_| Error::Cancelled)?;
                self.library_page(p).await
            }
        }))
        .await?;
        for page in rest {
            products.extend(page.products);
        }
        products.retain(|p| !p.is_movie);
        products.sort_by_cached_key(|p| p.title.to_lowercase());
        products.dedup_by_key(|p| p.id);
        Ok(products)
    }

    async fn library_page(&self, page: u32) -> Result<LibraryPage> {
        let mut u = url("https://embed.gog.com/account/getFilteredProducts")?;
        u.query_pairs_mut()
            .append_pair("mediaType", "1")
            .append_pair("sortBy", "title")
            .append_pair("page", &page.to_string());
        self.get_json(u).await
    }

    pub async fn product(&self, id: u64) -> Result<ProductDetails> {
        let mut u = url(&format!("https://api.gog.com/products/{id}"))?;
        u.query_pairs_mut()
            .append_pair("expand", "downloads,description,expanded_dlcs")
            .append_pair("locale", "en-US");
        self.get_json(u).await
    }

    /// Plain-text summary from GOG's GamesDB. Public data: sent without the
    /// bearer token.
    pub async fn gamesdb_summary(&self, id: u64) -> Result<Option<String>> {
        #[derive(Deserialize)]
        struct Release {
            #[serde(default)]
            summary: Option<std::collections::HashMap<String, String>>,
            #[serde(default)]
            game: Option<GameEntry>,
        }
        #[derive(Deserialize)]
        struct GameEntry {
            #[serde(default)]
            summary: Option<std::collections::HashMap<String, String>>,
        }
        let u = url(&format!(
            "https://gamesdb.gog.com/platforms/gog/external_releases/{id}"
        ))?;
        let resp = self.http.get(u).send().await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(Error::Status(resp.status().as_u16()));
        }
        let body = resp.bytes().await?;
        if body.len() > 8 * 1024 * 1024 {
            return Err(Error::Api("GamesDB response too large".into()));
        }
        let r: Release = serde_json::from_slice(&body)?;
        let pick = |m: Option<std::collections::HashMap<String, String>>| {
            m.and_then(|mut m| m.remove("en-US").or_else(|| m.remove("*")))
        };
        let text = pick(r.summary).or_else(|| pick(r.game.and_then(|g| g.summary)));
        Ok(text
            .map(|t| strip_placeholders(&html_to_text(&t.replace("\r\n", "\n"))))
            .filter(|t| !t.is_empty()))
    }

    /// Resolve an installer file's API downlink to a CDN URL + checksum URL.
    pub async fn resolve_downlink(&self, api_downlink: &str) -> Result<ResolvedLink> {
        let u = http::parse_https(api_downlink)?;
        let r: RawDownlink = self.get_json(u).await?;
        let cdn = http::parse_https(&r.downlink)?;
        let checksum = if r.checksum.trim().is_empty() {
            None
        } else {
            Some(http::parse_https(&r.checksum)?)
        };
        Ok(ResolvedLink { cdn, checksum })
    }

    /// Fetch and parse GOG's checksum XML: whole-file MD5 and exact size.
    pub async fn fetch_checksum(&self, checksum_url: Url) -> Result<Checksum> {
        let resp = self.http.get(checksum_url).send().await?;
        if !resp.status().is_success() {
            return Ok(Checksum::default());
        }
        let body = resp.bytes().await?;
        if body.len() > 4 * 1024 * 1024 {
            return Err(Error::Api("checksum file too large".into()));
        }
        Ok(parse_checksum(&body))
    }
}

fn url(s: &str) -> Result<Url> {
    Url::parse(s).map_err(|_| Error::Api("bad URL".into()))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Checksum {
    pub md5: Option<String>,
    /// Exact byte size. (The products API rounds sizes to whole MiB, so
    /// this, or the CDN's Content-Length, is the only exact source.)
    pub size: Option<u64>,
}

/// Root element `<file ... md5="..." total_size="...">` of GOG's checksum XML.
pub fn parse_checksum(xml: &[u8]) -> Checksum {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e) | Event::Empty(e)) if e.name().as_ref() == "file" => {
                let mut out = Checksum::default();
                for attr in e.attributes().flatten() {
                    match attr.key.as_ref() {
                        "md5" => {
                            let v = attr.value.to_ascii_lowercase();
                            out.md5 = (v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit()))
                                .then_some(v);
                        }
                        "total_size" => {
                            out.size = attr.value.trim().parse().ok().filter(|&n| n > 0)
                        }
                        _ => {}
                    }
                }
                return out;
            }
            Ok(Event::Eof) | Err(_) => return Checksum::default(),
            _ => {}
        }
        buf.clear();
    }
}

pub struct ResolvedLink {
    pub cdn: Url,
    pub checksum: Option<Url>,
}

#[derive(Deserialize)]
struct RawDownlink {
    downlink: String,
    #[serde(default)]
    checksum: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LibraryPage {
    #[serde(default)]
    total_pages: u32,
    #[serde(default)]
    products: Vec<OwnedProduct>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedProduct {
    pub id: u64,
    pub title: String,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub works_on: WorksOn,
    #[serde(default)]
    pub is_movie: bool,
    #[serde(default)]
    pub dlc_count: u32,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct WorksOn {
    #[serde(default, rename = "Windows", alias = "windows")]
    pub windows: bool,
    #[serde(default, rename = "Mac", alias = "mac")]
    pub mac: bool,
    #[serde(default, rename = "Linux", alias = "linux")]
    pub linux: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProductDetails {
    pub id: u64,
    pub title: String,
    #[serde(default)]
    pub downloads: Downloads,
    #[serde(default)]
    pub description: Option<Description>,
    /// The game's DLC, with their own installers.
    #[serde(default)]
    pub expanded_dlcs: Vec<DlcProduct>,
}

/// One DLC of a game, as `expand=expanded_dlcs` lists it.
#[derive(Debug, Clone, Deserialize)]
pub struct DlcProduct {
    pub id: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub downloads: Downloads,
    #[serde(default)]
    pub links: ProductLinks,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProductLinks {
    /// The product's store page.
    #[serde(default)]
    pub product_card: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Downloads {
    #[serde(default)]
    pub installers: Vec<Installer>,
    /// Extras ("goodies"): manuals, soundtracks, artwork…
    #[serde(default)]
    pub bonus_content: Vec<BonusContent>,
}

/// One extra. Its sizes are rounded to whole MiB, like installers'.
#[derive(Debug, Clone, Deserialize)]
pub struct BonusContent {
    pub id: u64,
    #[serde(default)]
    pub name: String,
    /// "manuals", "audio", "wallpapers", …
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub total_size: u64,
    #[serde(default)]
    pub files: Vec<BonusFile>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BonusFile {
    pub id: u64,
    #[serde(default)]
    pub size: u64,
    pub downlink: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Description {
    #[serde(default)]
    pub lead: Option<String>,
    #[serde(default)]
    pub full: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Installer {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub os: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub language_full: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub total_size: u64,
    #[serde(default)]
    pub files: Vec<InstallerFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallerFile {
    pub id: String,
    #[serde(default)]
    pub size: u64,
    pub downlink: String,
}

/// GOG descriptions are HTML. The UI only ever gets plain text.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut tag = String::new();
    for c in html.chars() {
        match (in_tag, c) {
            (false, '<') => {
                in_tag = true;
                tag.clear();
            }
            (true, '>') => {
                in_tag = false;
                let t = tag
                    .trim_start_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(
                    t.as_str(),
                    "br" | "p" | "div" | "li" | "h1" | "h2" | "h3" | "h4" | "ul"
                ) {
                    out.push('\n');
                }
            }
            (true, c) => tag.push(c),
            (false, c) => out.push(c),
        }
    }
    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&rsquo;", "’")
        .replace("&ndash;", "–")
        .replace("&mdash;", "—")
        .replace("&amp;", "&");
    let mut lines: Vec<&str> = decoded.lines().map(str::trim).collect();
    lines.dedup_by(|a, b| a.is_empty() && b.is_empty());
    lines.join("\n").trim().to_owned()
}

/// Drop GOG's untranslated localization keys (e.g. `product_description_1413291984`)
/// which some products return instead of text.
pub fn strip_placeholders(text: &str) -> String {
    let is_key = |line: &str| {
        let l = line.trim();
        l.rsplit_once('_').is_some_and(|(prefix, num)| {
            !num.is_empty()
                && num.bytes().all(|b| b.is_ascii_digit())
                && !prefix.is_empty()
                && prefix.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        })
    };
    let kept: Vec<&str> = text.lines().filter(|l| !is_key(l)).collect();
    let mut out: Vec<&str> = Vec::with_capacity(kept.len());
    for l in kept {
        // collapse runs of blank lines left behind by removed keys
        if !(l.trim().is_empty() && out.last().is_none_or(|p| p.trim().is_empty())) {
            out.push(l);
        }
    }
    out.join("\n").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live check against GOG (network). Run with `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn live_gamesdb_fallback_for_doom() {
        let api = GogClient::new(
            crate::http::client().unwrap(),
            crate::auth::TokenStore::new("goggles-test"),
        );
        let text = api.gamesdb_summary(1413291984).await.unwrap().unwrap();
        assert!(text.contains("id Software"), "{text}");
        assert!(!text.contains("product_description"));
    }

    #[test]
    fn placeholder_keys_are_removed() {
        let raw = html_to_text(
            "product_description_1413291984\n<br>product_feature_1413291984\n<br>\n<ul><li>product_feature_1413291984</li></ul>",
        );
        assert_eq!(strip_placeholders(&raw), "");
        assert_eq!(
            strip_placeholders("Real text\nproduct_feature_12\nMore"),
            "Real text\nMore"
        );
        // Normal prose that merely ends in a number stays.
        assert_eq!(strip_placeholders("Released in 1993"), "Released in 1993");
        assert_eq!(strip_placeholders("Episode_2"), "Episode_2");
    }

    #[test]
    fn checksum_xml() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<file name="setup_x.exe" available="1" notavailablemsg="" md5="0123456789ABCDEF0123456789abcdef" chunks="2" timestamp="2020-01-01" total_size="20">
  <chunk id="0" from="0" to="9" method="md5">aaaa</chunk>
</file>"#;
        let c = parse_checksum(xml);
        assert_eq!(c.md5.as_deref(), Some("0123456789abcdef0123456789abcdef"));
        assert_eq!(c.size, Some(20));
        assert_eq!(
            parse_checksum(b"<file md5=\"nothex\"/>"),
            Checksum::default()
        );
        assert_eq!(parse_checksum(b"garbage"), Checksum::default());
    }

    #[test]
    fn library_page_parses() {
        let json = r#"{"page":1,"totalPages":3,"products":[
            {"id":1207658924,"title":"Unreal Gold","image":"//images-1.gog-statics.com/abc","slug":"unreal_gold",
             "category":"Shooter","worksOn":{"Windows":true,"Mac":false,"Linux":false},"isMovie":false,"rating":0,
             "extraField":{"ignored":true}}]}"#;
        let p: LibraryPage = serde_json::from_str(json).unwrap();
        assert_eq!(p.total_pages, 3);
        assert_eq!(p.products[0].id, 1207658924);
        assert!(p.products[0].works_on.windows);
    }

    #[test]
    fn product_parses() {
        let json = r#"{"id":5,"title":"X","downloads":{"installers":[{"id":"installer_linux_en","name":"X","os":"linux",
            "language":"en","language_full":"English","version":"1.2","total_size":100,
            "files":[{"id":"en3installer0","size":100,"downlink":"https://api.gog.com/products/5/downlink/installer/en3installer0"}]}],
            "patches":[]},"description":{"lead":"<b>Hi</b>","full":null}}"#;
        let p: ProductDetails = serde_json::from_str(json).unwrap();
        assert_eq!(p.downloads.installers[0].files.len(), 1);
    }

    #[test]
    fn extras_parse() {
        // Shape from api.gog.com/products/1207658695?expand=downloads.
        let json = r#"{"id":5,"title":"X","downloads":{"installers":[],"bonus_content":[
            {"id":6003,"name":"comic book","type":"artworks","count":1,"total_size":12582912,
             "files":[{"id":6003,"size":12582912,"downlink":"https://api.gog.com/products/5/downlink/product_bonus/6003"}]},
            {"id":7,"name":"","type":"audio","count":0,"total_size":0,"files":[]}]}}"#;
        let p: ProductDetails = serde_json::from_str(json).unwrap();
        let b = &p.downloads.bonus_content;
        assert_eq!(b.len(), 2);
        assert_eq!(
            (b[0].id, b[0].kind.as_str(), b[0].files[0].id),
            (6003, "artworks", 6003)
        );
        assert!(b[1].files.is_empty());
    }

    #[test]
    fn html_stripping() {
        assert_eq!(
            html_to_text("<p>Hello &amp; <b>welcome</b></p><script>x</script>"),
            "Hello & welcome\nx"
        );
        assert_eq!(html_to_text("a<br>b"), "a\nb");
    }
}
