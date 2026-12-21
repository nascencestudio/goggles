//! ProtonDB ratings for games that need Proton.
//!
//! ProtonDB knows games by their Steam app ID, so GOG's GamesDB (which lists
//! a game's releases on other stores) gives the Steam ID first. Both are
//! public and sent without credentials: ProtonDB only learns that this IP
//! asked about one game. The rating is the Steam version's; GOG's build
//! usually behaves the same. ProtonDB's summary endpoint is the one its own
//! site uses; it isn't documented, so anything unexpected means no rating.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::{Error, Result};
use crate::fsutil;

/// How long an answer (a rating, or that there's none) is kept.
const TTL_SECS: u64 = 24 * 60 * 60;
const MAX_BODY: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rating {
    pub steam_id: u64,
    /// "platinum", "gold", "silver", "bronze", "borked" or "pending".
    pub tier: String,
    /// "strong", "good", "moderate", "low", …
    pub confidence: String,
    /// Reports it's based on.
    pub total: u32,
}

impl Rating {
    /// The game's page on ProtonDB.
    pub fn url(&self) -> String {
        format!("https://www.protondb.com/app/{}", self.steam_id)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct CacheFile {
    /// GOG ID → (when asked, the answer).
    games: HashMap<u64, (u64, Option<Rating>)>,
}

pub struct ProtonDb {
    http: reqwest::Client,
    file: PathBuf,
    cache: Mutex<CacheFile>,
}

impl ProtonDb {
    pub fn new(http: reqwest::Client, file: PathBuf) -> Self {
        let cache = fsutil::load_json_or_default(&file);
        ProtonDb {
            http,
            file,
            cache: Mutex::new(cache),
        }
    }

    /// The rating of GOG game `gog_id`, if it's on Steam and ProtonDB has
    /// one. Answers are cached for a day, "none" included.
    pub async fn rating(&self, gog_id: u64) -> Result<Option<Rating>> {
        let now = crate::auth::now();
        if let Some((at, r)) = self.lock().games.get(&gog_id)
            && now.saturating_sub(*at) < TTL_SECS
        {
            return Ok(r.clone());
        }
        let rating = match self.steam_id(gog_id).await? {
            Some(steam) => self.summary(steam).await?,
            None => None,
        };
        let mut c = self.lock();
        c.games
            .retain(|_, (at, _)| now.saturating_sub(*at) < TTL_SECS);
        c.games.insert(gog_id, (now, rating.clone()));
        if let Err(e) = fsutil::save_json(&self.file, &*c) {
            tracing::warn!("couldn't save the ProtonDB cache: {e}");
        }
        Ok(rating)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CacheFile> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn steam_id(&self, gog_id: u64) -> Result<Option<u64>> {
        #[derive(Deserialize)]
        struct Release {
            #[serde(default)]
            game: Option<Game>,
        }
        #[derive(Deserialize)]
        struct Game {
            #[serde(default)]
            releases: Vec<External>,
        }
        #[derive(Deserialize)]
        struct External {
            #[serde(default)]
            platform_id: String,
            #[serde(default)]
            external_id: String,
        }
        let u = url(&format!(
            "https://gamesdb.gog.com/platforms/gog/external_releases/{gog_id}"
        ))?;
        let Some(r) = self.get::<Release>(u).await? else {
            return Ok(None);
        };
        Ok(r.game.and_then(|g| {
            g.releases
                .into_iter()
                .find(|x| x.platform_id == "steam")
                .and_then(|x| x.external_id.parse().ok())
        }))
    }

    async fn summary(&self, steam_id: u64) -> Result<Option<Rating>> {
        #[derive(Deserialize)]
        struct Summary {
            #[serde(default)]
            tier: String,
            #[serde(default)]
            confidence: String,
            #[serde(default)]
            total: u32,
        }
        let u = url(&format!(
            "https://www.protondb.com/api/v1/reports/summaries/{steam_id}.json"
        ))?;
        Ok(self
            .get::<Summary>(u)
            .await?
            .and_then(|s| rating_from(steam_id, s.tier, s.confidence, s.total)))
    }

    /// A public GET: no credentials (the client keeps no cookies), bounded
    /// size; a 404 is "nothing known".
    async fn get<T: serde::de::DeserializeOwned>(&self, u: Url) -> Result<Option<T>> {
        let resp = self.http.get(u).send().await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(Error::Status(resp.status().as_u16()));
        }
        let body = resp.bytes().await?;
        if body.len() > MAX_BODY {
            return Err(Error::Api("response too large".into()));
        }
        Ok(Some(serde_json::from_slice(&body)?))
    }
}

/// Only known tiers make a rating; anything else (a renamed field, a new
/// tier) shows nothing rather than something odd.
fn rating_from(steam_id: u64, tier: String, confidence: String, total: u32) -> Option<Rating> {
    let tier = tier.to_ascii_lowercase();
    let known = ["platinum", "gold", "silver", "bronze", "borked", "pending"];
    known.contains(&tier.as_str()).then(|| Rating {
        steam_id,
        tier,
        confidence: confidence
            .chars()
            .filter(char::is_ascii_alphabetic)
            .take(16)
            .collect::<String>()
            .to_ascii_lowercase(),
        total,
    })
}

fn url(s: &str) -> Result<Url> {
    Url::parse(s).map_err(|_| Error::Api("bad URL".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_tiers() {
        let r = rating_from(20900, "Gold".into(), "strong".into(), 380).unwrap();
        assert_eq!(r.tier, "gold");
        assert_eq!(r.url(), "https://www.protondb.com/app/20900");
        assert!(rating_from(1, "<script>".into(), String::new(), 1).is_none());
        assert!(rating_from(1, String::new(), String::new(), 0).is_none());
        let r = rating_from(1, "silver".into(), "very <b>good".into(), 2).unwrap();
        assert_eq!(r.confidence, "verybgood");
    }

    /// The Witcher (GOG) → Steam 20900 → a ProtonDB rating; Diablo isn't on
    /// Steam. `cargo test -p goggles-core live_protondb -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "network"]
    async fn live_protondb() {
        let dir = std::env::temp_dir().join(format!("goggles-protondb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = ProtonDb::new(crate::http::client().unwrap(), dir.join("protondb.json"));
        let r = db.rating(1_207_658_924).await.unwrap().expect("rated");
        println!("{r:?}");
        assert_eq!(r.steam_id, 20900);
        assert!(r.total > 0);
        assert_eq!(db.rating(1_412_601_690).await.unwrap(), None);
        // Second time from the cache file.
        let again = ProtonDb::new(crate::http::client().unwrap(), dir.join("protondb.json"));
        assert_eq!(again.lock().games.len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }
}
