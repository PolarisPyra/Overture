//! The Radio Browser station directory and stream playlist resolution.
//!
//! [`RadioBrowser`] searches the community directory at radio-browser.info;
//! [`playlist`] turns `.pls`, `.m3u` and `.xspf` links into playable stream URLs.

// Rust guideline compliant 2026-10-09

pub mod playlist;

use serde_json::Value;

use crate::error::Error;
use crate::http::{Http, encode, join};
use crate::json::{flag, list, text, uint};

/// A Radio Browser mirror; any server from [`RadioBrowser::discover_servers`] works too.
pub const API_URL: &str = "https://de1.api.radio-browser.info";

/// The round-robin name that lists every Radio Browser mirror.
pub const DISCOVERY_URL: &str = "https://all.api.radio-browser.info";

/// A radio station.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Station {
    /// Radio Browser's stable identifier, used for click counting.
    pub uuid: String,
    pub name: String,
    /// The URL as submitted, possibly a playlist.
    pub url: String,
    /// The stream URL with playlists and redirects already followed by Radio Browser.
    pub url_resolved: String,
    pub homepage: Option<String>,
    pub favicon: Option<String>,
    pub tags: Vec<String>,
    pub country: Option<String>,
    /// ISO 3166-1 alpha-2 code.
    pub countrycode: Option<String>,
    pub language: Option<String>,
    pub codec: Option<String>,
    /// In kbit/s; 0 when unknown.
    pub bitrate: u32,
    pub votes: u64,
    pub clickcount: u64,
    /// True for HTTP Live Streaming stations.
    pub hls: bool,
    /// False when Radio Browser's last check could not reach the stream.
    pub last_check_ok: bool,
}

impl Station {
    /// Returns the URL to play: the resolved one, else the submitted one.
    #[must_use]
    pub fn stream_url(&self) -> &str {
        if self.url_resolved.is_empty() {
            &self.url
        } else {
            &self.url_resolved
        }
    }

    fn from_json(value: &Value) -> Option<Self> {
        let optional = |key: &str| text(value.get(key)).filter(|s| !s.trim().is_empty());
        let station = Self {
            uuid: text(value.get("stationuuid"))?,
            name: text(value.get("name"))
                .unwrap_or_default()
                .trim()
                .to_owned(),
            url: text(value.get("url")).unwrap_or_default(),
            url_resolved: text(value.get("url_resolved")).unwrap_or_default(),
            homepage: optional("homepage"),
            favicon: optional("favicon"),
            tags: split_tags(&text(value.get("tags")).unwrap_or_default()),
            country: optional("country"),
            countrycode: optional("countrycode"),
            language: optional("language"),
            codec: optional("codec"),
            bitrate: uint(value.get("bitrate"))
                .and_then(|b| u32::try_from(b).ok())
                .unwrap_or(0),
            votes: uint(value.get("votes")).unwrap_or(0),
            clickcount: uint(value.get("clickcount")).unwrap_or(0),
            hls: flag(value.get("hls")),
            // Missing means unchecked, which is not a failure.
            last_check_ok: value.get("lastcheckok").is_none_or(|v| flag(Some(v))),
        };
        (!station.stream_url().is_empty()).then_some(station)
    }
}

fn split_tags(tags: &str) -> Vec<String> {
    tags.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

/// How search results are ordered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Order {
    Name,
    /// Most voted first.
    #[default]
    Votes,
    /// Most played first.
    Clicks,
    /// Highest bitrate first.
    Bitrate,
    Random,
}

impl Order {
    fn params(self) -> (&'static str, &'static str) {
        match self {
            Self::Name => ("name", "false"),
            Self::Votes => ("votes", "true"),
            Self::Clicks => ("clickcount", "true"),
            Self::Bitrate => ("bitrate", "true"),
            Self::Random => ("random", "false"),
        }
    }
}

