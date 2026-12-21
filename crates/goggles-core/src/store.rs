//! The store side of GOG: the user's wishlist and catalog search.
//!
//! Only the wishlist itself needs the session (embed.gog.com, unofficial
//! endpoints known from gogapidocs). Titles, covers, prices and search are
//! public data, fetched without the bearer token.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use url::Url;

use crate::api::{self, GogClient, WorksOn};
use crate::error::{Error, Result};
use crate::http;

/// A game as the store shows it.
#[derive(Debug, Clone)]
pub struct StoreItem {
    pub id: u64,
    pub title: String,
    /// The game's page on gog.com, checked to be one.
    pub url: Option<String>,
    pub platforms: WorksOn,
    pub price: Option<Price>,
    pub has_cover: bool,
}

/// A price, formatted for display ("$7.49").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Price {
    pub now: String,
    pub base: String,
    /// Percent off, when on sale.
    pub discount: Option<u8>,
    pub free: bool,
}

/// One product as `api.gog.com/products?ids=` lists it.
#[derive(Deserialize)]
struct Brief {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    content_system_compatibility: Systems,
    #[serde(default)]
    links: Links,
    #[serde(default)]
    images: Images,
}

/// The products API names macOS `osx`.
#[derive(Deserialize, Default)]
struct Systems {
    #[serde(default)]
    windows: bool,
    #[serde(default)]
    osx: bool,
    #[serde(default)]
    linux: bool,
}

#[derive(Deserialize, Default)]
struct Links {
    #[serde(default)]
    product_card: String,
}

#[derive(Deserialize, Default)]
struct Images {
    #[serde(default)]
    logo: String,
}

/// Products looked up at once (GOG's limit for `?ids=`).
const BATCH: usize = 50;
/// More than anyone's wishlist; keeps a bad response from fanning out.
const MAX_ITEMS: usize = 5000;
const MAX_BODY: usize = 16 * 1024 * 1024;

/// The IDs on the user's wishlist.
pub async fn wishlist_ids(api: &GogClient) -> Result<Vec<u64>> {
    let v: serde_json::Value = api
        .get_json(api_url("https://embed.gog.com/user/wishlist.json")?)
        .await?;
    parse_wishlist(&v).ok_or_else(|| Error::Api("wishlist".into()))
}

/// Add or remove a game; returns the wishlist as it now stands.
pub async fn set_wishlisted(api: &GogClient, id: u64, on: bool) -> Result<Vec<u64>> {
    let verb = if on { "add" } else { "remove" };
    let u = api_url(&format!("https://embed.gog.com/user/wishlist/{verb}/{id}"))?;
    let bytes = api.get_authed(u).await?.bytes().await?;
    // GOG answers with the new list; if that ever changes, ask for it.
    let parsed = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|v| parse_wishlist(&v));
    let ids = match parsed {
        Some(ids) => ids,
        None => wishlist_ids(api).await?,
    };
    if ids.contains(&id) != on {
        return Err(Error::Api(format!("GOG didn't {verb} the game")));
    }
    Ok(ids)
}

/// `{"wishlist": {"<id>": true, …}}`. PHP sends an empty map as `[]`.
fn parse_wishlist(v: &serde_json::Value) -> Option<Vec<u64>> {
    let list = v.get("wishlist")?;
    let mut ids: Vec<u64> = match list {
        serde_json::Value::Object(m) => m
            .iter()
            .filter(|(_, on)| on.as_bool() != Some(false))
            .filter_map(|(k, _)| k.parse().ok())
            .collect(),
        serde_json::Value::Array(a) => a
            .iter()
            .filter_map(|x| x.as_u64().or_else(|| x.as_str()?.parse().ok()))
            .collect(),
        _ => return None,
    };
    ids.sort_unstable();
    ids.dedup();
    ids.truncate(MAX_ITEMS);
    Some(ids)
}

