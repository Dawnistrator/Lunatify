use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rspotify::clients::{BaseClient, OAuthClient};
use rspotify::http::HttpError;
use rspotify::model::SubscriptionLevel;
use rspotify::prelude::Id;
use rspotify::{
    AuthCodePkceSpotify, CallbackError, ClientError, Config, Credentials, OAuth, Token,
    TokenCallback,
};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::time::Instant;
use url::Url;

use crate::config::{redirect_uri_for_port, validate_client_id};

pub const KEYRING_SERVICE: &str = "com.lunatify.desktop";
pub const KEYRING_TOKEN_USER: &str = "spotify_oauth_token";
pub const KEYRING_PLAYBACK_USER: &str = "librespot_playback_creds";
pub const PLAYBACK_OAUTH_PORT: u16 = 8898;
pub const PLAYBACK_OAUTH_PATH: &str = "/login";
pub const PLAYBACK_REDIRECT_URI: &str = "http://127.0.0.1:8898/login";
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(180);

const MUSIC_SCOPES: &[&str] = &[
    "user-read-private",
    "user-read-email",
    "user-library-read",
    "user-library-modify",
    "playlist-read-private",
    "playlist-read-collaborative",
    "user-follow-read",
    "user-read-recently-played",
    "user-top-read",
    "user-read-playback-state",
    "user-modify-playback-state",
    "user-read-currently-playing",
    "streaming",
];

/// Return the 13 music-only OAuth scopes required by Lunatify.
pub fn required_scopes() -> HashSet<String> {
    MUSIC_SCOPES.iter().map(|s| (*s).to_owned()).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PremiumVerification {
    ProfileField,
    PlayerApiProbe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotifyProfile {
    pub user_id: String,
    pub display_name: String,
    pub verification: PremiumVerification,
}

/// Authenticated Spotify session holding a live `rspotify` PKCE client and verified profile.
pub struct AuthenticatedSession {
    pub client: AuthCodePkceSpotify,
    pub profile: SpotifyProfile,
}

impl AuthenticatedSession {
    /// Ensure the OAuth access token is fresh and return the bearer string.
    #[expect(dead_code, reason = "used by Phase 3+ Web API integrations")]
    pub async fn fresh_access_token(&self) -> Result<String, AuthError> {
        if let Err(err) = self.client.auto_reauth().await {
            return Err(classify_client_error(err, false).await);
        }
        let guard = self
            .client
            .token
            .lock()
            .await
            .map_err(|_| AuthError::Api("token mutex poisoned".to_owned()))?;
        guard
            .as_ref()
            .map(|tok| tok.access_token.clone())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AuthError::SessionExpired("missing access token".to_owned()))
    }
}

impl fmt::Debug for AuthenticatedSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthenticatedSession")
            .field("profile", &self.profile)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("{0}")]
    InvalidClientId(&'static str),
    #[error("could not open browser: {0}")]
    BrowserLaunch(String),
    #[error("failed to bind loopback callback server on 127.0.0.1:{port}: {source}")]
    LoopbackBind {
        port: u16,
        #[source]
        source: std::io::Error,
    },
    #[error("login cancelled")]
    Cancelled,
    #[error("login timed out waiting for Spotify callback")]
    Timeout,
    #[error("Spotify authorization denied: {error}")]
    SpotifyDenied {
        error: String,
        description: Option<String>,
    },
    #[error("invalid OAuth callback request: {0}")]
    InvalidCallback(String),
    #[error("OAuth state mismatch")]
    StateMismatch,
    #[error("Spotify Premium required: {reason}")]
    PremiumRequired { reason: String },
    #[error("Spotify API access forbidden: {detail}")]
    AccessForbidden { detail: String },
    #[error("credential store error: {0}")]
    Keyring(String),
    #[error("token exchange failed: {0}")]
    TokenExchange(String),
    #[error("session expired: {0}")]
    SessionExpired(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("Spotify API error: {0}")]
    Api(String),
}

