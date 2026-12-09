use super::{active_client, dispatch_navigation_target, frappe_boolish, AppWindow, FullDeskControllers, PilotState};
use crate::frappe_core::state::slint_model;
use crate::frappe_report::{ChartSelection, DashboardItem, CARD_FUNCTIONS, CHART_TYPES};
use crate::frappe_workspace::WorkspaceNavigationTarget;
use crate::runtime::{spawn_erp, RouteGeneration};
use crate::ReportChartAxis;
use khitmee_erp::write_path::parse_link_search_results;
use serde_json::json;
use slint::ComponentHandle;
use std::{cell::RefCell, rc::Rc};

pub(super) fn bind(app: &AppWindow, state: &Rc<RefCell<PilotState>>, desk: &Rc<RefCell<FullDeskControllers>>) {
    bind_dashboard(app, state, desk);
    let axes = Rc::new(RefCell::new(Vec::<ReportChartAxis>::new()));
    app.set_chart_dialog_kinds(slint_model(CHART_TYPES.map(Into::into).to_vec()));
    app.on_edit_report_chart({
        let (app, desk, axes) = (app.as_weak(), desk.clone(), axes.clone());
        move || {
            let app = app.unwrap();
            let desk = desk.borrow();
            let (numbers, labels) = desk.report.chart_choices();
            let selection = desk.report.chart_selection();
            let label = selection.and_then(|selection| labels.iter().position(|column| column.fieldname == selection.x));
            app.set_chart_dialog_labels(slint_model(labels.iter().map(|column| column.label.as_str().into()).collect()));
            app.set_chart_dialog_numbers(slint_model(numbers.iter().map(|column| column.label.as_str().into()).collect()));
            app.set_chart_dialog_label_index(label.map_or(0, |index| index as i32));
            app.set_chart_dialog_kind_index(selection.map_or(0, |selection| selection.kind as i32));
            axes.borrow_mut().clear();
            app.set_chart_dialog_axes(slint_model(Vec::new()));
            app.set_chart_dialog_preview(Default::default());
            app.set_chart_dialog_error("".into());
            app.set_chart_dialog_open(true);
        }
    });
    app.on_change_report_chart_rows({
        let (app, axes) = (app.as_weak(), axes.clone());
        move |row| {
            let mut axes = axes.borrow_mut();
            if row < 0 {
                axes.push(ReportChartAxis { index: -1, color: "".into() });
            } else if (row as usize) < axes.len() {
                axes.remove(row as usize);
            }
            app.unwrap().set_chart_dialog_axes(slint_model(axes.clone()));
        }
    });
    app.on_edit_report_chart_axis({
        let axes = axes.clone();
        move |row, index, color| {
            if let Some(axis) = axes.borrow_mut().get_mut(row as usize) {
                *axis = ReportChartAxis { index, color };
            }
        }
    });
    app.on_apply_report_chart({
        let (app, desk) = (app.as_weak(), desk.clone());
        move |x, kind, preview| {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            let (numbers, labels) = desk.report.chart_choices();
            let selection = ChartSelection {
                kind: kind as usize,
                x: labels.get(x as usize).map(|column| column.fieldname.clone()).unwrap_or_default(),
                axes: axes.borrow().iter().filter_map(|axis| {
                    numbers.get(axis.index as usize).map(|column| (column.fieldname.clone(), axis.color.to_string()))
                }).collect(),
            };
            match desk.report.select_chart(selection, preview) {
                Some(plot) if preview => {
                    app.set_chart_dialog_error("".into());
                    app.set_chart_dialog_preview(plot);
                }
                Some(plot) => {
                    app.set_report_chart(plot);
                    app.set_report_has_dashboard_chart(true);
                    app.set_chart_dialog_open(false);
                }
                None => app.set_chart_dialog_error("Please select X and Y fields".into()),
            }
        }
    });
}