/// Titles, covers and store pages for `ids`, in no particular order. IDs
/// GOG no longer lists are left out. Also returns each one's cover base.
pub async fn products(
    api: &GogClient,
    ids: &[u64],
) -> Result<(Vec<StoreItem>, HashMap<u64, String>)> {
    let limit = tokio::sync::Semaphore::new(4);
    let pages = futures_util::future::try_join_all(ids.chunks(BATCH).map(|chunk| {
        let limit = &limit;
        async move {
            let _permit = limit.acquire().await.map_err(|_| Error::Cancelled)?;
            let list: Vec<_> = chunk.iter().map(u64::to_string).collect();
            let mut u = api_url("https://api.gog.com/products")?;
            u.query_pairs_mut()
                .append_pair("ids", &list.join(","))
                .append_pair("locale", "en-US");
            get_public::<Vec<Brief>>(api, u).await
        }
    }))
    .await?;
    let wanted: HashSet<u64> = ids.iter().copied().collect();
    let mut items = Vec::new();
    let mut covers = HashMap::new();
    for b in pages.into_iter().flatten() {
        if !wanted.contains(&b.id) {
            continue;
        }
        let cover = cover_base(&b.images.logo);
        if let Some(c) = &cover {
            covers.insert(b.id, c.clone());
        }
        items.push(StoreItem {
            id: b.id,
            title: b.title,
            url: store_url(&b.links.product_card),
            platforms: WorksOn {
                windows: b.content_system_compatibility.windows,
                mac: b.content_system_compatibility.osx,
                linux: b.content_system_compatibility.linux,
            },
            price: None,
            has_cover: cover.is_some(),
        });
    }
    Ok((items, covers))
}

/// Prices in `country` (an ISO code, e.g. "US"), in its default currency.
pub async fn prices(api: &GogClient, ids: &[u64], country: &str) -> Result<HashMap<u64, Price>> {
    #[derive(Deserialize)]
    struct Resp {
        #[serde(rename = "_embedded")]
        embedded: Embedded,
    }
    #[derive(Deserialize)]
    struct Embedded {
        #[serde(default)]
        items: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        #[serde(rename = "_embedded")]
        embedded: ItemEmbedded,
    }
    #[derive(Deserialize)]
    struct ItemEmbedded {
        #[serde(default)]
        prices: Vec<RawPrice>,
        product: ProductRef,
    }
    #[derive(Deserialize)]
    struct RawPrice {
        #[serde(rename = "basePrice")]
        base: String,
        #[serde(rename = "finalPrice")]
        now: String,
    }
    #[derive(Deserialize)]
    struct ProductRef {
        id: u64,
    }
    if !valid_country(country) {
        return Ok(HashMap::new());
    }
    let mut out = HashMap::new();
    for chunk in ids.chunks(BATCH) {
        let list: Vec<_> = chunk.iter().map(u64::to_string).collect();
        let mut u = api_url("https://api.gog.com/products/prices")?;
        u.query_pairs_mut()
            .append_pair("ids", &list.join(","))
            .append_pair("countryCode", country);
        let r: Resp = get_public(api, u).await?;
        for item in r.embedded.items {
            // The first price is the country's own currency.
            if let Some(p) = item.embedded.prices.first()
                && let Some(price) = price_from_minor(&p.now, &p.base)
            {
                out.insert(item.embedded.product.id, price);
            }
        }
    }
    Ok(out)
}