impl AuthError {
    /// Return a concise, actionable message suitable for displaying in the Lunatify UI.
    #[must_use]
    pub fn user_message(&self) -> String {
        match self {
            Self::InvalidClientId(msg) => (*msg).to_owned(),
            Self::BrowserLaunch(msg) => {
                format!("Could not launch browser ({msg}). Check your default browser settings.")
            }
            Self::LoopbackBind { port, .. } => format!(
                "Port 127.0.0.1:{port} is busy. Close other apps using that port and retry."
            ),
            Self::Cancelled => "Sign-in cancelled.".to_owned(),
            Self::Timeout => "Sign-in timed out after 3 minutes. Click Login to try again.".to_owned(),
            Self::SpotifyDenied { error, description } => match description {
                Some(desc) if !desc.is_empty() => format!("Spotify sign-in denied ({error}): {desc}"),
                _ => format!("Spotify sign-in denied ({error})."),
            },
            Self::InvalidCallback(_) => {
                "Received an invalid callback from Spotify. Please retry sign-in.".to_owned()
            }
            Self::StateMismatch => {
                "Security state mismatch on OAuth callback. Please retry sign-in.".to_owned()
            }
            Self::PremiumRequired { .. } => {
                "Lunatify requires an active Spotify Premium account. Free accounts are not supported."
                    .to_owned()
            }
            Self::AccessForbidden { .. } => {
                "Spotify returned 403 Forbidden. Ensure your account has Premium and is listed in your Spotify App's User Management."
                    .to_owned()
            }
            Self::Keyring(msg) => format!("Windows Credential Manager error: {msg}"),
            Self::TokenExchange(_) => {
                "Failed to exchange Spotify authorization code. Check your Client ID & Redirect URI."
                    .to_owned()
            }
            Self::SessionExpired(_) => {
                "Saved Spotify session expired or was revoked. Please sign in again.".to_owned()
            }
            Self::Network(_) => {
                "Could not reach Spotify. Check your internet connection and retry.".to_owned()
            }
            Self::Api(msg) => format!("Spotify verification failed: {msg}"),
        }
    }
}

/// Abstract token persistence backend (OS keyring in production, mockable in tests).
pub trait TokenStore: Send + Sync {
    fn load(&self) -> Result<Option<Token>, AuthError>;
    fn save(&self, token: &Token) -> Result<(), AuthError>;
    fn clear(&self) -> Result<(), AuthError>;
}

/// Windows Credential Manager / OS keyring implementation backed by `keyring`.
pub struct KeyringTokenStore {
    service: String,
    user: String,
    lock: Mutex<()>,
}

impl Default for KeyringTokenStore {
    fn default() -> Self {
        Self::new(KEYRING_SERVICE, KEYRING_TOKEN_USER)
    }
}

impl KeyringTokenStore {
    /// Create a keyring store scoped to `service` and `user`.
    #[must_use]
    pub fn new(service: impl Into<String>, user: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            user: user.into(),
            lock: Mutex::new(()),
        }
    }

    fn entry(&self) -> Result<keyring::Entry, AuthError> {
        keyring::Entry::new(&self.service, &self.user)
            .map_err(|e| AuthError::Keyring(e.to_string()))
    }

    fn load_unlocked(&self) -> Result<Option<Token>, AuthError> {
        let entry = self.entry()?;
        let raw = match entry.get_secret() {
            Ok(bytes) => bytes,
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(err) => return Err(AuthError::Keyring(err.to_string())),
        };
        let token: Token = serde_json::from_slice(&raw)
            .map_err(|e| AuthError::Keyring(format!("corrupt stored token JSON: {e}")))?;
        Ok(Some(token))
    }
}

impl TokenStore for KeyringTokenStore {
    fn load(&self) -> Result<Option<Token>, AuthError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AuthError::Keyring("keyring mutex poisoned".to_owned()))?;
        self.load_unlocked()
    }

    fn save(&self, token: &Token) -> Result<(), AuthError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AuthError::Keyring("keyring mutex poisoned".to_owned()))?;

        let existing = if token.refresh_token.is_none() {
            self.load_unlocked().ok().flatten()
        } else {
            None
        };
        let merged = merge_refresh_token(token.clone(), existing.as_ref());

        let json_bytes = serde_json::to_vec(&merged)
            .map_err(|e| AuthError::Keyring(format!("failed to serialize token: {e}")))?;
        let entry = self.entry()?;
        entry
            .set_secret(&json_bytes)
            .map_err(|e| AuthError::Keyring(e.to_string()))
    }

    fn clear(&self) -> Result<(), AuthError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AuthError::Keyring("keyring mutex poisoned".to_owned()))?;
        let entry = self.entry()?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(AuthError::Keyring(err.to_string())),
        }
    }
}