fn bind_dashboard(app: &AppWindow, state: &Rc<RefCell<PilotState>>, desk: &Rc<RefCell<FullDeskControllers>>) {
    let lookups = RouteGeneration::default();
    app.set_report_dashboard_functions(slint_model(CARD_FUNCTIONS.map(Into::into).to_vec()));
    app.on_open_report_dashboard({
        let (app, desk, lookups) = (app.as_weak(), desk.clone(), lookups.clone());
        move |card| {
            let app = app.unwrap();
            lookups.bump();
            app.set_report_dashboard_choices(slint_model(Vec::new()));
            let desk = desk.borrow();
            app.set_chart_dialog_numbers(slint_model(desk.report.chart_choices().0.iter()
                .map(|column| column.label.as_str().into()).collect()));
            app.set_report_dashboard_error("".into());
            app.set_report_dashboard_dialog(if card { "Card" } else { "Chart" }.into());
            app.invoke_search_report_dashboard("".into());
        }
    });
    app.on_search_report_dashboard({
        let (app, state, desk) = (app.as_weak(), state.clone(), desk.clone());
        move |query| {
            let mut state = state.borrow_mut();
            let Some(client) = active_client(&mut state, &desk.borrow()) else { return; };
            let boot = state.frappe_boot.as_ref();
            let standard = boot.is_some_and(|boot| frappe_boolish(boot.get("developer_mode")));
            let limit = boot.and_then(|boot| boot.pointer("/sysdefaults/link_field_results_limit"))
                .and_then(|limit| limit.as_u64().or_else(|| limit.as_str()?.parse().ok()))
                .filter(|&limit| limit > 0).unwrap_or(10);
            let generation = lookups.clone();
            let token = generation.bump();
            spawn_erp(app.clone(), move || {
                let method = "frappe.desk.search.search_link";
                let filters = r#"{"is_standard":0}"#;
                if query.is_empty() {
                    let limit = limit.to_string();
                    let mut args = vec![("txt", ""), ("doctype", "Dashboard"), ("reference_doctype", ""),
                        ("page_length", limit.as_str()), ("link_fieldname", "dashboard")];
                    if !standard { args.push(("filters", filters)); }
                    client.get_method(method, &args)
                } else {
                    let mut args = json!({"txt": query.as_str(), "doctype": "Dashboard", "reference_doctype": "",
                        "page_length": limit, "link_fieldname": "dashboard"});
                    if !standard { args["filters"] = json!(filters); }
                    client.post_method(method, &args)
                }
            }, move |app, result| {
                if !generation.is_current(token) || app.get_report_dashboard_dialog().is_empty() { return; }
                match result {
                    Ok(payload) => app.set_report_dashboard_choices(slint_model(std::iter::once("".into())
                        .chain(parse_link_search_results(&payload).into_iter().map(|option| option.value.into())).collect())),
                    Err(error) => app.set_report_dashboard_error(error.to_string().into()),
                }
            });
        }
    });
    app.on_save_report_dashboard({
        let (app, state, desk) = (app.as_weak(), state.clone(), desk.clone());
        move |name, dashboard, field, operation| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let desk = desk.borrow();
            let Some(client) = active_client(&mut state, &desk) else { return; };
            let item = if app.get_report_dashboard_dialog() == "Card" {
                let (numbers, _) = desk.report.chart_choices();
                let Some(column) = numbers.get(field as usize).copied() else {
                    app.set_report_dashboard_error("Please select a field".into());
                    return;
                };
                DashboardItem::Card { field: &column.fieldname, function: &operation }
            } else { DashboardItem::Chart };
            let standard = state.frappe_boot.as_ref().and_then(|boot| boot.get("developer_mode"));
            let Some(command) = desk.report.dashboard_command(item, name.trim(), &dashboard, standard) else { return; };
            app.set_report_dashboard_dialog("".into());
            let route = desk.router.current().clone();
            spawn_erp(app.as_weak(), move || command.execute(&client), move |app, result| {
                super::with_desk_state(|_, desk| {
                    if desk.router.current() != &route { return; }
                    let (title, message, link) = match result {
                        Ok((title, message)) => (title, message, dashboard),
                        Err(message) => ("Error".into(), message, "".into()),
                    };
                    app.set_frappe_message_title(title.into());
                    app.set_frappe_message_text(message.into());
                    app.set_report_dashboard_link(link);
                    app.set_frappe_message_open(true);
                });
            });
        }
    });
    app.on_go_to_report_dashboard({
        let (app, state, desk) = (app.as_weak(), state.clone(), desk.clone());
        move |dashboard| dispatch_navigation_target(&app.unwrap(), &mut state.borrow_mut(), &mut desk.borrow_mut(),
            WorkspaceNavigationTarget::Dashboard { dashboard_name: dashboard.to_string() })
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::desktop_test_support::{DeskReply, DeskServer};
    use crate::frappe_report::ReportController;
    use khitmee_erp::ErpClient;
    use serde_json::Value;
    use serde_json::json;
    use slint::Model;

    #[test]
    fn set_chart_previews_and_applies_selected_fields_without_an_rpc() {
        let server = DeskServer::new(|request| match request.route.as_str() {
            "POST /api/method/frappe.desk.query_report.run" => DeskReply::json(json!({"message": {
                "columns": ["Region", "Units:Int", "Revenue:Currency"],
                "result": [["East", 2, 5], ["West", 3, "8"], ["Total", 5, 13]], "add_total_row": 1
            }})),
            _ => DeskReply::json(json!({"message": "Logged In"})),
        });
        let client = ErpClient::login(&server.url, "Fixture", "fixture").unwrap();
        let mut report = ReportController::new("USD");
        report.state_mut().report_name = "Sales by Region".into();
        report.run_active_report(&client, true).unwrap();
        let selection = ChartSelection { kind: 1, x: "region".into(), axes: vec![
            ("revenue".into(), "#884422".into()), ("units".into(), String::new()),
        ] };
        let preview = report.select_chart(selection.clone(), true).unwrap();
        assert_eq!(preview.kind, "Line");
        assert_eq!(report.chart_plot().kind, "");
        report.select_chart(selection, false).unwrap();
        let plot = report.chart_plot();
        assert_eq!(plot.title, "Sales by Region: Revenue vs Region");
        assert_eq!(plot.labels.iter().collect::<Vec<_>>(), ["East", "West"]);
        assert_eq!(plot.series.iter().collect::<Vec<_>>(), ["Revenue", "Units"]);
        assert_eq!(plot.samples.row_data(1).unwrap().value, "8");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].route, "POST /api/method/frappe.desk.query_report.run");
        assert_eq!(serde_json::from_str::<Value>(&requests[1].body).unwrap(), json!({
            "report_name": "Sales by Region", "filters": {}, "ignore_prepared_report": true, "are_default_filters": false
        }));
    }

    #[test]
    fn report_dashboard_chart_and_card_send_desk_arguments() {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": null})));
        let client = ErpClient::login(&server.url, "Fixture", "fixture").unwrap();
        let mut report = ReportController::new("USD");
        report.apply_report_result(khitmee_erp::report::parse_query_report_response("Sales", &json!({
            "columns": ["Region", "Units:Int"], "result": [["East", 7]], "chart": {
                "type": "bar", "color": "#336699", "barOptions": {"stacked": 1},
                "data": {"labels": ["East"], "datasets": [{"values": [7]}]}
            }
        })));
        let (title, message) = report.dashboard_command(DashboardItem::Chart, "", "Operations", Some(&json!(0)))
            .unwrap().execute(&client).unwrap();
        assert_eq!(title, "New Dashboard Chart Created");
        assert_eq!(message, "New Dashboard Chart Sales added to Dashboard Operations");
        let selection = ChartSelection { kind: 1, x: "region".into(), axes: vec![("units".into(), "#884422".into())] };
        report.select_chart(selection, true).unwrap();
        report.dashboard_command(DashboardItem::Chart, "", "", None).unwrap().execute(&client).unwrap();
        let (_, message) = report.dashboard_command(DashboardItem::Card { field: "units", function: "Maximum" },
            "", "Operations", Some(&json!(1))).unwrap().execute(&client).unwrap();
        assert_eq!(message, "New Number Card Maximum of Units added to Dashboard Operations");
        let requests = server.requests.lock().unwrap();
        let assert_write = |index: usize, path: &str, args: Value| {
            assert_eq!(requests[index].route, format!("POST /api/method/{path}"));
            assert_eq!(serde_json::from_str::<Value>(&requests[index].body).unwrap(), json!({"args": args}));
        };
        let chart = "frappe.desk.doctype.dashboard_chart.dashboard_chart.create_report_chart";
        assert_write(1, chart, json!({"dashboard": "Operations", "chart_type": "Report", "report_name": "Sales",
            "type": "Bar", "color": "#336699", "filters_json": "{}", "set_standard": 0,
            "chart_name": "Sales", "use_report_chart": 1, "custom_options": {"type": "bar", "color": "#336699",
                "barOptions": {"stacked": 1}, "axisOptions": {"shortenYAxisNumbers": 1}, "height": 280}}));
        assert_write(2, chart, json!({"dashboard": null, "chart_type": "Report", "report_name": "Sales",
            "type": "Line", "filters_json": "{}", "chart_name": "Sales: Region vs Units", "use_report_chart": 0,
            "x_field": "region", "y_axis": [{"y_field": "units", "color": "#884422"}], "custom_options": {
                "chart_type": "Line", "x_field": "region", "y_fields": ["units"], "colors": ["#884422"],
                "y_axis_fields": [{"idx": 1, "__islocal": true, "y_field": "units", "color": "#884422"} ]}}));
        assert_write(3, "frappe.desk.doctype.number_card.number_card.create_report_number_card",
            json!({"dashboard": "Operations", "type": "Report", "report_name": "Sales", "filters_json": "{}",
                "set_standard": 1, "report_field": "units", "report_function": "Maximum", "label": "Maximum of Units"}));
    }
}
