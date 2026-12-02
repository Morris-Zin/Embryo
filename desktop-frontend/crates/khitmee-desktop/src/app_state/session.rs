use reqwest::blocking::Client;
use reqwest::header::{COOKIE, SET_COOKIE};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::time::Duration;

pub const SESSION_SECRET_SCHEMA_VERSION: u32 = 1;
pub const KEYRING_SERVICE: &str = "Khitmee Desktop";
pub const KEYRING_ACCOUNT: &str = "frappe-session";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSession {
    pub schema_version: u32,
    pub server_url: String,
    pub username: String,
    pub sid: String,
    pub full_name: Option<String>,
}

impl StoredSession {
    pub fn new(
        server_url: impl Into<String>,
        username: impl Into<String>,
        sid: impl Into<String>,
        full_name: Option<String>,
    ) -> Self {
        Self {
            schema_version: SESSION_SECRET_SCHEMA_VERSION,
            server_url: server_url.into().trim_end_matches('/').to_owned(),
            username: username.into(),
            sid: sid.into(),
            full_name,
        }
    }

    pub fn is_well_formed(&self) -> bool {
        self.schema_version == SESSION_SECRET_SCHEMA_VERSION
            && !self.server_url.trim().is_empty()
            && !self.username.trim().is_empty()
            && !self.sid.trim().is_empty()
    }
}

impl fmt::Debug for StoredSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoredSession")
            .field("schema_version", &self.schema_version)
            .field("server_url", &self.server_url)
            .field("username", &self.username)
            .field("sid", &"<redacted>")
            .field("full_name", &self.full_name)
            .finish()
    }
}

pub trait SessionCredentialStore {
    fn read_secret(&self) -> Result<Option<String>, String>;
    fn write_secret(&self, secret: &str) -> Result<(), String>;
    fn delete_secret(&self) -> Result<(), String>;
}

pub struct KeyringSessionStore {
    service: &'static str,
    account: &'static str,
}

impl KeyringSessionStore {
    pub fn new() -> Self {
        Self {
            service: KEYRING_SERVICE,
            account: KEYRING_ACCOUNT,
        }
    }

    fn entry(&self) -> Result<keyring::Entry, String> {
        keyring::Entry::new(self.service, self.account)
            .map_err(|err| format!("open Windows Credential Manager entry: {err}"))
    }
}

impl Default for KeyringSessionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionCredentialStore for KeyringSessionStore {
    fn read_secret(&self) -> Result<Option<String>, String> {
        match self.entry()?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(format!("read session credential: {err}")),
        }
    }

    fn write_secret(&self, secret: &str) -> Result<(), String> {
        self.entry()?
            .set_password(secret)
            .map_err(|err| format!("write session credential: {err}"))
    }

    fn delete_secret(&self) -> Result<(), String> {
        match self.entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(format!("delete session credential: {err}")),
        }
    }
}

pub fn save_stored_session(
    store: &dyn SessionCredentialStore,
    session: &StoredSession,
) -> Result<(), String> {
    if !session.is_well_formed() {
        return Err("refusing to store an incomplete ERP session".to_owned());
    }
    let serialized = serde_json::to_string(session)
        .map_err(|err| format!("serialize session credential: {err}"))?;
    store.write_secret(&serialized)
}

pub fn load_stored_session(
    store: &dyn SessionCredentialStore,
) -> Result<Option<StoredSession>, String> {
    let Some(secret) = store.read_secret()? else {
        return Ok(None);
    };
    let session: StoredSession =
        serde_json::from_str(&secret).map_err(|err| format!("parse session credential: {err}"))?;
    if !session.is_well_formed() {
        return Err("stored ERP session is incomplete or unsupported".to_owned());
    }
    Ok(Some(session))
}

