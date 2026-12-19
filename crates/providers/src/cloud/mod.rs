//! Cloud storage: Google Drive, OneDrive, Dropbox, Box and pCloud.
//!
//! Cloud drives hold plain files, so [`CloudDrive`] crawls the account (or one folder), keeps
//! audio files, folder artwork, `.lrc` lyrics and `.m3u` playlists, and streams files with
//! HTTP Range requests. Tags are read by the caller from the streamed files.
//!
//! # Signing in
//!
//! Every service uses OAuth 2 authorization code with PKCE and a loopback redirect to
//! `http://127.0.0.1:<port>`. The application must ship (or let the user enter) a client id
//! registered with each service; this crate never contains one. Pass it in an
//! [`oauth::OAuthClient`]:
//!
//! 1. [`CloudDrive::authorize`] returns an [`oauth::AuthorizationRequest`]; open its
//!    [`url`](oauth::AuthorizationRequest::url) in the browser.
//! 2. [`oauth::AuthorizationRequest::finish`] waits for the redirect and returns
//!    [`oauth::OAuthTokens`]. Store them with the system keyring.
//! 3. Build a [`CloudConfig`] with the tokens and create the provider. Access tokens are
//!    refreshed automatically; register [`CloudDrive::with_token_listener`] to persist the
//!    renewed tokens.
//!
//! # Registering the applications
//!
//! | Service | Where | Notes |
//! |---|---|---|
//! | Google Drive | Google Cloud Console, *APIs & Services > Credentials*, OAuth client of type *Desktop app*; enable the Google Drive API | Needs the client secret Google issues for desktop apps. Any loopback port works. |
//! | OneDrive | Azure portal, *Microsoft Entra ID > App registrations*, platform *Mobile and desktop applications* with redirect URI `http://localhost`; allow personal Microsoft accounts | Public client: no secret. Any loopback port works. |
//! | Dropbox | Dropbox App Console (<https://www.dropbox.com/developers/apps>), scopes `files.metadata.read`, `files.content.read`, `account_info.read` | Register `http://127.0.0.1:<port>/` and set [`oauth::OAuthClient::redirect_port`]. No secret with PKCE. |
//! | Box | Box Developer Console (<https://app.box.com/developers/console>), *Custom App* with *User Authentication (OAuth 2.0)* | Needs the client secret. Register `http://127.0.0.1:<port>` and set the redirect port. |
//! | pCloud | pCloud *My applications* (<https://docs.pcloud.com/my_apps/>) | Needs the client secret. Register `http://127.0.0.1:<port>` and set the redirect port. Tokens do not expire. |

// Rust guideline compliant 2026-10-09

pub mod oauth;

use std::collections::VecDeque;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::credentials::{HttpConfig, Secret};
use crate::error::{ProviderError, Result};
use crate::files::{self, FileEntry};
use crate::http::{Http, Response};
use crate::json::{b, s, u};
use crate::model::{
    Capabilities, DownloadKind, Lyrics, ProviderKind, RemoteTrack, ServerInfo, StreamOptions,
    StreamSource, SyncEvent, SyncMode, SyncPhase, SyncSummary, Transfer,
};
use crate::provider::{CancelToken, Emitter, Provider, RemoteReader};
use crate::range::RangeReader;
use crate::util::{has_more_pages, parse_rfc3339};
use oauth::{AuthorizationRequest, OAuthClient, OAuthEndpoints, OAuthTokens};

const GOOGLE_API: &str = "https://www.googleapis.com/drive/v3";
const GRAPH_DRIVE: &str = "https://graph.microsoft.com/v1.0/me/drive";
const DROPBOX_API: &str = "https://api.dropboxapi.com/2";
const BOX_API: &str = "https://api.box.com/2.0";
const PCLOUD_DEFAULT_HOST: &str = "api.pcloud.com";
const GOOGLE_FOLDER: &str = "application/vnd.google-apps.folder";
/// Box allows at most 1000 items per folder page.
const BOX_PAGE: usize = 1000;

/// A supported cloud storage service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloudService {
    /// Google Drive.
    GoogleDrive,
    /// Microsoft OneDrive (personal and business).
    OneDrive,
    /// Dropbox.
    Dropbox,
    /// Box.
    Box,
    /// pCloud.
    PCloud,
}

impl CloudService {
    /// All services.
    pub const ALL: [Self; 5] = [
        Self::GoogleDrive,
        Self::OneDrive,
        Self::Dropbox,
        Self::Box,
        Self::PCloud,
    ];

