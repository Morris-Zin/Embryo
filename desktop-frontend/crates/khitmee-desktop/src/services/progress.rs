use crate::{AppWindow, Theme};
use slint::ComponentHandle;

pub(in crate::runtime) fn start(app: &AppWindow) {
    let theme = app.global::<Theme>();
    theme.set_erp_requests_in_flight(theme.get_erp_requests_in_flight() + 1);
}

pub(in crate::runtime) fn finish(app: &AppWindow) {
    let theme = app.global::<Theme>();
    let pending = theme.get_erp_requests_in_flight();
    debug_assert!(pending > 0, "ERP request completion without a start");
    theme.set_erp_requests_in_flight((pending - 1).max(0));
}