pub fn delete_stored_session(store: &dyn SessionCredentialStore) -> Result<(), String> {
    store.delete_secret()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvAuthConfig {
    pub server_url: Option<String>,
    pub username: Option<String>,
    pub has_password: bool,
}

impl EnvAuthConfig {
    pub fn has_complete_credentials(&self) -> bool {
        self.username
            .as_deref()
            .map(str::trim)
            .is_some_and(|user| !user.is_empty())
            && self.has_password
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartupAuthDecision {
    AutomationLogin,
    ValidateStoredSession {
        session: StoredSession,
    },
    ShowLogin {
        server_url: String,
        username: String,
        redirect_to: String,
    },
}

pub fn decide_startup_auth(
    env_auth: &EnvAuthConfig,
    stored_session: Option<StoredSession>,
    redirect_to: &str,
) -> StartupAuthDecision {
    if env_auth.has_complete_credentials() {
        return StartupAuthDecision::AutomationLogin;
    }
    if let Some(session) = stored_session.filter(|session| {
        session.is_well_formed()
            && env_auth
                .server_url
                .as_ref()
                .is_none_or(|server| session.server_url == server.trim().trim_end_matches('/'))
            && env_auth
                .username
                .as_ref()
                .is_none_or(|user| user.trim() == session.username)
    }) {
        return StartupAuthDecision::ValidateStoredSession { session };
    }
    StartupAuthDecision::ShowLogin {
        server_url: env_auth.server_url.clone().unwrap_or_default(),
        username: env_auth.username.clone().unwrap_or_default(),
        redirect_to: redirect_to.to_owned(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionValidation {
    Valid { user: String },
    Expired,
    Offline { message: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostValidationDecision {
    OpenRestoredRoute {
        route: String,
        user: String,
    },
    ShowLoginPrefilled {
        server_url: String,
        username: String,
        redirect_to: String,
    },
    ShowOfflineRetry {
        server_url: String,
        message: String,
    },
}

pub fn decide_after_validation(
    validation: SessionValidation,
    session: &StoredSession,
    redirect_to: &str,
) -> PostValidationDecision {
    match validation {
        SessionValidation::Valid { user } if user == session.username => {
            PostValidationDecision::OpenRestoredRoute {
                route: redirect_to.to_owned(),
                user,
            }
        }
        SessionValidation::Valid { .. } | SessionValidation::Expired => {
            PostValidationDecision::ShowLoginPrefilled {
                server_url: session.server_url.clone(),
                username: session.username.clone(),
                redirect_to: redirect_to.to_owned(),
            }
        }
        SessionValidation::Offline { message } => PostValidationDecision::ShowOfflineRetry {
            server_url: session.server_url.clone(),
            message,
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidValidationError {
    Expired,
    Offline(String),
    Server(String),
}

pub fn validate_sid(base_url: &str, sid: &str) -> Result<String, SidValidationError> {
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|err| SidValidationError::Offline(err.to_string()))?;
    let response = client
        .get(format!(
            "{}/api/method/frappe.auth.get_logged_user",
            base_url.trim_end_matches('/')
        ))
        .header(COOKIE, format!("sid={sid}"))
        .send()
        .map_err(|err| SidValidationError::Offline(err.to_string()))?;
    let status = response.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(SidValidationError::Expired);
    }
    if !status.is_success() {
        return Err(SidValidationError::Server(format!(
            "ERP session check returned HTTP {status}"
        )));
    }
    let body = response
        .json::<Value>()
        .map_err(|_| SidValidationError::Server("Unexpected ERP session response".to_owned()))?;
    let user = body
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    if user.is_empty() {
        Err(SidValidationError::Server(
            "Missing ERP session user".to_owned(),
        ))
    } else if user.eq_ignore_ascii_case("Guest") {
        Err(SidValidationError::Expired)
    } else {
        Ok(user)
    }
}

pub fn validation_from_result(result: Result<String, SidValidationError>) -> SessionValidation {
    match result {
        Ok(user) => SessionValidation::Valid { user },
        Err(SidValidationError::Expired) => SessionValidation::Expired,
        Err(SidValidationError::Offline(message)) | Err(SidValidationError::Server(message)) => {
            SessionValidation::Offline { message }
        }
    }
}

pub fn extract_sid_from_set_cookie(value: &str) -> Option<String> {
    value
        .split(';')
        .next()?
        .trim()
        .strip_prefix("sid=")
        .map(str::trim)
        .filter(|sid| !sid.is_empty())
        .map(ToOwned::to_owned)
}

pub fn login_and_capture_session(
    base_url: &str,
    username: &str,
    password: &str,
) -> Result<StoredSession, String> {
    let base_url = base_url.trim_end_matches('/');
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|err| format!("create login client: {err}"))?;
    let response = client
        .post(format!("{base_url}/api/method/login"))
        .json(&serde_json::json!({"usr": username, "pwd": password}))
        .send()
        .map_err(|err| format!("ERP login failed: {err}"))?;
    let sid = response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(extract_sid_from_set_cookie);
    let status = response.status();
    let body = response
        .json::<Value>()
        .unwrap_or_else(|_| serde_json::json!({"error": "non-json login response"}));
    if !status.is_success() {
        return Err(format!("ERP login failed with HTTP {status}"));
    }
    let Some(sid) = sid else {
        return Err("ERP login did not return a sid cookie".to_owned());
    };
    let full_name = body
        .get("full_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let user = validate_sid(base_url, &sid)
        .map_err(|_| "ERP login did not establish an authenticated session".to_owned())?;
    Ok(StoredSession::new(base_url, user, sid, full_name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct MemoryStore {
        values: Mutex<HashMap<String, String>>,
    }

    impl MemoryStore {
        fn new() -> Self {
            Self {
                values: Mutex::new(HashMap::new()),
            }
        }
    }

    impl SessionCredentialStore for MemoryStore {
        fn read_secret(&self) -> Result<Option<String>, String> {
            Ok(self.values.lock().unwrap().get("session").cloned())
        }

        fn write_secret(&self, secret: &str) -> Result<(), String> {
            self.values
                .lock()
                .unwrap()
                .insert("session".to_owned(), secret.to_owned());
            Ok(())
        }

        fn delete_secret(&self) -> Result<(), String> {
            self.values.lock().unwrap().remove("session");
            Ok(())
        }
    }

    fn stored_session() -> StoredSession {
        StoredSession::new(
            "http://127.0.0.1:18086/",
            "Administrator",
            "test-sid",
            Some("Administrator".to_owned()),
        )
    }

    #[test]
    fn stored_session_secret_round_trips_in_credential_store() {
        let store = MemoryStore::new();
        let session = stored_session();
        save_stored_session(&store, &session).unwrap();
        assert_eq!(load_stored_session(&store).unwrap(), Some(session));
    }

    #[test]
    fn debug_redacts_sid() {
        let rendered = format!("{:?}", stored_session());
        assert!(!rendered.contains("test-sid"));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn malformed_session_is_not_saved() {
        let store = MemoryStore::new();
        let mut session = stored_session();
        session.sid.clear();
        assert!(save_stored_session(&store, &session).is_err());
        assert_eq!(load_stored_session(&store).unwrap(), None);
    }

    #[test]
    fn automation_credentials_win_over_stored_session() {
        let env = EnvAuthConfig {
            server_url: Some("http://127.0.0.1:18086".to_owned()),
            username: Some("Administrator".to_owned()),
            has_password: true,
        };
        assert_eq!(
            decide_startup_auth(&env, Some(stored_session()), "/app/sales-invoice"),
            StartupAuthDecision::AutomationLogin
        );
    }

    #[test]
    fn stored_session_is_validated_when_no_automation_credentials_exist() {
        let env = EnvAuthConfig::default();
        assert_eq!(
            decide_startup_auth(&env, Some(stored_session()), "/app/sales-invoice"),
            StartupAuthDecision::ValidateStoredSession {
                session: stored_session()
            }
        );
    }

    #[test]
    fn login_is_shown_when_neither_env_nor_session_exists() {
        let env = EnvAuthConfig {
            server_url: Some("http://127.0.0.1:18086".to_owned()),
            username: Some("Administrator".to_owned()),
            has_password: false,
        };
        assert_eq!(
            decide_startup_auth(&env, None, "/app/sales-invoice"),
            StartupAuthDecision::ShowLogin {
                server_url: "http://127.0.0.1:18086".to_owned(),
                username: "Administrator".to_owned(),
                redirect_to: "/app/sales-invoice".to_owned(),
            }
        );
    }

    #[test]
    fn ignores_saved_session_for_a_different_server() {
        let env = EnvAuthConfig {
            server_url: Some("http://other.example".to_owned()),
            ..EnvAuthConfig::default()
        };
        assert!(matches!(
            decide_startup_auth(&env, Some(stored_session()), "/app"),
            StartupAuthDecision::ShowLogin { .. }
        ));
    }

    #[test]
    fn mismatched_session_user_requires_login() {
        let result = decide_after_validation(
            SessionValidation::Valid {
                user: "Other".to_owned(),
            },
            &stored_session(),
            "/app",
        );
        assert!(matches!(
            result,
            PostValidationDecision::ShowLoginPrefilled { .. }
        ));
    }

    #[test]
    fn expired_validation_restores_login_with_redirect() {
        assert_eq!(
            decide_after_validation(
                SessionValidation::Expired,
                &stored_session(),
                "/app/sales-invoice/ACC-SINV-1"
            ),
            PostValidationDecision::ShowLoginPrefilled {
                server_url: "http://127.0.0.1:18086".to_owned(),
                username: "Administrator".to_owned(),
                redirect_to: "/app/sales-invoice/ACC-SINV-1".to_owned(),
            }
        );
    }

    #[test]
    fn valid_validation_opens_restored_route() {
        assert_eq!(
            decide_after_validation(
                SessionValidation::Valid {
                    user: "Administrator".to_owned()
                },
                &stored_session(),
                "/app/sales-invoice/ACC-SINV-1"
            ),
            PostValidationDecision::OpenRestoredRoute {
                route: "/app/sales-invoice/ACC-SINV-1".to_owned(),
                user: "Administrator".to_owned(),
            }
        );
    }

    #[test]
    fn offline_validation_uses_retry_decision() {
        assert_eq!(
            decide_after_validation(
                SessionValidation::Offline {
                    message: "connection refused".to_owned()
                },
                &stored_session(),
                "/app"
            ),
            PostValidationDecision::ShowOfflineRetry {
                server_url: "http://127.0.0.1:18086".to_owned(),
                message: "connection refused".to_owned(),
            }
        );
    }

    #[test]
    fn extracts_sid_cookie_without_attributes() {
        assert_eq!(
            extract_sid_from_set_cookie(
                "sid=abc123; Expires=Wed, 02 Dec 2026 12:00:00 GMT; HttpOnly; Path=/"
            ),
            Some("abc123".to_owned())
        );
        assert_eq!(extract_sid_from_set_cookie("system_user=yes; Path=/"), None);
    }
}