    /// The matching provider kind.
    #[must_use]
    pub fn kind(self) -> ProviderKind {
        match self {
            Self::GoogleDrive => ProviderKind::GoogleDrive,
            Self::OneDrive => ProviderKind::OneDrive,
            Self::Dropbox => ProviderKind::Dropbox,
            Self::Box => ProviderKind::Box,
            Self::PCloud => ProviderKind::PCloud,
        }
    }

    /// OAuth endpoints and the read-only scopes this crate needs.
    #[must_use]
    pub fn endpoints(self) -> OAuthEndpoints {
        let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        match self {
            Self::GoogleDrive => OAuthEndpoints {
                authorize_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
                token_url: "https://oauth2.googleapis.com/token".into(),
                scopes: "https://www.googleapis.com/auth/drive.readonly".into(),
                // `offline` returns a refresh token; `consent` makes Google issue one again
                // when the user signs in a second time.
                extra_params: vec![pair("access_type", "offline"), pair("prompt", "consent")],
            },
            Self::OneDrive => OAuthEndpoints {
                authorize_url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize"
                    .into(),
                token_url: "https://login.microsoftonline.com/common/oauth2/v2.0/token".into(),
                scopes: "offline_access Files.Read User.Read".into(),
                extra_params: Vec::new(),
            },
            Self::Dropbox => OAuthEndpoints {
                authorize_url: "https://www.dropbox.com/oauth2/authorize".into(),
                token_url: "https://api.dropboxapi.com/oauth2/token".into(),
                scopes: "account_info.read files.metadata.read files.content.read".into(),
                extra_params: vec![pair("token_access_type", "offline")],
            },
            Self::Box => OAuthEndpoints {
                authorize_url: "https://account.box.com/api/oauth2/authorize".into(),
                token_url: "https://api.box.com/oauth2/token".into(),
                scopes: String::new(),
                extra_params: Vec::new(),
            },
            Self::PCloud => OAuthEndpoints {
                authorize_url: "https://my.pcloud.com/oauth2/authorize".into(),
                token_url: "https://{hostname}/oauth2_token".into(),
                scopes: String::new(),
                extra_params: Vec::new(),
            },
        }
    }

    /// Where developers register an OAuth client for this service.
    #[must_use]
    pub fn registration_url(self) -> &'static str {
        match self {
            Self::GoogleDrive => "https://console.cloud.google.com/apis/credentials",
            Self::OneDrive => {
                "https://portal.azure.com/#view/Microsoft_AAD_RegisteredApps/ApplicationsListBlade"
            }
            Self::Dropbox => "https://www.dropbox.com/developers/apps",
            Self::Box => "https://app.box.com/developers/console",
            Self::PCloud => "https://docs.pcloud.com/my_apps/",
        }
    }

    /// Whether the token endpoint requires the client secret.
    #[must_use]
    pub fn needs_client_secret(self) -> bool {
        matches!(self, Self::GoogleDrive | Self::Box | Self::PCloud)
    }

    /// Whether the service matches the redirect URI exactly, port included.
    #[must_use]
    pub fn needs_fixed_port(self) -> bool {
        matches!(self, Self::Dropbox | Self::Box | Self::PCloud)
    }
}

/// Everything a [`CloudDrive`] needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudConfig {
    /// Stable id of this account in the application (used as the provider id).
    pub id: String,
    /// User visible account name.
    pub name: String,
    /// The service.
    pub service: CloudService,
    /// OAuth client registered by the application or user.
    pub client: OAuthClient,
    /// Tokens from [`oauth::AuthorizationRequest::finish`] (or a previous session).
    pub tokens: OAuthTokens,
    /// Folder to index instead of the whole drive: a folder id for Google Drive, OneDrive, Box
    /// and pCloud, a path (`/Music`) for Dropbox.
    pub root: Option<String>,
    /// Network settings.
    pub http: HttpConfig,
}

/// Callback receiving renewed tokens, so the caller can persist them.
pub type TokenListener = Arc<dyn Fn(&OAuthTokens) + Send + Sync>;

/// A cloud storage account.
pub struct CloudDrive {
    config: CloudConfig,
    http: Http,
    tokens: Mutex<OAuthTokens>,
    listener: Option<TokenListener>,
}

impl fmt::Debug for CloudDrive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudDrive")
            .field("id", &self.config.id)
            .field("service", &self.config.service)
            .field("root", &self.config.root)
            .finish_non_exhaustive()
    }
}

/// Request body variants used by the cloud APIs.
enum Body<'a> {
    None,
    Json(&'a Value),
}

