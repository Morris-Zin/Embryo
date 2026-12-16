use super::desktop_test_support::{render_headless_frame, run_ui, visible_element};
use super::*;
use slint::SharedString;

fn report_filter(
    fieldname: &str,
    label: &str,
    fieldtype: &str,
    options: &[&str],
    link_picker: bool,
) -> ReportFilterItem {
    ReportFilterItem {
        fieldname: fieldname.into(),
        label: label.into(),
        fieldtype: fieldtype.into(),
        value: "".into(),
        checked: false,
        mandatory: false,
        options_text: options.join("\n").into(),
        options: slint_model(
            options
                .iter()
                .map(|option| SharedString::from(*option))
                .collect(),
        ),
        selected_index: if options.is_empty() { -1 } else { 0 },
        link_picker,
    }
}

fn control_fill_pixels(app: &AppWindow, label: &str, width: u32, height: u32) -> (slint::Rgb8Pixel, slint::Rgb8Pixel) {
    let element =
        visible_element(app, label).unwrap_or_else(|| panic!("missing visible filter {label}"));
    let origin = element.absolute_position();
    let size = element.size();
    app.window().request_redraw();
    let pixels = render_headless_frame(width, height);
    let x = (origin.x + size.width * 0.72).round().clamp(0.0, width as f32 - 1.0) as u32;
    let edge_y = (origin.y + 1.0).round().clamp(0.0, height as f32 - 1.0) as u32;
    let middle_y = (origin.y + size.height / 2.0).round().clamp(0.0, height as f32 - 1.0) as u32;
    (
        pixels[(edge_y * width + x) as usize],
        pixels[(middle_y * width + x) as usize],
    )
}

fn assert_flat_grey(pixel: slint::Rgb8Pixel, label: &str) {
    assert!(
        (235..=248).contains(&pixel.r) && pixel.r == pixel.g && pixel.g == pixel.b,
        "{label} should use the flat grey Desk form-control fill, got #{:02x}{:02x}{:02x}",
        pixel.r,
        pixel.g,
        pixel.b
    );
}

fn dark_decoration_pixels(app: &AppWindow, label: &str, width: u32, height: u32) -> usize {
    let element =
        visible_element(app, label).unwrap_or_else(|| panic!("missing visible filter {label}"));
    let origin = element.absolute_position();
    let size = element.size();
    app.window().request_redraw();
    let pixels = render_headless_frame(width, height);
    let x0 = (origin.x + size.width - 24.0).round().max(0.0) as u32;
    let x1 = (origin.x + size.width - 4.0).round().max(0.0) as u32;
    let y0 = (origin.y + 4.0).round().max(0.0) as u32;
    let y1 = (origin.y + size.height - 4.0).round().max(0.0) as u32;
    let mut dark = 0;
    for y in y0.min(height)..y1.min(height) {
        for x in x0.min(width)..x1.min(width) {
            let px = pixels[(y * width + x) as usize];
            if px.r < 150 && px.g < 150 && px.b < 150 {
                dark += 1;
            }
        }
    }
    dark
}

#[test]
fn query_report_filters_omit_decorative_control_icons() {
    run_ui(|_events| {
        let app = AppWindow::new().unwrap();
        const WIDTH: u32 = 1440;
        const HEIGHT: u32 = 1000;
        app.window()
            .set_size(slint::LogicalSize::new(WIDTH as f32, HEIGHT as f32));
        app.set_current_screen(10);
        app.set_report_name("General Ledger".into());
        app.set_report_filters(slint_model(vec![
            report_filter("company", "Company", "Link", &[], true),
            report_filter("from_date", "From Date", "Date", &[], false),
            report_filter("account_type", "Account Type", "Select", &["Asset"], false),
        ]));
        app.show().unwrap();

        assert_eq!(dark_decoration_pixels(&app, "Company", WIDTH, HEIGHT), 0);
        assert_eq!(dark_decoration_pixels(&app, "From Date", WIDTH, HEIGHT), 0);
        assert_eq!(
            dark_decoration_pixels(&app, "Account Type", WIDTH, HEIGHT),
            0
        );
        assert!(visible_element(&app, "Choose From Date").is_none());
    });
}

#[test]
fn query_report_filters_use_flat_grey_form_control_fill_without_outline() {
    run_ui(|_events| {
        let app = AppWindow::new().unwrap();
        const WIDTH: u32 = 1440;
        const HEIGHT: u32 = 1000;
        app.window()
            .set_size(slint::LogicalSize::new(WIDTH as f32, HEIGHT as f32));
        app.set_current_screen(10);
        app.set_report_name("General Ledger".into());
        app.set_report_filters(slint_model(vec![
            report_filter("company", "Company", "Link", &[], true),
            report_filter("from_date", "From Date", "Date", &[], false),
            report_filter("account_type", "Account Type", "Select", &["Asset"], false),
        ]));
        app.show().unwrap();

        for label in ["Company", "From Date", "Account Type"] {
            let (edge, middle) = control_fill_pixels(&app, label, WIDTH, HEIGHT);
            assert_flat_grey(edge, label);
            assert_flat_grey(middle, label);
        }
    });
}