/// Games and packs matching `query` in GOG's catalog, best first. Prices
/// come in the catalog's own formatting.
pub async fn search(
    api: &GogClient,
    query: &str,
    country: Option<&str>,
) -> Result<(Vec<StoreItem>, HashMap<u64, String>)> {
    #[derive(Deserialize)]
    struct Resp {
        #[serde(default)]
        products: Vec<Hit>,
    }
    #[derive(Deserialize)]
    struct Hit {
        id: String,
        #[serde(default)]
        title: String,
        #[serde(default, rename = "storeLink")]
        store_link: String,
        #[serde(default, rename = "coverHorizontal")]
        cover: String,
        #[serde(default, rename = "operatingSystems")]
        systems: Vec<String>,
        #[serde(default)]
        price: Option<HitPrice>,
    }
    #[derive(Deserialize)]
    struct HitPrice {
        #[serde(default)]
        r#final: String,
        #[serde(default)]
        base: String,
        #[serde(default)]
        discount: Option<String>,
    }
    let query: String = query.trim().chars().take(100).collect();
    if query.is_empty() {
        return Ok(Default::default());
    }
    let mut u = api_url("https://catalog.gog.com/v1/catalog")?;
    {
        let mut q = u.query_pairs_mut();
        q.append_pair("query", &format!("like:{query}"))
            .append_pair("limit", "24")
            .append_pair("order", "desc:score")
            .append_pair("productType", "in:game,pack")
            .append_pair("locale", "en-US");
        if let Some(c) = country.filter(|c| valid_country(c)) {
            q.append_pair("countryCode", c);
        }
    }
    let r: Resp = get_public(api, u).await?;
    let mut items = Vec::new();
    let mut covers = HashMap::new();
    for h in r.products {
        let Ok(id) = h.id.parse::<u64>() else {
            continue;
        };
        let cover = cover_base(&h.cover);
        if let Some(c) = &cover {
            covers.insert(id, c.clone());
        }
        let has = |os: &str| h.systems.iter().any(|s| s == os);
        items.push(StoreItem {
            id,
            title: h.title,
            url: store_url(&h.store_link),
            platforms: WorksOn {
                windows: has("windows"),
                mac: has("osx"),
                linux: has("linux"),
            },
            price: h.price.and_then(|p| {
                if p.r#final.is_empty() {
                    return None;
                }
                let discount = p
                    .discount
                    .as_deref()
                    .and_then(|d| d.trim_start_matches('-').trim_end_matches('%').parse().ok())
                    .filter(|&d: &u8| d > 0 && d <= 100);
                let free = p.r#final.chars().all(|c| !c.is_ascii_digit() || c == '0');
                Some(Price {
                    now: p.r#final,
                    base: p.base,
                    discount,
                    free,
                })
            }),
            has_cover: cover.is_some(),
        });
    }
    Ok((items, covers))
}

/// What a store game's side panel shows beyond its card.
#[derive(Debug, Clone, Default)]
pub struct StoreDetails {
    pub description: String,
    /// GOG's tags, most relevant first ("Role-playing", "Action").
    pub genres: Vec<String>,
    pub developer: Option<String>,
    pub publisher: Option<String>,
    /// Release year.
    pub released: Option<String>,
}

/// A store game's description and credits (public v2 API, no token). An
/// empty description falls back to GamesDB, as the library's does.
pub async fn details(api: &GogClient, id: u64) -> Result<StoreDetails> {
    #[derive(Deserialize)]
    struct Resp {
        #[serde(default)]
        description: Option<String>,
        #[serde(rename = "_embedded")]
        embedded: Embedded,
    }
    #[derive(Deserialize)]
    struct Embedded {
        #[serde(default)]
        product: Option<Product>,
        #[serde(default)]
        developers: Vec<Named>,
        #[serde(default)]
        publisher: Option<Named>,
        #[serde(default)]
        tags: Vec<Named>,
    }
    #[derive(Deserialize)]
    struct Product {
        #[serde(default, rename = "globalReleaseDate")]
        released: Option<String>,
    }
    #[derive(Deserialize)]
    struct Named {
        #[serde(default)]
        name: String,
    }
    let mut u = api_url(&format!("https://api.gog.com/v2/games/{id}"))?;
    u.query_pairs_mut().append_pair("locale", "en-US");
    let r: Resp = get_public(api, u).await?;
    let mut description = r
        .description
        .map(|h| api::strip_placeholders(&api::html_to_text(&h.replace("\r\n", "\n"))))
        .unwrap_or_default();
    if description.trim().is_empty() {
        description = api
            .gamesdb_summary(id)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
    }
    let named = |n: Named| Some(n.name).filter(|s| !s.trim().is_empty());
    let developers: Vec<String> = r
        .embedded
        .developers
        .into_iter()
        .filter_map(named)
        .collect();
    Ok(StoreDetails {
        description: description.trim().to_string(),
        genres: r
            .embedded
            .tags
            .into_iter()
            .filter_map(named)
            .take(3)
            .collect(),
        developer: (!developers.is_empty()).then(|| developers.join(", ")),
        publisher: r.embedded.publisher.and_then(named),
        released: r
            .embedded
            .product
            .and_then(|p| p.released)
            .and_then(|d| d.get(..4).map(str::to_owned))
            .filter(|y| y.bytes().all(|b| b.is_ascii_digit())),
    })
}

