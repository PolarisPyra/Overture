//! Wikidata entities, Wikipedia page summaries and Wikimedia Commons image links.

// Rust guideline compliant 2026-10-09

use serde_json::Value;

use crate::error::Error;
use crate::http::{Http, encode, join};
use crate::json::{list, text};

/// The Wikidata site.
pub const WIKIDATA_URL: &str = "https://www.wikidata.org";

/// The Wikipedia site, with `{lang}` standing for the language edition.
pub const WIKIPEDIA_URL: &str = "https://{lang}.wikipedia.org";

/// The Commons page redirecting to a file's image, resized by a `width` query parameter.
pub const COMMONS_FILE_URL: &str = "https://commons.wikimedia.org/wiki/Special:FilePath";

/// The parts of a Wikidata item this crate uses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entity {
    pub id: String,
    /// Article titles by site, such as (`enwiki`, `Nirvana (band)`).
    pub sitelinks: Vec<(String, String)>,
    /// The Commons file name of the item's image (property P18).
    pub image: Option<String>,
}

impl Entity {
    /// Returns the title of the Wikipedia article in `language`, if there is one.
    #[must_use]
    pub fn wikipedia_title(&self, language: &str) -> Option<&str> {
        let site = format!("{language}wiki");
        self.sitelinks
            .iter()
            .find(|(name, _)| *name == site)
            .map(|(_, title)| title.as_str())
    }
}

/// The lead section of a Wikipedia article.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub title: String,
    /// The plain-text introduction.
    pub extract: String,
    /// The article's address, for attribution.
    pub url: Option<String>,
    pub thumbnail: Option<String>,
    pub image: Option<String>,
}

/// A client for Wikidata, Wikipedia and Commons.
#[derive(Clone, Debug)]
pub struct Wikimedia {
    http: Http,
    wikidata_url: String,
    wikipedia_url: String,
    commons_url: String,
}

impl Default for Wikimedia {
    fn default() -> Self {
        Self::new()
    }
}

/// Splits a Wikipedia article URL into its language and title.
///
/// `https://en.wikipedia.org/wiki/Nirvana_(band)` gives (`en`, `Nirvana (band)`).
#[must_use]
pub fn parse_wikipedia_url(url: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let language = host.strip_suffix(".wikipedia.org")?;
    let language = language.strip_suffix(".m").unwrap_or(language);
    let encoded = parsed.path().strip_prefix("/wiki/")?;
    let title =
        url::form_urlencoded::parse(format!("t={}", encoded.replace('+', "%2B")).as_bytes())
            .next()
            .map(|(_, title)| title.replace('_', " "))?;
    (!title.is_empty()).then(|| (language.to_owned(), title))
}

impl Wikimedia {
    /// Creates a client for the public Wikimedia sites.
    #[must_use]
    pub fn new() -> Self {
        Self {
            http: Http::new(),
            wikidata_url: WIKIDATA_URL.to_owned(),
            wikipedia_url: WIKIPEDIA_URL.to_owned(),
            commons_url: COMMONS_FILE_URL.to_owned(),
        }
    }

    /// Points the client at other servers; `wikipedia_url` must contain `{lang}`.
    #[must_use]
    pub fn with_endpoints(
        mut self,
        wikidata_url: impl Into<String>,
        wikipedia_url: impl Into<String>,
        commons_url: impl Into<String>,
    ) -> Self {
        self.wikidata_url = wikidata_url.into();
        self.wikipedia_url = wikipedia_url.into();
        self.commons_url = commons_url.into();
        self
    }

    /// Uses `http` for requests, sharing its connection pool.
    #[must_use]
    pub fn with_http(mut self, http: Http) -> Self {
        self.http = http;
        self
    }

    /// Fetches a Wikidata item by id, such as `Q11649`.
    ///
    /// # Errors
    ///
    /// Fails when Wikidata cannot be reached or does not know the id.
    pub fn entity(&self, id: &str) -> Result<Entity, Error> {
        let url = join(
            &self.wikidata_url,
            &format!("wiki/Special:EntityData/{}.json", encode(id)),
        );
        let answer = self.http.get_json(&url, &[], &[])?;
        parse_entity(&answer).ok_or_else(|| Error::parse("Wikidata returned no entity"))
    }

    /// Fetches the summary of a Wikipedia article.
    ///
    /// Returns `None` for missing articles and disambiguation pages, which describe several
    /// subjects and are never the right biography.
    ///
    /// # Errors
    ///
    /// Fails when Wikipedia cannot be reached.
    pub fn summary(&self, language: &str, title: &str) -> Result<Option<Summary>, Error> {
        let base = self.wikipedia_url.replace("{lang}", language);
        let url = join(
            &base,
            &format!(
                "api/rest_v1/page/summary/{}",
                encode(&title.replace(' ', "_"))
            ),
        );
        let answer = match self.http.get_json(&url, &[], &[]) {
            Ok(answer) => answer,
            Err(error) if error.is_not_found() => return Ok(None),
            Err(error) => return Err(error),
        };
        if text(answer.get("type")).as_deref() == Some("disambiguation") {
            return Ok(None);
        }
        let Some(extract) = text(answer.get("extract")) else {
            return Ok(None);
        };
        Ok(Some(Summary {
            title: text(answer.get("title")).unwrap_or_else(|| title.to_owned()),
            extract,
            url: answer
                .get("content_urls")
                .and_then(|urls| urls.get("desktop"))
                .and_then(|desktop| text(desktop.get("page"))),
            thumbnail: answer.get("thumbnail").and_then(|t| text(t.get("source"))),
            image: answer
                .get("originalimage")
                .and_then(|i| text(i.get("source"))),
        }))
    }