fn merge_refresh_token(mut incoming: Token, existing: Option<&Token>) -> Token {
    if incoming.refresh_token.is_none()
        && let Some(prev_refresh) = existing.and_then(|t| t.refresh_token.as_ref())
    {
        incoming.refresh_token = Some(prev_refresh.clone());
    }
    incoming
}

async fn load_token_async(store: Arc<dyn TokenStore>) -> Result<Option<Token>, AuthError> {
    tokio::task::spawn_blocking(move || store.load())
        .await
        .map_err(|e| AuthError::Keyring(format!("keyring task failed: {e}")))?
}

async fn save_token_async(store: Arc<dyn TokenStore>, token: Token) -> Result<(), AuthError> {
    tokio::task::spawn_blocking(move || store.save(&token))
        .await
        .map_err(|e| AuthError::Keyring(format!("keyring task failed: {e}")))?
}

pub async fn clear_playback_creds(store: Arc<dyn PlaybackCredStore>) -> Result<(), AuthError> {
    tokio::task::spawn_blocking(move || store.clear())
        .await
        .map_err(|e| AuthError::Keyring(format!("keyring task failed: {e}")))?
}

/// Abstract persistence backend for reusable `librespot` playback credentials.
pub trait PlaybackCredStore: Send + Sync {
    fn load(&self) -> Result<Option<librespot_core::authentication::Credentials>, AuthError>;
    fn save(&self, creds: &librespot_core::authentication::Credentials) -> Result<(), AuthError>;
    fn clear(&self) -> Result<(), AuthError>;
}

/// Windows Credential Manager store for reusable `librespot` credentials.
pub struct KeyringPlaybackCredStore {
    service: String,
    user: String,
    lock: Mutex<()>,
}

impl Default for KeyringPlaybackCredStore {
    fn default() -> Self {
        Self::new(KEYRING_SERVICE, KEYRING_PLAYBACK_USER)
    }
}

impl KeyringPlaybackCredStore {
    /// Create a playback credential keyring store scoped to `service` and `user`.
    #[must_use]
    pub fn new(service: impl Into<String>, user: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            user: user.into(),
            lock: Mutex::new(()),
        }
    }

    fn entry(&self) -> Result<keyring::Entry, AuthError> {
        keyring::Entry::new(&self.service, &self.user)
            .map_err(|e| AuthError::Keyring(e.to_string()))
    }
}

impl PlaybackCredStore for KeyringPlaybackCredStore {
    fn load(&self) -> Result<Option<librespot_core::authentication::Credentials>, AuthError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AuthError::Keyring("keyring mutex poisoned".to_owned()))?;
        let entry = self.entry()?;
        let raw = match entry.get_secret() {
            Ok(bytes) => bytes,
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(err) => return Err(AuthError::Keyring(err.to_string())),
        };
        let creds: librespot_core::authentication::Credentials = serde_json::from_slice(&raw)
            .map_err(|e| AuthError::Keyring(format!("corrupt playback credentials JSON: {e}")))?;
        Ok(Some(creds))
    }

    fn save(&self, creds: &librespot_core::authentication::Credentials) -> Result<(), AuthError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AuthError::Keyring("keyring mutex poisoned".to_owned()))?;
        let json_bytes = serde_json::to_vec(creds)
            .map_err(|e| AuthError::Keyring(format!("failed to serialize playback creds: {e}")))?;
        let entry = self.entry()?;
        entry
            .set_secret(&json_bytes)
            .map_err(|e| AuthError::Keyring(e.to_string()))
    }

    fn clear(&self) -> Result<(), AuthError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AuthError::Keyring("keyring mutex poisoned".to_owned()))?;
        let entry = self.entry()?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(AuthError::Keyring(err.to_string())),
        }
    }
}

pub async fn load_playback_creds(
    store: Arc<dyn PlaybackCredStore>,
) -> Result<Option<librespot_core::authentication::Credentials>, AuthError> {
    tokio::task::spawn_blocking(move || store.load())
        .await
        .map_err(|e| AuthError::Keyring(format!("keyring task failed: {e}")))?
}