impl CloudDrive {
    /// Starts the browser sign-in for `service` (see the module documentation).
    ///
    /// # Errors
    ///
    /// [`ProviderError::Io`] when the loopback port cannot be bound.
    pub fn authorize(service: CloudService, client: OAuthClient) -> Result<AuthorizationRequest> {
        if client.client_id.is_empty() {
            return Err(ProviderError::Auth(format!(
                "no OAuth client id configured for {}; register one at {}",
                service.kind().display_name(),
                service.registration_url()
            )));
        }
        AuthorizationRequest::begin(service.endpoints(), client)
    }

    /// Creates the provider.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Auth`] when no access token is configured.
    pub fn new(config: CloudConfig) -> Result<Self> {
        if config.tokens.access_token.is_empty() {
            return Err(ProviderError::Auth("not signed in: no access token".into()));
        }
        Ok(Self {
            http: Http::new(&config.http),
            tokens: Mutex::new(config.tokens.clone()),
            config,
            listener: None,
        })
    }

    /// Registers a callback that receives tokens after every refresh.
    #[must_use]
    pub fn with_token_listener(mut self, listener: TokenListener) -> Self {
        self.listener = Some(listener);
        self
    }

    /// The current tokens (possibly refreshed since creation).
    #[must_use]
    pub fn tokens(&self) -> OAuthTokens {
        self.tokens.lock().expect("token lock poisoned").clone()
    }

    /// The service of this account.
    #[must_use]
    pub fn service(&self) -> CloudService {
        self.config.service
    }

    fn refresh_locked(&self, tokens: &mut OAuthTokens) -> Result<()> {
        let endpoints = self.config.service.endpoints();
        *tokens = oauth::refresh(
            &self.config.http,
            &endpoints.token_url,
            &self.config.client,
            tokens,
        )?;
        if let Some(listener) = &self.listener {
            listener(tokens);
        }
        Ok(())
    }

    /// Returns a valid access token, refreshing it shortly before it expires.
    fn access_token(&self, force_refresh: bool) -> Result<Secret> {
        let mut tokens = self.tokens.lock().expect("token lock poisoned");
        // A minute of margin covers clock skew and the time a request takes.
        if force_refresh || tokens.expires_soon(60) {
            self.refresh_locked(&mut tokens)?;
        }
        Ok(tokens.access_token.clone())
    }

    fn can_refresh(&self) -> bool {
        self.tokens
            .lock()
            .expect("token lock poisoned")
            .refresh_token
            .is_some()
    }

    fn pcloud_host(&self) -> String {
        self.tokens
            .lock()
            .expect("token lock poisoned")
            .api_host
            .clone()
            .unwrap_or_else(|| PCLOUD_DEFAULT_HOST.to_owned())
    }

    /// Sends an authorized request; refreshes the token once when the server rejects it.
    fn send(
        &self,
        method: &str,
        url: &str,
        query: &[(String, String)],
        body: &Body<'_>,
    ) -> Result<Response> {
        let mut retried = false;
        loop {
            let token = self.access_token(retried)?;
            let mut request = self
                .http
                .request(method, url)
                .query_pairs(query)
                .header("Authorization", format!("Bearer {}", token.expose()));
            if let Body::Json(value) = body {
                request = request.json_body(value);
            }
            let response = request.send_unchecked()?;
            if response.status() == 401 && !retried && self.can_refresh() {
                retried = true;
                continue;
            }
            return response.error_for_status();
        }
    }

    fn get_json(&self, url: &str, query: &[(String, String)]) -> Result<Value> {
        let value: Value = self.send("GET", url, query, &Body::None)?.json()?;
        if self.config.service == CloudService::PCloud {
            check_pcloud(&value)?;
        }
        Ok(value)
    }

    fn post_json(&self, url: &str, body: &Value) -> Result<Value> {
        self.send("POST", url, &[], &Body::Json(body))?.json()
    }

    fn crawl(&self, emitter: &mut Emitter<'_>, cancel: &CancelToken) -> Result<Vec<FileEntry>> {
        match self.config.service {
            CloudService::GoogleDrive => {
                self.crawl_folders(emitter, cancel, "root", |drive, id| {
                    drive.list_google(id, cancel)
                })
            }
            CloudService::OneDrive => self.crawl_folders(emitter, cancel, "", |drive, id| {
                drive.list_graph(id, cancel)
            }),
            CloudService::Box => {
                self.crawl_folders(emitter, cancel, "0", |drive, id| drive.list_box(id, cancel))
            }
            CloudService::Dropbox => self.crawl_dropbox(emitter, cancel),
            CloudService::PCloud => self.crawl_pcloud(emitter),
        }
    }

