pub mod local_state;
pub mod routes;
pub mod session;
pub mod single_instance;
pub(crate) mod desktop_ui;

pub use local_state::{
    default_state_path, load_state, load_state_or_default, save_state_atomic, DesktopState,
    WindowState, DESKTOP_STATE_SCHEMA_VERSION,
};
pub use routes::{
    frappe_slug, legacy_launch_for_route, route_from_frappe_path, route_to_frappe_path,
    LegacyRouteLaunch, navigation_target_for_route,
};
pub use session::{
    decide_after_validation, decide_startup_auth, delete_stored_session, load_stored_session,
    save_stored_session, validate_sid, EnvAuthConfig, KeyringSessionStore,
    PostValidationDecision, SessionCredentialStore, SessionValidation, StartupAuthDecision,
    StoredSession,
};
pub use single_instance::{
    acquire_single_instance, parse_launch_args, parse_route_argument, InstanceAcquisition,
    LaunchArgs, PrimaryInstance,
};
