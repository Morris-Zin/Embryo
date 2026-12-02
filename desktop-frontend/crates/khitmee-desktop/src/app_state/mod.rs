pub mod local_state;

pub use local_state::{
    default_state_path, load_state, load_state_or_default, save_state_atomic, DesktopState,
    WindowState, DESKTOP_STATE_SCHEMA_VERSION,
};