    /// Breadth-first crawl for services that list one folder at a time.
    fn crawl_folders(
        &self,
        emitter: &mut Emitter<'_>,
        cancel: &CancelToken,
        default_root: &str,
        list: impl Fn(&Self, &str) -> Result<Listing>,
    ) -> Result<Vec<FileEntry>> {
        let root = self
            .config
            .root
            .clone()
            .unwrap_or_else(|| default_root.to_owned());
        let mut queue = VecDeque::from([(root, String::new())]);
        let mut files = Vec::new();
        let mut folders = 0_u64;
        while let Some((id, path)) = queue.pop_front() {
            cancel.check()?;
            let listing = list(self, &id)?;
            for (folder_id, name) in listing.folders {
                queue.push_back((folder_id, format!("{path}/{name}")));
            }
            files.extend(listing.files.into_iter().map(|mut file| {
                file.path = format!("{path}{}", file.path);
                file
            }));
            folders += 1;
            emitter.progress(SyncPhase::Files, folders, None);
        }
        Ok(files)
    }

    fn list_google(&self, folder: &str, cancel: &CancelToken) -> Result<Listing> {
        let mut listing = Listing::default();
        let mut page_token: Option<String> = None;
        loop {
            cancel.check()?;
            let mut query = vec![
                (
                    "q".to_owned(),
                    format!(
                        "'{}' in parents and trashed = false",
                        folder.replace('\'', "\\'")
                    ),
                ),
                (
                    "fields".to_owned(),
                    "nextPageToken,files(id,name,mimeType,size,modifiedTime)".to_owned(),
                ),
                ("pageSize".to_owned(), "1000".to_owned()),
                ("supportsAllDrives".to_owned(), "true".to_owned()),
                ("includeItemsFromAllDrives".to_owned(), "true".to_owned()),
            ];
            if let Some(token) = &page_token {
                query.push(("pageToken".to_owned(), token.clone()));
            }
            let page = self.get_json(&format!("{GOOGLE_API}/files"), &query)?;
            page_token = parse_google_page(&page, &mut listing);
            if page_token.is_none() {
                return Ok(listing);
            }
        }
    }

    fn list_graph(&self, folder: &str, cancel: &CancelToken) -> Result<Listing> {
        let mut listing = Listing::default();
        let base = if folder.is_empty() {
            format!("{GRAPH_DRIVE}/root/children")
        } else {
            format!(
                "{GRAPH_DRIVE}/items/{}/children",
                crate::util::encode_segment(folder)
            )
        };
        let first = [
            ("$top".to_owned(), "200".to_owned()),
            (
                "$select".to_owned(),
                "id,name,size,folder,file,lastModifiedDateTime".to_owned(),
            ),
        ];
        let mut next = Some(base);
        let mut query: &[(String, String)] = &first;
        while let Some(url) = next {
            cancel.check()?;
            let page = self.get_json(&url, query)?;
            next = parse_graph_page(&page, &mut listing);
            // `@odata.nextLink` already carries every query parameter.
            query = &[];
        }
        Ok(listing)
    }

    fn list_box(&self, folder: &str, cancel: &CancelToken) -> Result<Listing> {
        let mut listing = Listing::default();
        let mut offset = 0_u64;
        loop {
            cancel.check()?;
            let query = [
                (
                    "fields".to_owned(),
                    "id,type,name,size,modified_at".to_owned(),
                ),
                ("limit".to_owned(), BOX_PAGE.to_string()),
                ("offset".to_owned(), offset.to_string()),
            ];
            let url = format!(
                "{BOX_API}/folders/{}/items",
                crate::util::encode_segment(folder)
            );
            let page = self.get_json(&url, &query)?;
            let count = parse_box_page(&page, &mut listing);
            offset += count as u64;
            if !has_more_pages(offset, count, BOX_PAGE, u(&page, "total_count")) {
                return Ok(listing);
            }
        }
    }

    fn crawl_dropbox(
        &self,
        emitter: &mut Emitter<'_>,
        cancel: &CancelToken,
    ) -> Result<Vec<FileEntry>> {
        let root = self
            .config
            .root
            .as_deref()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_owned();
        let mut files = Vec::new();
        let mut page = self.post_json(
            &format!("{DROPBOX_API}/files/list_folder"),
            &json!({"path": root, "recursive": true, "limit": 2000, "include_non_downloadable_files": false}),
        )?;
        let mut pages = 0_u64;
        loop {
            cancel.check()?;
            parse_dropbox_page(&page, &root, &mut files);
            pages += 1;
            emitter.progress(SyncPhase::Files, pages, None);
            let (Some(true), Some(cursor)) = (b(&page, "has_more"), s(&page, "cursor")) else {
                return Ok(files);
            };
            page = self.post_json(
                &format!("{DROPBOX_API}/files/list_folder/continue"),
                &json!({"cursor": cursor}),
            )?;
        }
    }