pub async fn save_playback_creds(
    store: Arc<dyn PlaybackCredStore>,
    creds: librespot_core::authentication::Credentials,
) -> Result<(), AuthError> {
    tokio::task::spawn_blocking(move || store.save(&creds))
        .await
        .map_err(|e| AuthError::Keyring(format!("keyring task failed: {e}")))?
}

async fn clear_token_async(store: Arc<dyn TokenStore>) -> Result<(), AuthError> {
    tokio::task::spawn_blocking(move || store.clear())
        .await
        .map_err(|e| AuthError::Keyring(format!("keyring task failed: {e}")))?
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CallbackParse {
    Ignore,
    Code(String),
    Denied {
        error: String,
        description: Option<String>,
    },
    StateMismatch,
    Invalid(String),
}

#[cfg(test)]
fn parse_callback_request(request_line: &str, expected_state: &str) -> CallbackParse {
    parse_callback_request_for_path(request_line, "/callback", expected_state)
}

fn parse_callback_request_for_path(
    request_line: &str,
    expected_path: &str,
    expected_state: &str,
) -> CallbackParse {
    let mut parts = request_line.split_whitespace();
    let Some(method) = parts.next() else {
        return CallbackParse::Invalid("empty HTTP request line".to_owned());
    };
    let Some(target) = parts.next() else {
        return CallbackParse::Invalid("missing HTTP request target".to_owned());
    };
    if !method.eq_ignore_ascii_case("GET") {
        return CallbackParse::Ignore;
    }

    let Ok(parsed) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        return CallbackParse::Invalid("malformed callback URL".to_owned());
    };

    if parsed.path() != expected_path {
        return CallbackParse::Ignore;
    }

    let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();

    if let Some(error) = params.get("error") {
        return CallbackParse::Denied {
            error: error.clone(),
            description: params.get("error_description").cloned(),
        };
    }

    match params.get("state") {
        Some(state) if state == expected_state => {}
        _ => return CallbackParse::StateMismatch,
    }

    match params.get("code") {
        Some(code) if !code.trim().is_empty() => CallbackParse::Code(code.clone()),
        _ => CallbackParse::Invalid("missing authorization code".to_owned()),
    }
}

