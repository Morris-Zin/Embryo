fn main() -> Result<(), slint::PlatformError> {
    let primary_instance = crate::app_state::acquire_single_instance(None)?;
    let desktop_state_path = crate::app_state::default_state_path();
    let persisted_state = crate::app_state::load_state(&desktop_state_path).ok();
    Ok(())
}