    fn crawl_pcloud(&self, emitter: &mut Emitter<'_>) -> Result<Vec<FileEntry>> {
        let host = self.pcloud_host();
        let query = [
            (
                "folderid".to_owned(),
                self.config.root.clone().unwrap_or_else(|| "0".to_owned()),
            ),
            ("recursive".to_owned(), "1".to_owned()),
            ("timeformat".to_owned(), "timestamp".to_owned()),
        ];
        let tree = self.get_json(&format!("https://{host}/listfolder"), &query)?;
        let mut files = Vec::new();
        if let Some(metadata) = tree.get("metadata") {
            walk_pcloud(metadata, "", &mut files);
        }
        emitter.progress(SyncPhase::Files, 1, Some(1));
        Ok(files)
    }

    /// Resolves a file id into an HTTP source that supports Range requests.
    fn source(&self, file_id: &str) -> Result<StreamSource> {
        let encoded = crate::util::encode_segment(file_id);
        let (url, headers) = match self.config.service {
            CloudService::GoogleDrive => (
                format!("{GOOGLE_API}/files/{encoded}?alt=media&supportsAllDrives=true"),
                self.bearer()?,
            ),
            CloudService::Box => (format!("{BOX_API}/files/{encoded}/content"), self.bearer()?),
            CloudService::OneDrive => {
                // The pre-authenticated download URL works with any HTTP client for about an
                // hour and needs no Authorization header.
                let query = [(
                    "$select".to_owned(),
                    "id,@microsoft.graph.downloadUrl".to_owned(),
                )];
                let item = self.get_json(&format!("{GRAPH_DRIVE}/items/{encoded}"), &query)?;
                let url = s(&item, "@microsoft.graph.downloadUrl")
                    .ok_or_else(|| ProviderError::protocol("OneDrive item without download URL"))?;
                (url, Vec::new())
            }
            CloudService::Dropbox => {
                // Temporary links are valid for four hours and need no Authorization header.
                let link = self.post_json(
                    &format!("{DROPBOX_API}/files/get_temporary_link"),
                    &json!({"path": file_id}),
                )?;
                (
                    s(&link, "link")
                        .ok_or_else(|| ProviderError::protocol("Dropbox returned no link"))?,
                    Vec::new(),
                )
            }
            CloudService::PCloud => {
                let host = self.pcloud_host();
                let query = [("fileid".to_owned(), file_id.to_owned())];
                let link = self.get_json(&format!("https://{host}/getfilelink"), &query)?;
                (parse_pcloud_link(&link)?, Vec::new())
            }
        };
        Ok(StreamSource {
            url,
            headers,
            transcoded: false,
            format: None,
        })
    }

    fn bearer(&self) -> Result<Vec<(String, String)>> {
        Ok(vec![(
            "Authorization".to_owned(),
            format!("Bearer {}", self.access_token(false)?.expose()),
        )])
    }