/// A public JSON request: no credentials, bounded size.
async fn get_public<T: DeserializeOwned>(api: &GogClient, u: Url) -> Result<T> {
    let resp = api.http().get(u).send().await?;
    if !resp.status().is_success() {
        return Err(Error::Status(resp.status().as_u16()));
    }
    let body = resp.bytes().await?;
    if body.len() > MAX_BODY {
        return Err(Error::Api("response too large".into()));
    }
    Ok(serde_json::from_slice(&body)?)
}

fn api_url(s: &str) -> Result<Url> {
    Url::parse(s).map_err(|_| Error::Api("bad URL".into()))
}

fn valid_country(c: &str) -> bool {
    c.len() == 2 && c.bytes().all(|b| b.is_ascii_uppercase())
}

/// The image base the cover cache wants ("https://images-N…/<hash>"), from
/// a product logo ("…/<hash>_glx_logo.jpg") or a catalog cover
/// ("…/<hash>.png"). Only GOG's image hosts.
fn cover_base(image: &str) -> Option<String> {
    if image.is_empty() {
        return None;
    }
    let u = http::parse_https(image).ok()?;
    if !http::is_gog_image_host(&u) {
        return None;
    }
    let s = u.as_str();
    let s = s.split(['?', '#']).next().unwrap_or(s);
    let (dir, file) = s.rsplit_once('/')?;
    let stem = file.split(['.', '_']).next()?;
    (stem.len() >= 32 && stem.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("{dir}/{stem}"))
}

/// A game page on gog.com, or nothing: only these are ever opened.
pub(crate) fn store_url(raw: &str) -> Option<String> {
    let u = http::parse_https(raw).ok()?;
    let ok = u.host_str() == Some("www.gog.com")
        && u.port().is_none()
        && u.username().is_empty()
        && u.password().is_none();
    ok.then(|| u.to_string())
}

/// From the prices API's minor units ("749 USD").
fn price_from_minor(now: &str, base: &str) -> Option<Price> {
    let parse = |s: &str| {
        let (n, cur) = s.trim().split_once(' ')?;
        Some((n.parse::<u64>().ok()?, cur.to_owned()))
    };
    let (n, cur) = parse(now)?;
    let (b, _) = parse(base).unwrap_or((n, cur.clone()));
    let discount = (b > n && b > 0)
        .then(|| (((b - n) * 100 + b / 2) / b).min(100) as u8)
        .filter(|&d| d > 0);
    Some(Price {
        now: money(n, &cur),
        base: money(b, &cur),
        discount,
        free: n == 0,
    })
}