    /// Returns a direct link to a Commons file scaled to `width` pixels.
    #[must_use]
    pub fn commons_image_url(&self, file: &str, width: u32) -> String {
        let name = file.strip_prefix("File:").unwrap_or(file).replace(' ', "_");
        format!("{}?width={width}", join(&self.commons_url, &encode(&name)))
    }
}

fn parse_entity(answer: &Value) -> Option<Entity> {
    // Redirected ids answer under the target id, so take whichever entity is there.
    let entity = answer.get("entities")?.as_object()?.values().next()?;
    let sitelinks = entity
        .get("sitelinks")
        .and_then(Value::as_object)
        .map(|links| {
            links
                .iter()
                .filter_map(|(site, link)| Some((site.clone(), text(link.get("title"))?)))
                .collect()
        })
        .unwrap_or_default();
    let image = list(entity.get("claims").and_then(|claims| claims.get("P18")))
        .into_iter()
        .find_map(|claim| {
            let value = claim.get("mainsnak")?.get("datavalue")?.get("value")?;
            text(Some(value))
        });
    Some(Entity {
        id: text(entity.get("id"))?,
        sitelinks,
        image,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{MockServer, Reply};

    const ENTITY: &str = r#"{"entities":{"Q11649":{"id":"Q11649","type":"item",
        "sitelinks":{"enwiki":{"site":"enwiki","title":"Nirvana (band)"},"frwiki":{"site":"frwiki","title":"Nirvana (groupe)"}},
        "claims":{"P18":[{"mainsnak":{"snaktype":"value","property":"P18",
            "datavalue":{"value":"Nirvana around 1992.jpg","type":"string"}}}]}}}}"#;

    const SUMMARY: &str = r#"{"type":"standard","title":"Nirvana (band)",
        "extract":"Nirvana was an American rock band formed in Aberdeen, Washington, in 1987.",
        "thumbnail":{"source":"https://upload.wikimedia.org/thumb.jpg","width":320,"height":213},
        "originalimage":{"source":"https://upload.wikimedia.org/full.jpg"},
        "content_urls":{"desktop":{"page":"https://en.wikipedia.org/wiki/Nirvana_(band)"}}}"#;

    #[test]
    fn entity_and_summary_fixtures() {
        let server = MockServer::routes(vec![
            (
                "/wd/wiki/Special:EntityData/Q11649.json",
                Reply::json(200, ENTITY),
            ),
            (
                "/en/api/rest_v1/page/summary/Nirvana_%28band%29",
                Reply::json(200, SUMMARY),
            ),
            (
                "/en/api/rest_v1/page/summary/Mercury",
                Reply::json(
                    200,
                    r#"{"type":"disambiguation","extract":"Mercury may refer to"}"#,
                ),
            ),
        ]);
        let wiki = Wikimedia::new().with_endpoints(
            server.url("/wd"),
            server.url("/{lang}"),
            server.url("/fp"),
        );
        let entity = wiki.entity("Q11649").unwrap();
        assert_eq!(entity.wikipedia_title("en"), Some("Nirvana (band)"));
        assert_eq!(entity.wikipedia_title("fr"), Some("Nirvana (groupe)"));
        assert_eq!(entity.wikipedia_title("de"), None);
        assert_eq!(entity.image.as_deref(), Some("Nirvana around 1992.jpg"));
        let summary = wiki.summary("en", "Nirvana (band)").unwrap().unwrap();
        assert!(summary.extract.starts_with("Nirvana was"));
        assert_eq!(
            summary.url.as_deref(),
            Some("https://en.wikipedia.org/wiki/Nirvana_(band)")
        );
        assert_eq!(wiki.summary("en", "Mercury").unwrap(), None);
        assert_eq!(wiki.summary("en", "Missing").unwrap(), None);
        assert_eq!(
            wiki.commons_image_url("Nirvana around 1992.jpg", 1000),
            server.url("/fp/Nirvana_around_1992.jpg?width=1000")
        );
    }

    #[test]
    fn wikipedia_urls() {
        assert_eq!(
            parse_wikipedia_url("https://en.wikipedia.org/wiki/Nirvana_(band)"),
            Some(("en".into(), "Nirvana (band)".into()))
        );
        assert_eq!(
            parse_wikipedia_url("https://de.m.wikipedia.org/wiki/Bj%C3%B6rk"),
            Some(("de".into(), "Björk".into()))
        );
        assert_eq!(parse_wikipedia_url("https://example.com/wiki/X"), None);
    }
}