    fn read_text(&self, file_id: &str) -> Result<String> {
        let bytes = self.http.fetch(&self.source(file_id)?)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn account(&self) -> Result<(String, Option<String>)> {
        Ok(match self.config.service {
            CloudService::GoogleDrive => {
                let about = self.get_json(
                    &format!("{GOOGLE_API}/about"),
                    &[("fields".to_owned(), "user".to_owned())],
                )?;
                let user = about.get("user").cloned().unwrap_or_default();
                (
                    s(&user, "displayName")
                        .or_else(|| s(&user, "emailAddress"))
                        .unwrap_or_default(),
                    s(&user, "permissionId"),
                )
            }
            CloudService::OneDrive => {
                let drive = self.get_json(GRAPH_DRIVE, &[])?;
                let owner = crate::json::path(&drive, &["owner", "user"])
                    .cloned()
                    .unwrap_or_default();
                (
                    s(&owner, "displayName").unwrap_or_default(),
                    s(&owner, "id"),
                )
            }
            CloudService::Dropbox => {
                let account = self.post_json(
                    &format!("{DROPBOX_API}/users/get_current_account"),
                    &Value::Null,
                )?;
                let name = crate::json::path(&account, &["name", "display_name"])
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                (name.to_owned(), s(&account, "account_id"))
            }
            CloudService::Box => {
                let me = self.get_json(&format!("{BOX_API}/users/me"), &[])?;
                (
                    s(&me, "name")
                        .or_else(|| s(&me, "login"))
                        .unwrap_or_default(),
                    s(&me, "id"),
                )
            }
            CloudService::PCloud => {
                let host = self.pcloud_host();
                let info = self.get_json(&format!("https://{host}/userinfo"), &[])?;
                (s(&info, "email").unwrap_or_default(), s(&info, "userid"))
            }
        })
    }
}

/// Files and subfolders of one folder. File paths are `/name` relative to that folder.
#[derive(Debug, Default, PartialEq, Eq)]
struct Listing {
    files: Vec<FileEntry>,
    folders: Vec<(String, String)>,
}

impl Listing {
    fn add_file(&mut self, id: String, name: &str, size: Option<u64>, modified: Option<i64>) {
        let name = clean_name(name);
        if files::is_relevant(&name) {
            self.files.push(FileEntry {
                id,
                path: format!("/{name}"),
                size,
                modified,
            });
        }
    }
}

/// Makes a file name safe as a path segment (cloud names may contain `/`).
fn clean_name(name: &str) -> String {
    name.replace(['/', '\\'], "_")
}

/// Adds a Google Drive `files.list` page; returns the next page token.
fn parse_google_page(page: &Value, listing: &mut Listing) -> Option<String> {
    for item in crate::json::list(page, "files") {
        let (Some(id), Some(name)) = (s(item, "id"), s(item, "name")) else {
            continue;
        };
        if s(item, "mimeType").as_deref() == Some(GOOGLE_FOLDER) {
            listing.folders.push((id, clean_name(&name)));
        } else {
            listing.add_file(
                id,
                &name,
                u(item, "size"),
                s(item, "modifiedTime").as_deref().and_then(parse_rfc3339),
            );
        }
    }
    s(page, "nextPageToken")
}

/// Adds a Microsoft Graph `children` page; returns the next link.
fn parse_graph_page(page: &Value, listing: &mut Listing) -> Option<String> {
    for item in crate::json::list(page, "value") {
        let (Some(id), Some(name)) = (s(item, "id"), s(item, "name")) else {
            continue;
        };
        if item.get("folder").is_some() {
            listing.folders.push((id, clean_name(&name)));
        } else if item.get("file").is_some() {
            listing.add_file(
                id,
                &name,
                u(item, "size"),
                s(item, "lastModifiedDateTime")
                    .as_deref()
                    .and_then(parse_rfc3339),
            );
        }
    }
    s(page, "@odata.nextLink")
}

/// Adds a Box folder items page; returns the number of entries in the page.
fn parse_box_page(page: &Value, listing: &mut Listing) -> usize {
    let entries = crate::json::list(page, "entries");
    for item in &entries {
        let (Some(id), Some(name)) = (s(item, "id"), s(item, "name")) else {
            continue;
        };
        match s(item, "type").as_deref() {
            Some("folder") => listing.folders.push((id, clean_name(&name))),
            Some("file") => listing.add_file(
                id,
                &name,
                u(item, "size"),
                s(item, "modified_at").as_deref().and_then(parse_rfc3339),
            ),
            _ => {}
        }
    }
    entries.len()
}

/// Adds the files of a Dropbox `list_folder` page; paths are made relative to `root`.
fn parse_dropbox_page(page: &Value, root: &str, files: &mut Vec<FileEntry>) {
    for item in crate::json::list(page, "entries") {
        if s(item, ".tag").as_deref() != Some("file") {
            continue;
        }
        let (Some(id), Some(display)) = (s(item, "id"), s(item, "path_display")) else {
            continue;
        };
        let relative = if root.is_empty() {
            display.as_str()
        } else if display.to_lowercase().starts_with(&root.to_lowercase())
            && display.is_char_boundary(root.len())
        {
            &display[root.len()..]
        } else {
            continue;
        };
        if !files::is_relevant(relative) {
            continue;
        }
        files.push(FileEntry {
            id,
            path: relative.to_owned(),
            size: u(item, "size"),
            modified: s(item, "server_modified")
                .as_deref()
                .and_then(parse_rfc3339),
        });
    }
}

/// Walks a recursive pCloud `listfolder` tree.
fn walk_pcloud(folder: &Value, path: &str, files: &mut Vec<FileEntry>) {
    for item in crate::json::list(folder, "contents") {
        let Some(name) = s(item, "name") else {
            continue;
        };
        let child = format!("{path}/{}", clean_name(&name));
        if b(item, "isfolder") == Some(true) {
            walk_pcloud(item, &child, files);
        } else if let Some(id) = s(item, "fileid")
            && files::is_relevant(&child)
        {
            files.push(FileEntry {
                id,
                path: child,
                size: u(item, "size"),
                modified: crate::json::i(item, "modified"),
            });
        }
    }
}

/// Builds the download URL of a pCloud `getfilelink` answer.
fn parse_pcloud_link(link: &Value) -> Result<String> {
    let host = crate::json::strings(link, "hosts")
        .into_iter()
        .next()
        .ok_or_else(|| ProviderError::protocol("pCloud returned no download host"))?;
    let path = s(link, "path")
        .ok_or_else(|| ProviderError::protocol("pCloud returned no download path"))?;
    Ok(format!("https://{host}{path}"))
}

/// pCloud reports errors in a `result` field with HTTP 200.
fn check_pcloud(value: &Value) -> Result<()> {
    match u(value, "result") {
        None | Some(0) => Ok(()),
        Some(code) => {
            let message = s(value, "error").unwrap_or_default();
            // 1000 log in required, 2000 log in failed, 2094/2095 invalid or expired token.
            if matches!(code, 1000 | 2000 | 2094 | 2095) {
                Err(ProviderError::Auth(format!(
                    "pCloud error {code}: {message}"
                )))
            } else if code == 2005 || code == 2009 {
                Err(ProviderError::NotFound(format!(
                    "pCloud error {code}: {message}"
                )))
            } else {
                Err(ProviderError::protocol(format!(
                    "pCloud error {code}: {message}"
                )))
            }
        }
    }
}

impl Provider for CloudDrive {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn kind(&self) -> ProviderKind {
        self.config.service.kind()
    }

