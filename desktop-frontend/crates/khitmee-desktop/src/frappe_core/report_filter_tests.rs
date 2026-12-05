use super::desktop_test_support::*;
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
        options: slint_model(options.iter().map(|option| SharedString::from(*option)).collect()),
        selected_index: if options.is_empty() { -1 } else { 0 },
        link_picker,
    }
}

#[test]
fn query_report_filters_use_the_flat_form_field_language() {
    run_ui(|_events| {
        let app = AppWindow::new().unwrap();
        app.window().set_size(slint::LogicalSize::new(1440.0, 1000.0));
        app.set_current_screen(10);
        app.set_report_name("General Ledger".into());
        app.set_report_filters(slint_model(vec![
            report_filter("company", "Company", "Link", &[], true),
            report_filter("from_date", "From Date", "Date", &[], false),
            report_filter("account_type", "Account Type", "Select", &["Asset"], false),
        ]));
        app.show().unwrap();

        let company = visible_element(&app, "Company").expect("visible Company filter");
        assert_eq!(company.type_name(), Some(SharedString::from("FormLineInput")));
        assert_eq!(
            company.testable_property_value("test-border-width"),
            Some(SharedString::from("0"))
        );
        assert_eq!(
            company.testable_property_value("test-background"),
            Some(SharedString::from("#f3f3f3ff"))
        );

        let from_date = visible_element(&app, "From Date").expect("visible From Date filter");
        assert_eq!(from_date.type_name(), Some(SharedString::from("FormLineInput")));

        let account_type = visible_element(&app, "Account Type").expect("visible Account Type filter");
        assert_eq!(
            account_type.testable_property_value("desk-field"),
            Some(SharedString::from("true"))
        );

        assert!(visible_element(&app, "Choose date").is_none());
        assert!(visible_element(&app, "Choose Company").is_none());
    });
}