fn money(minor: u64, currency: &str) -> String {
    let amount = format!("{}.{:02}", minor / 100, minor % 100);
    match currency {
        "USD" => format!("${amount}"),
        "EUR" => format!("€{amount}"),
        "GBP" => format!("£{amount}"),
        "AUD" => format!("A${amount}"),
        "CAD" => format!("C${amount}"),
        "BRL" => format!("R${amount}"),
        "PLN" => format!("{amount} zł"),
        c => format!("{amount} {c}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> std::sync::Arc<GogClient> {
        GogClient::new(
            crate::http::client().unwrap(),
            crate::auth::TokenStore::new("goggles"),
        )
    }

    /// The public lookups against GOG's live API.
    /// `cargo test -p goggles-core live_store_public -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "network"]
    async fn live_store_public() {
        let api = client();
        // The Witcher (no Linux build), Hollow Knight (Linux), and an ID
        // that isn't a product.
        let ids = [1_207_658_924, 1_308_320_804, 999_999_999_999];
        let (items, covers) = products(&api, &ids).await.unwrap();
        println!("{items:#?}");
        assert_eq!(items.len(), 2);
        let hk = items.iter().find(|i| i.id == 1_308_320_804).unwrap();
        assert!(hk.platforms.linux && hk.platforms.windows && hk.platforms.mac);
        assert!(
            hk.url
                .as_deref()
                .unwrap()
                .starts_with("https://www.gog.com/")
        );
        assert!(covers.contains_key(&hk.id));
        let p = prices(&api, &ids, "US").await.unwrap();
        println!("{p:#?}");
        assert!(p[&hk.id].now.starts_with('$'));
        let d = details(&api, 1_207_658_924).await.unwrap();
        println!("{d:#?}");
        assert!(d.description.contains("Geralt"));
        assert!(!d.description.contains('<'));
        assert_eq!(d.released.as_deref(), Some("2007"));
        assert!(d.developer.is_some() && !d.genres.is_empty());
        let (hits, _) = search(&api, "hollow knight", Some("US")).await.unwrap();
        println!("{hits:#?}");
        assert!(hits.iter().any(|h| h.id == hk.id && h.price.is_some()));
    }

    /// Reads the wishlist and the account's country; changes nothing.
    /// Quit Goggles first (the sign-in here rotates the refresh token).
    /// `cargo test -p goggles-core live_wishlist -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "uses the signed-in GOG account"]
    async fn live_wishlist_read() {
        let api = client();
        assert!(api.restore().await.unwrap(), "not signed in");
        let country = api.account().await.unwrap().country;
        println!("country: {country:?}");
        let ids = wishlist_ids(&api).await.unwrap();
        println!("{} on the wishlist: {ids:?}", ids.len());
        let (items, _) = products(&api, &ids).await.unwrap();
        for i in &items {
            println!("  {} {}", i.id, i.title);
        }
    }

    #[test]
    fn wishlist_shapes() {
        let v = serde_json::json!({"wishlist": {"12": true, "5": true, "x": true, "7": false}});
        assert_eq!(parse_wishlist(&v), Some(vec![5, 12]));
        assert_eq!(
            parse_wishlist(&serde_json::json!({"wishlist": []})),
            Some(vec![])
        );
        assert_eq!(parse_wishlist(&serde_json::json!({"other": 1})), None);
    }

    #[test]
    fn cover_bases() {
        let h = "37d4a208d1f5bb0e163da540ac894ba46a7d566ede31aaaefc74bbcd46ebd190";
        assert_eq!(
            cover_base(&format!("//images-1.gog-statics.com/{h}_glx_logo.jpg")).as_deref(),
            Some(format!("https://images-1.gog-statics.com/{h}").as_str())
        );
        assert_eq!(
            cover_base(&format!("https://images.gog-statics.com/{h}.png")).as_deref(),
            Some(format!("https://images.gog-statics.com/{h}").as_str())
        );
        assert_eq!(cover_base(&format!("https://evil.example/{h}.png")), None);
        assert_eq!(cover_base("https://images.gog-statics.com/short.png"), None);
        assert_eq!(cover_base(""), None);
    }

    #[test]
    fn store_urls() {
        assert_eq!(
            store_url("https://www.gog.com/en/game/fallout").as_deref(),
            Some("https://www.gog.com/en/game/fallout")
        );
        assert!(store_url("https://www.gog.com.evil.net/game/x").is_none());
        assert!(store_url("https://user@www.gog.com/game/x").is_none());
        assert!(store_url("http://www.gog.com/game/x").is_none());
        assert!(store_url("javascript:alert(1)").is_none());
        assert!(store_url("").is_none());
    }

    #[test]
    fn prices_from_minor_units() {
        let p = price_from_minor("749 USD", "1499 USD").unwrap();
        assert_eq!((p.now.as_str(), p.base.as_str()), ("$7.49", "$14.99"));
        assert_eq!(p.discount, Some(50));
        let p = price_from_minor("999 EUR", "999 EUR").unwrap();
        assert_eq!((p.now.as_str(), p.discount), ("€9.99", None));
        assert!(price_from_minor("0 USD", "0 USD").unwrap().free);
        assert!(price_from_minor("abc", "1 USD").is_none());
    }
}