    fn name(&self) -> &str {
        &self.config.name
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            incremental_sync: true,
            http_stream: true,
            playlists: true,
            lyrics: true,
            ..Capabilities::default()
        }
    }

    fn test_connection(&self) -> Result<ServerInfo> {
        let (account, user_id) = self.account()?;
        let service = self.config.service.kind().display_name();
        Ok(ServerInfo {
            name: if account.is_empty() {
                service.to_owned()
            } else {
                format!("{service} ({account})")
            },
            user_id,
            ..ServerInfo::default()
        })
    }

    fn sync(
        &self,
        mode: SyncMode,
        sink: &mut dyn FnMut(SyncEvent),
        cancel: &CancelToken,
    ) -> Result<SyncSummary> {
        let mut emitter = Emitter::new(sink);
        let files = self.crawl(&mut emitter, cancel)?;
        let complete = files::emit_catalog(&files, mode, &mut emitter, cancel, &|entry| {
            self.read_text(&entry.id)
        })?;
        Ok(emitter.finish(complete))
    }

    fn stream(&self, track_id: &str, _options: &StreamOptions) -> Result<StreamSource> {
        self.source(track_id)
    }

    fn open_stream(
        &self,
        track_id: &str,
        _options: &StreamOptions,
    ) -> Result<Box<dyn RemoteReader>> {
        Ok(Box::new(RangeReader::with_http(
            self.http.clone(),
            self.source(track_id)?,
        )?))
    }

    fn download(
        &self,
        track_id: &str,
        _kind: &DownloadKind,
        dest: &Path,
        progress: &mut dyn FnMut(Transfer),
        cancel: &CancelToken,
    ) -> Result<u64> {
        // Cloud storage cannot transcode: every download is the original file.
        self.http
            .download(&self.source(track_id)?, dest, progress, cancel)
    }

    fn cover_art(&self, cover_id: &str, _size: Option<u32>) -> Result<StreamSource> {
        self.source(cover_id)
    }

    fn cover_art_bytes(&self, cover_id: &str, _size: Option<u32>) -> Result<Vec<u8>> {
        self.http.fetch(&self.source(cover_id)?)
    }