fn static_callback_html(title: &str, subtitle: &str) -> String {
    let body = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <title>Lunatify — {title}</title>\
         <style>body{{margin:0;min-height:100vh;display:grid;place-items:center;\
         background:#000;color:#fff;font-family:system-ui,-apple-system,sans-serif;}}\
         .box{{max-width:440px;padding:28px;border:1px solid #fff;border-radius:10px;}}\
         h1{{margin:0 0 8px;font-size:18px;}}p{{margin:0;color:#c4c4c4;font-size:14px;line-height:1.5;}}</style>\
         </head><body><div class=\"box\"><h1>{title}</h1><p>{subtitle}</p></div></body></html>"
    );
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

async fn write_http_response(stream: &mut TcpStream, response: &str) {
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.flush().await;
}

async fn handle_callback_connection(
    mut stream: TcpStream,
    expected_path: &str,
    expected_state: &str,
) -> Option<Result<String, AuthError>> {
    let mut reader = BufReader::new(&mut stream);
    let mut request_line = String::new();
    let read_res = tokio::time::timeout(
        Duration::from_secs(5),
        reader.read_line(&mut request_line),
    )
    .await;

    let Ok(Ok(bytes_read)) = read_res else {
        return None;
    };
    if bytes_read == 0 || request_line.len() > 8192 {
        return None;
    }

    match parse_callback_request_for_path(&request_line, expected_path, expected_state) {
        CallbackParse::Ignore => {
            write_http_response(
                &mut stream,
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await;
            None
        }
        CallbackParse::Code(code) => {
            let html = static_callback_html(
                "Authorization Received",
                "You can close this tab and return to Lunatify.",
            );
            write_http_response(&mut stream, &html).await;
            Some(Ok(code))
        }
        CallbackParse::Denied { error, description } => {
            let html = static_callback_html(
                "Authorization Cancelled",
                "Spotify did not grant access. Return to Lunatify to inspect the status.",
            );
            write_http_response(&mut stream, &html).await;
            Some(Err(AuthError::SpotifyDenied { error, description }))
        }
        CallbackParse::StateMismatch => {
            let html = static_callback_html(
                "Security Check Failed",
                "The OAuth state token did not match. Return to Lunatify and retry sign-in.",
            );
            write_http_response(&mut stream, &html).await;
            Some(Err(AuthError::StateMismatch))
        }
        CallbackParse::Invalid(reason) => {
            let html = static_callback_html(
                "Invalid Callback",
                "Return to Lunatify and try signing in again.",
            );
            write_http_response(&mut stream, &html).await;
            Some(Err(AuthError::InvalidCallback(reason)))
        }
    }
}

async fn wait_for_oauth_callback(
    listener: TcpListener,
    expected_path: &str,
    expected_state: String,
    mut cancel_rx: oneshot::Receiver<()>,
    timeout: Duration,
) -> Result<String, AuthError> {
    let deadline = Instant::now() + timeout;

    loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                return Err(AuthError::Cancelled);
            }
            () = tokio::time::sleep_until(deadline) => {
                return Err(AuthError::Timeout);
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _peer)) => {
                        if let Some(outcome) = handle_callback_connection(stream, expected_path, &expected_state).await {
                            return outcome;
                        }
                    }
                    Err(err) => {
                        return Err(AuthError::InvalidCallback(format!("accept failed: {err}")));
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProductGateOutcome {
    VerifiedProfile,
    RejectedFree,
    NeedsPlayerProbe,
}

/// Evaluate the optional `product` field returned by `GET /v1/me`.
#[must_use]
pub fn evaluate_profile_product(product: Option<SubscriptionLevel>) -> ProductGateOutcome {
    match product {
        Some(SubscriptionLevel::Premium) => ProductGateOutcome::VerifiedProfile,
        Some(SubscriptionLevel::Free) => ProductGateOutcome::RejectedFree,
        None => ProductGateOutcome::NeedsPlayerProbe,
    }
}

async fn classify_client_error(err: ClientError, for_token_exchange: bool) -> AuthError {
    match err {
        ClientError::Http(http_err) => match *http_err {
            HttpError::StatusCode(resp) => {
                let status = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                let body_lower = body.to_ascii_lowercase();
                if status == 401 {
                    if for_token_exchange {
                        AuthError::TokenExchange(format!("HTTP 401: {body}"))
                    } else {
                        AuthError::SessionExpired(body)
                    }
                } else if status == 403 {
                    if body_lower.contains("premium") {
                        AuthError::PremiumRequired {
                            reason: "Spotify returned 403 PREMIUM_REQUIRED".to_owned(),
                        }
                    } else {
                        AuthError::AccessForbidden { detail: body }
                    }
                } else if for_token_exchange {
                    AuthError::TokenExchange(format!("HTTP {status}: {body}"))
                } else {
                    AuthError::Api(format!("HTTP {status}: {body}"))
                }
            }
            HttpError::Client(req_err) => AuthError::Network(req_err.to_string()),
        },
        ClientError::InvalidToken => AuthError::SessionExpired("missing or invalid token".to_owned()),
        other => {
            if for_token_exchange {
                AuthError::TokenExchange(other.to_string())
            } else {
                AuthError::Api(other.to_string())
            }
        }
    }
}

/// Verify that the authenticated user has an active Spotify Premium subscription.
async fn verify_premium_session(client: &AuthCodePkceSpotify) -> Result<SpotifyProfile, AuthError> {
    let user = match client.me().await {
        Ok(u) => u,
        Err(err) => return Err(classify_client_error(err, false).await),
    };

    #[expect(
        deprecated,
        reason = "Spotify may omit product in 2026 Dev Mode; enforce when present and probe Player API when absent"
    )]
    let product = user.product;

    let verification = match evaluate_profile_product(product) {
        ProductGateOutcome::VerifiedProfile => PremiumVerification::ProfileField,
        ProductGateOutcome::RejectedFree => {
            return Err(AuthError::PremiumRequired {
                reason: "account product tier is free".to_owned(),
            });
        }
        ProductGateOutcome::NeedsPlayerProbe => match client.device().await {
            Ok(_) => PremiumVerification::PlayerApiProbe,
            Err(err) => {
                let mapped = classify_client_error(err, false).await;
                return Err(match mapped {
                    AuthError::AccessForbidden { detail } => AuthError::PremiumRequired {
                        reason: if detail.is_empty() {
                            "Player API returned 403 Forbidden".to_owned()
                        } else {
                            detail
                        },
                    },
                    other => other,
                });
            }
        },
    };

    let user_id = user.id.id().to_owned();
    let display_name = user
        .display_name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| user_id.clone());

    Ok(SpotifyProfile {
        user_id,
        display_name,
        verification,
    })
}

fn build_keyring_callback(store: Arc<dyn TokenStore>) -> TokenCallback {
    TokenCallback(Box::new(move |token| {
        store
            .save(&token)
            .map_err(|e| CallbackError::CustomizedError(e.to_string()))
    }))
}

fn build_oauth(redirect_port: u16) -> OAuth {
    OAuth {
        redirect_uri: redirect_uri_for_port(redirect_port),
        scopes: required_scopes(),
        ..Default::default()
    }
}

fn build_long_lived_client(
    client_id: &str,
    redirect_port: u16,
    token: Token,
    store: Arc<dyn TokenStore>,
) -> AuthCodePkceSpotify {
    let creds = Credentials::new_pkce(client_id);
    let oauth = build_oauth(redirect_port);
    let config = Config {
        token_cached: false,
        token_refreshing: true,
        token_callback_fn: Arc::new(Some(build_keyring_callback(store))),
        ..Default::default()
    };
    AuthCodePkceSpotify::from_token_with_config(token, creds, oauth, config)
}

/// Run interactive OAuth 2.0 PKCE loopback login, enforce Premium, and persist token to keyring.
pub async fn login_interactive(
    client_id: String,
    redirect_port: u16,
    store: Arc<dyn TokenStore>,
    cancel_rx: oneshot::Receiver<()>,
) -> Result<AuthenticatedSession, AuthError> {
    let clean_id = validate_client_id(&client_id).map_err(AuthError::InvalidClientId)?;

    let addr = SocketAddr::from(([127, 0, 0, 1], redirect_port));
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|source| AuthError::LoopbackBind {
            port: redirect_port,
            source,
        })?;

    let creds = Credentials::new_pkce(&clean_id);
    let oauth = build_oauth(redirect_port);
    let config = Config {
        token_cached: false,
        token_refreshing: true,
        token_callback_fn: Arc::new(None),
        ..Default::default()
    };

    let mut staging = AuthCodePkceSpotify::with_config(creds, oauth, config);
    let auth_url = staging
        .get_authorize_url(Some(64))
        .map_err(|e| AuthError::Api(e.to_string()))?;
    let expected_state = staging.oauth.state.clone();

    crate::desktop::open_external_url(&auth_url).map_err(AuthError::BrowserLaunch)?;

    let code = wait_for_oauth_callback(
        listener,
        "/callback",
        expected_state,
        cancel_rx,
        LOGIN_TIMEOUT,
    )
    .await?;

    if let Err(err) = staging.request_token(&code).await {
        return Err(classify_client_error(err, true).await);
    }

    // Enforce Spotify Premium BEFORE persisting any token to Credential Manager.
    let profile = verify_premium_session(&staging).await?;

    let token = {
        let guard = staging
            .token
            .lock()
            .await
            .map_err(|_| AuthError::Api("token mutex poisoned".to_owned()))?;
        guard
            .clone()
            .ok_or_else(|| AuthError::TokenExchange("missing token after exchange".to_owned()))?
    };

    save_token_async(store.clone(), token.clone()).await?;
    let client = build_long_lived_client(&clean_id, redirect_port, token, store);

    Ok(AuthenticatedSession { client, profile })
}

/// Restore a saved OAuth session from the keyring, refreshing and verifying Premium status.
pub async fn restore_session(
    client_id: String,
    redirect_port: u16,
    store: Arc<dyn TokenStore>,
) -> Result<Option<AuthenticatedSession>, AuthError> {
    let clean_id = validate_client_id(&client_id).map_err(AuthError::InvalidClientId)?;

    let saved = match load_token_async(store.clone()).await {
        Ok(Some(token)) => token,
        Ok(None) => return Ok(None),
        Err(err) => {
            tracing::warn!(error = %err, "stored keyring token unreadable; clearing entry");
            let _ = clear_token_async(store).await;
            return Ok(None);
        }
    };

    let client = build_long_lived_client(&clean_id, redirect_port, saved, store.clone());
    match verify_premium_session(&client).await {
        Ok(profile) => Ok(Some(AuthenticatedSession { client, profile })),
        Err(err @ (AuthError::PremiumRequired { .. } | AuthError::SessionExpired(_) | AuthError::TokenExchange(_))) => {
            let _ = clear_token_async(store).await;
            Err(err)
        }
        Err(err) => {
            // Preserve token on transient network errors so offline launch doesn't wipe credentials.
            Err(err)
        }
    }
}

/// Check if a token currently exists in the store without making network calls.
pub async fn has_stored_token(store: Arc<dyn TokenStore>) -> bool {
    matches!(load_token_async(store).await, Ok(Some(_)))
}

/// Clear stored OAuth credentials from the keyring.
pub async fn logout(store: Arc<dyn TokenStore>) -> Result<(), AuthError> {
    clear_token_async(store).await
}

/// Obtain a separate `streaming`-only OAuth token for `librespot` using its session client ID.
pub async fn authorize_playback_grant(
    cancel_rx: oneshot::Receiver<()>,
) -> Result<String, AuthError> {
    let playback_client_id = librespot_core::SessionConfig::default().client_id;
    let addr = SocketAddr::from(([127, 0, 0, 1], PLAYBACK_OAUTH_PORT));
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|source| AuthError::LoopbackBind {
            port: PLAYBACK_OAUTH_PORT,
            source,
        })?;

    let creds = Credentials::new_pkce(&playback_client_id);
    let oauth = OAuth {
        redirect_uri: PLAYBACK_REDIRECT_URI.to_owned(),
        scopes: HashSet::from(["streaming".to_owned()]),
        ..Default::default()
    };
    let config = Config {
        token_cached: false,
        token_refreshing: false,
        token_callback_fn: Arc::new(None),
        ..Default::default()
    };

    let mut staging = AuthCodePkceSpotify::with_config(creds, oauth, config);
    let auth_url = staging
        .get_authorize_url(Some(64))
        .map_err(|e| AuthError::Api(e.to_string()))?;
    let expected_state = staging.oauth.state.clone();

    crate::desktop::open_external_url(&auth_url).map_err(AuthError::BrowserLaunch)?;

    let code = wait_for_oauth_callback(
        listener,
        PLAYBACK_OAUTH_PATH,
        expected_state,
        cancel_rx,
        LOGIN_TIMEOUT,
    )
    .await?;

    if let Err(err) = staging.request_token(&code).await {
        return Err(classify_client_error(err, true).await);
    }

    let guard = staging
        .token
        .lock()
        .await
        .map_err(|_| AuthError::Api("token mutex poisoned".to_owned()))?;
    guard
        .as_ref()
        .map(|tok| tok.access_token.clone())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AuthError::TokenExchange("missing playback token after exchange".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_scopes_are_music_only_and_include_premium_and_streaming() {
        let scopes = required_scopes();
        assert_eq!(scopes.len(), 13);
        assert!(scopes.contains("user-read-private"));
        assert!(scopes.contains("streaming"));
        assert!(scopes.contains("user-read-playback-state"));
        assert!(!scopes.contains("user-read-playback-position"));
        assert!(!scopes.iter().any(|s| s.contains("show") || s.contains("episode")));
    }

    #[test]
    fn parse_callback_request_handles_valid_error_state_and_favicon() {
        assert_eq!(
            parse_callback_request("GET /callback?code=abc123&state=xyz HTTP/1.1\r\n", "xyz"),
            CallbackParse::Code("abc123".to_owned())
        );

        assert_eq!(
            parse_callback_request("GET /callback?code=abc123&state=wrong HTTP/1.1\r\n", "xyz"),
            CallbackParse::StateMismatch
        );

        assert_eq!(
            parse_callback_request("GET /callback?code=abc123 HTTP/1.1\r\n", "xyz"),
            CallbackParse::StateMismatch
        );

        assert_eq!(
            parse_callback_request(
                "GET /callback?error=access_denied&error_description=User%20cancelled&state=xyz HTTP/1.1\r\n",
                "xyz"
            ),
            CallbackParse::Denied {
                error: "access_denied".to_owned(),
                description: Some("User cancelled".to_owned()),
            }
        );

        assert_eq!(
            parse_callback_request("GET /favicon.ico HTTP/1.1\r\n", "xyz"),
            CallbackParse::Ignore
        );

        assert!(matches!(
            parse_callback_request("GET /callback?state=xyz HTTP/1.1\r\n", "xyz"),
            CallbackParse::Invalid(_)
        ));
    }

    #[test]
    fn evaluate_profile_product_enforces_premium_and_falls_back_on_none() {
        assert_eq!(
            evaluate_profile_product(Some(SubscriptionLevel::Premium)),
            ProductGateOutcome::VerifiedProfile
        );
        assert_eq!(
            evaluate_profile_product(Some(SubscriptionLevel::Free)),
            ProductGateOutcome::RejectedFree
        );
        assert_eq!(
            evaluate_profile_product(None),
            ProductGateOutcome::NeedsPlayerProbe
        );
    }

    #[test]
    fn merge_refresh_token_preserves_existing_when_absent() {
        let existing = Token {
            access_token: "old_access".to_owned(),
            refresh_token: Some("keep_me".to_owned()),
            ..Default::default()
        };
        let incoming_no_rt = Token {
            access_token: "new_access".to_owned(),
            refresh_token: None,
            ..Default::default()
        };
        let merged = merge_refresh_token(incoming_no_rt, Some(&existing));
        assert_eq!(merged.refresh_token.as_deref(), Some("keep_me"));

        let incoming_new_rt = Token {
            access_token: "new_access".to_owned(),
            refresh_token: Some("rotated_rt".to_owned()),
            ..Default::default()
        };
        let replaced = merge_refresh_token(incoming_new_rt, Some(&existing));
        assert_eq!(replaced.refresh_token.as_deref(), Some("rotated_rt"));
    }

    #[tokio::test]
    async fn loopback_server_ignores_favicon_and_captures_code() {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind ephemeral loopback");
        let port = listener.local_addr().expect("local addr").port();
        let (_cancel_tx, cancel_rx) = oneshot::channel();

        let server = tokio::spawn(wait_for_oauth_callback(
            listener,
            "/callback",
            "state_ok".to_owned(),
            cancel_rx,
            Duration::from_secs(5),
        ));

        let mut fav_stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect favicon");
        fav_stream
            .write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .expect("send favicon request");

        let mut cb_stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect callback");
        cb_stream
            .write_all(b"GET /callback?code=pkce_code_42&state=state_ok HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .expect("send callback request");

        let result = server.await.expect("join server task");
        assert_eq!(result.expect("expected code"), "pkce_code_42");
    }

    #[tokio::test]
    async fn loopback_server_cancels_cleanly() {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind ephemeral loopback");
        let (cancel_tx, cancel_rx) = oneshot::channel();

        let server = tokio::spawn(wait_for_oauth_callback(
            listener,
            "/callback",
            "state_ok".to_owned(),
            cancel_rx,
            Duration::from_secs(5),
        ));

        let _ = cancel_tx.send(());
        let result = server.await.expect("join cancelled server");
        assert!(matches!(result, Err(AuthError::Cancelled)));
    }

    #[test]
    fn parse_callback_request_for_path_supports_playback_login_path() {
        assert_eq!(
            parse_callback_request_for_path(
                "GET /login?code=abc&state=xyz HTTP/1.1\r\n",
                PLAYBACK_OAUTH_PATH,
                "xyz"
            ),
            CallbackParse::Code("abc".to_owned())
        );
        assert_eq!(
            parse_callback_request_for_path(
                "GET /callback?code=abc&state=xyz HTTP/1.1\r\n",
                PLAYBACK_OAUTH_PATH,
                "xyz"
            ),
            CallbackParse::Ignore
        );
    }

    #[test]
    fn playback_credentials_json_round_trip() {
        let creds = librespot_core::authentication::Credentials {
            username: Some("test_user".to_owned()),
            auth_type: librespot_protocol::authentication::AuthenticationType::AUTHENTICATION_STORED_SPOTIFY_CREDENTIALS,
            auth_data: vec![1, 2, 3, 4, 42],
        };
        let bytes = serde_json::to_vec(&creds).expect("serialize playback creds");
        let decoded: librespot_core::authentication::Credentials =
            serde_json::from_slice(&bytes).expect("deserialize playback creds");
        assert_eq!(decoded, creds);
    }
}