/// Filters for [`RadioBrowser::search`]; empty fields are ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StationQuery {
    /// Part of the station name.
    pub name: Option<String>,
    /// A tag (genre) the station has.
    pub tag: Option<String>,
    /// ISO 3166-1 alpha-2 country code.
    pub countrycode: Option<String>,
    pub language: Option<String>,
    pub order: Order,
    pub limit: u32,
    pub offset: u32,
    /// Leaves out stations whose last check failed.
    pub hide_broken: bool,
}

impl Default for StationQuery {
    fn default() -> Self {
        Self {
            name: None,
            tag: None,
            countrycode: None,
            language: None,
            order: Order::default(),
            limit: 100,
            offset: 0,
            hide_broken: true,
        }
    }
}

impl StationQuery {
    /// Creates a query for stations whose name contains `name`.
    #[must_use]
    pub fn by_name(name: impl Into<String>) -> Self {
        Self {
            name: Some(name.into()),
            ..Self::default()
        }
    }

    /// Creates a query for stations with the tag `tag`.
    #[must_use]
    pub fn by_tag(tag: impl Into<String>) -> Self {
        Self {
            tag: Some(tag.into()),
            ..Self::default()
        }
    }

    /// Creates a query for stations in the country with ISO code `code`.
    #[must_use]
    pub fn by_country(code: impl Into<String>) -> Self {
        Self {
            countrycode: Some(code.into()),
            ..Self::default()
        }
    }
}

/// A tag or country with its number of stations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facet {
    pub name: String,
    /// ISO code for countries; `None` for tags.
    pub code: Option<String>,
    pub stations: u64,
}

/// A Radio Browser client.
#[derive(Clone, Debug)]
pub struct RadioBrowser {
    http: Http,
    base: String,
}

impl Default for RadioBrowser {
    fn default() -> Self {
        Self::new()
    }
}