    fn lyrics(&self, track: &RemoteTrack) -> Result<Option<Lyrics>> {
        files::sidecar_lyrics(track, &|id| self.read_text(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_google_page() {
        let page = json!({
            "nextPageToken": "p2",
            "files": [
                {"id": "f1", "name": "Album", "mimeType": GOOGLE_FOLDER},
                {"id": "a1", "name": "01 Intro.flac", "mimeType": "audio/flac", "size": "1234", "modifiedTime": "2024-05-01T10:00:00.000Z"},
                {"id": "d1", "name": "notes.pdf", "mimeType": "application/pdf"}
            ]
        });
        let mut listing = Listing::default();
        assert_eq!(
            parse_google_page(&page, &mut listing).as_deref(),
            Some("p2")
        );
        assert_eq!(listing.folders, vec![("f1".to_owned(), "Album".to_owned())]);
        assert_eq!(listing.files.len(), 1);
        assert_eq!(listing.files[0].path, "/01 Intro.flac");
        assert_eq!(listing.files[0].size, Some(1234));
        assert_eq!(listing.files[0].modified, Some(1_714_557_600));
        assert_eq!(
            crate::util::extension(&listing.files[0].path).as_deref(),
            Some("flac")
        );
    }

    #[test]
    fn parses_graph_page() {
        let page = json!({
            "@odata.nextLink": "https://graph.microsoft.com/v1.0/next",
            "value": [
                {"id": "F", "name": "Rock/Pop", "folder": {"childCount": 2}},
                {"id": "T", "name": "song.mp3", "size": 99, "file": {"mimeType": "audio/mpeg"}, "lastModifiedDateTime": "2024-05-01T10:00:00Z"},
                {"id": "C", "name": "cover.jpg", "size": 5, "file": {}}
            ]
        });
        let mut listing = Listing::default();
        assert_eq!(
            parse_graph_page(&page, &mut listing).as_deref(),
            Some("https://graph.microsoft.com/v1.0/next")
        );
        assert_eq!(
            listing.folders,
            vec![("F".to_owned(), "Rock_Pop".to_owned())]
        );
        assert_eq!(
            listing
                .files
                .iter()
                .map(|f| f.id.as_str())
                .collect::<Vec<_>>(),
            ["T", "C"]
        );
    }

    #[test]
    fn parses_box_and_dropbox_pages() {
        let page = json!({"total_count": 3, "entries": [
            {"type": "folder", "id": "11", "name": "Jazz"},
            {"type": "file", "id": "12", "name": "take5.m4a", "size": 10, "modified_at": "2024-05-01T03:00:00-07:00"},
            {"type": "web_link", "id": "13", "name": "x"}
        ]});
        let mut listing = Listing::default();
        assert_eq!(parse_box_page(&page, &mut listing), 3);
        assert_eq!(listing.folders.len(), 1);
        assert_eq!(listing.files[0].modified, Some(1_714_557_600));

        let page = json!({"has_more": false, "entries": [
            {".tag": "folder", "id": "id:f", "path_display": "/Music/A"},
            {".tag": "file", "id": "id:1", "path_display": "/Music/A/one.ogg", "size": 7, "server_modified": "2024-05-01T10:00:00Z"},
            {".tag": "file", "id": "id:2", "path_display": "/Other/two.ogg"}
        ]});
        let mut files = Vec::new();
        parse_dropbox_page(&page, "/music", &mut files);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "/A/one.ogg");
        assert_eq!(files[0].id, "id:1");
    }

    #[test]
    fn parses_pcloud_tree_and_link() {
        let tree = json!({"result": 0, "metadata": {"isfolder": true, "name": "/", "contents": [
            {"isfolder": true, "name": "Band", "folderid": 5, "contents": [
                {"isfolder": false, "name": "a.opus", "fileid": 77, "size": 3, "modified": 1_700_000_000}
            ]},
            {"isfolder": false, "name": "readme.txt", "fileid": 78}
        ]}});
        check_pcloud(&tree).unwrap();
        let mut files = Vec::new();
        walk_pcloud(&tree["metadata"], "", &mut files);
        assert_eq!(
            files,
            vec![FileEntry {
                id: "77".into(),
                path: "/Band/a.opus".into(),
                size: Some(3),
                modified: Some(1_700_000_000)
            }]
        );
        let link = json!({"result": 0, "hosts": ["c1.pcloud.com"], "path": "/abc/a.opus"});
        assert_eq!(
            parse_pcloud_link(&link).unwrap(),
            "https://c1.pcloud.com/abc/a.opus"
        );
        assert!(
            check_pcloud(&json!({"result": 2094, "error": "Invalid token"}))
                .unwrap_err()
                .is_auth()
        );
    }

    #[test]
    fn config_debug_hides_tokens() {
        let config = CloudConfig {
            id: "g".into(),
            name: "Drive".into(),
            service: CloudService::GoogleDrive,
            client: OAuthClient {
                client_id: "cid".into(),
                client_secret: Some(Secret::new("csecret")),
                redirect_port: None,
            },
            tokens: OAuthTokens {
                access_token: Secret::new("atoken"),
                refresh_token: Some(Secret::new("rtoken")),
                expires_at: None,
                api_host: None,
            },
            root: None,
            http: HttpConfig::default(),
        };
        let debug = format!("{config:?}");
        assert!(debug.contains("cid"));
        for secret in ["csecret", "atoken", "rtoken"] {
            assert!(!debug.contains(secret));
        }
        let drive = CloudDrive::new(config).unwrap();
        assert_eq!(drive.kind(), ProviderKind::GoogleDrive);
        assert!(!format!("{drive:?}").contains("atoken"));
    }

    #[test]
    fn authorize_requires_client_id() {
        let client = OAuthClient {
            client_id: String::new(),
            client_secret: None,
            redirect_port: None,
        };
        let error = CloudDrive::authorize(CloudService::Dropbox, client).unwrap_err();
        assert!(error.to_string().contains("dropbox.com/developers"));
        for service in CloudService::ALL {
            assert!(service.endpoints().authorize_url.starts_with("https://"));
        }
    }
}