impl RadioBrowser {
    /// Creates a client for [`API_URL`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            http: Http::new(),
            base: API_URL.to_owned(),
        }
    }

    /// Points the client at another mirror.
    #[must_use]
    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    /// Uses `http` for requests, sharing its connection pool.
    #[must_use]
    pub fn with_http(mut self, http: Http) -> Self {
        self.http = http;
        self
    }

    /// Lists the base URLs of all Radio Browser mirrors, from `discovery` (normally [`DISCOVERY_URL`]).
    ///
    /// # Errors
    ///
    /// Fails when the discovery server cannot be reached.
    pub fn discover_servers(http: &Http, discovery: &str) -> Result<Vec<String>, Error> {
        let answer = http.get_json(&join(discovery, "json/servers"), &[], &[])?;
        let mut servers: Vec<String> = list(Some(&answer))
            .into_iter()
            .filter_map(|server| text(server.get("name")))
            .map(|name| format!("https://{name}"))
            .collect();
        servers.sort();
        servers.dedup();
        Ok(servers)
    }

    fn stations(&self, path: &str, query: &[(&str, &str)]) -> Result<Vec<Station>, Error> {
        let answer = self.http.get_json(&join(&self.base, path), query, &[])?;
        if !answer.is_array() {
            return Err(Error::parse("Radio Browser did not return a station list"));
        }
        Ok(list(Some(&answer))
            .into_iter()
            .filter_map(Station::from_json)
            .collect())
    }

    /// Searches stations.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be reached or answers with something unexpected.
    pub fn search(&self, query: &StationQuery) -> Result<Vec<Station>, Error> {
        let (order, reverse) = query.order.params();
        let limit = query.limit.to_string();
        let offset = query.offset.to_string();
        let mut params = vec![
            ("order", order),
            ("reverse", reverse),
            ("limit", limit.as_str()),
            ("offset", offset.as_str()),
            (
                "hidebroken",
                if query.hide_broken { "true" } else { "false" },
            ),
        ];
        let filters = [
            ("name", &query.name),
            ("tag", &query.tag),
            ("countrycode", &query.countrycode),
            ("language", &query.language),
        ];
        for (key, value) in filters {
            if let Some(value) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                params.push((key, value));
            }
        }
        if query.tag.is_some() {
            params.push(("tagExact", "true"));
        }
        self.stations("json/stations/search", &params)
    }

    /// Returns the most played stations.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be reached or answers with something unexpected.
    pub fn top_clicked(&self, limit: u32) -> Result<Vec<Station>, Error> {
        self.stations(
            &format!("json/stations/topclick/{limit}"),
            &[("hidebroken", "true")],
        )
    }

    /// Returns the most voted stations.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be reached or answers with something unexpected.
    pub fn top_voted(&self, limit: u32) -> Result<Vec<Station>, Error> {
        self.stations(
            &format!("json/stations/topvote/{limit}"),
            &[("hidebroken", "true")],
        )
    }

    /// Fetches stations by their UUIDs, for refreshing saved favorites.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be reached or answers with something unexpected.
    pub fn by_uuids(&self, uuids: &[&str]) -> Result<Vec<Station>, Error> {
        if uuids.is_empty() {
            return Ok(Vec::new());
        }
        let joined = uuids.join(",");
        self.stations("json/stations/byuuid", &[("uuids", joined.as_str())])
    }

    /// Records that a station was played, as Radio Browser asks clients to do.
    ///
    /// Returns the stream URL Radio Browser hands back, if any.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be reached or reports a failure.
    pub fn count_click(&self, uuid: &str) -> Result<Option<String>, Error> {
        let answer = self.http.get_json(
            &join(&self.base, &format!("json/url/{}", encode(uuid))),
            &[],
            &[],
        )?;
        if !flag(answer.get("ok")) {
            return Err(Error::api(
                0,
                text(answer.get("message")).unwrap_or_default(),
            ));
        }
        Ok(text(answer.get("url")).filter(|url| !url.is_empty()))
    }

    /// Lists tags by number of stations, most used first.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be reached or answers with something unexpected.
    pub fn tags(&self, limit: u32) -> Result<Vec<Facet>, Error> {
        let limit = limit.to_string();
        let query = [
            ("order", "stationcount"),
            ("reverse", "true"),
            ("hidebroken", "true"),
            ("limit", limit.as_str()),
        ];
        self.facets("json/tags", &query, None)
    }

    /// Lists countries with their ISO codes and number of stations.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be reached or answers with something unexpected.
    pub fn countries(&self) -> Result<Vec<Facet>, Error> {
        self.facets(
            "json/countries",
            &[("order", "name"), ("hidebroken", "true")],
            Some("iso_3166_1"),
        )
    }

    fn facets(
        &self,
        path: &str,
        query: &[(&str, &str)],
        code: Option<&str>,
    ) -> Result<Vec<Facet>, Error> {
        let answer = self.http.get_json(&join(&self.base, path), query, &[])?;
        Ok(list(Some(&answer))
            .into_iter()
            .filter_map(|facet| {
                Some(Facet {
                    name: text(facet.get("name")).filter(|n| !n.is_empty())?,
                    code: code.and_then(|key| text(facet.get(key))),
                    stations: uint(facet.get("stationcount")).unwrap_or(0),
                })
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{MockServer, Reply};

    const STATIONS: &str = r#"[
        {"changeuuid":"x","stationuuid":"9617a958-0601-11e8-ae97-52543be04c81","name":" Radio Paradise Main Mix ","url":"http://stream.radioparadise.com/aac-320","url_resolved":"http://stream-uk1.radioparadise.com/aac-320","homepage":"https://radioparadise.com/","favicon":"https://radioparadise.com/apple-touch-icon.png","tags":"eclectic, rock,,world","country":"The United States Of America","countrycode":"US","language":"english","votes":"12000","codec":"AAC","bitrate":320,"hls":0,"lastcheckok":1,"clickcount":3000},
        {"stationuuid":"b","name":"HLS","url":"https://example.com/live.m3u8","url_resolved":"","homepage":"","favicon":"","tags":"","codec":"AAC+","bitrate":0,"hls":1,"lastcheckok":0},
        {"name":"no uuid","url":"http://x"}
    ]"#;

    #[test]
    fn parses_stations_and_sends_filters() {
        let server = MockServer::start(vec![Reply::json(200, STATIONS)]);
        let client = RadioBrowser::new().with_base_url(server.base());
        let mut query = StationQuery::by_tag("jazz");
        query.countrycode = Some("FR".into());
        query.order = Order::Clicks;
        query.limit = 20;
        let stations = client.search(&query).unwrap();
        assert_eq!(stations.len(), 2);
        let first = &stations[0];
        assert_eq!(first.name, "Radio Paradise Main Mix");
        assert_eq!(
            first.stream_url(),
            "http://stream-uk1.radioparadise.com/aac-320"
        );
        assert_eq!(first.tags, vec!["eclectic", "rock", "world"]);
        assert_eq!(
            (first.bitrate, first.votes, first.clickcount),
            (320, 12_000, 3_000)
        );
        assert_eq!(first.countrycode.as_deref(), Some("US"));
        assert!(!first.hls && first.last_check_ok);
        let second = &stations[1];
        assert_eq!(second.stream_url(), "https://example.com/live.m3u8");
        assert!(second.hls && !second.last_check_ok);
        assert_eq!(second.homepage, None);

        let request = &server.requests()[0];
        assert!(request.url.starts_with("/json/stations/search?"));
        assert_eq!(request.form("tag").as_deref(), Some("jazz"));
        assert_eq!(request.form("tagExact").as_deref(), Some("true"));
        assert_eq!(request.form("countrycode").as_deref(), Some("FR"));
        assert_eq!(request.form("order").as_deref(), Some("clickcount"));
        assert_eq!(request.form("reverse").as_deref(), Some("true"));
        assert_eq!(request.form("limit").as_deref(), Some("20"));
        assert_eq!(request.form("name"), None);
    }

    #[test]
    fn top_lists_clicks_and_facets() {
        let server = MockServer::routes(vec![
            ("/json/stations/topvote/5", Reply::json(200, STATIONS)),
            (
                "/json/url/abc",
                Reply::json(
                    200,
                    r#"{"ok":true,"message":"retrieved station url","stationuuid":"abc","name":"X","url":"http://s/x"}"#,
                ),
            ),
            (
                "/json/url/bad",
                Reply::json(200, r#"{"ok":false,"message":"no station"}"#),
            ),
            (
                "/json/tags",
                Reply::json(
                    200,
                    r#"[{"name":"pop","stationcount":"5000"},{"name":"","stationcount":1}]"#,
                ),
            ),
            (
                "/json/countries",
                Reply::json(
                    200,
                    r#"[{"name":"Germany","iso_3166_1":"DE","stationcount":4000}]"#,
                ),
            ),
            (
                "/json/servers",
                Reply::json(
                    200,
                    r#"[{"ip":"1","name":"de1.api.radio-browser.info"},{"ip":"2","name":"de1.api.radio-browser.info"},{"ip":"3","name":"at1.api.radio-browser.info"}]"#,
                ),
            ),
        ]);
        let client = RadioBrowser::new().with_base_url(server.base());
        assert_eq!(client.top_voted(5).unwrap().len(), 2);
        assert_eq!(
            client.count_click("abc").unwrap().as_deref(),
            Some("http://s/x")
        );
        assert!(client.count_click("bad").is_err());
        assert_eq!(
            client.tags(10).unwrap(),
            vec![Facet {
                name: "pop".into(),
                code: None,
                stations: 5000
            }]
        );
        assert_eq!(client.countries().unwrap()[0].code.as_deref(), Some("DE"));
        let servers = RadioBrowser::discover_servers(&Http::new(), &server.base()).unwrap();
        assert_eq!(
            servers,
            vec![
                "https://at1.api.radio-browser.info",
                "https://de1.api.radio-browser.info"
            ]
        );
        assert!(client.by_uuids(&[]).unwrap().is_empty());
    }
}
