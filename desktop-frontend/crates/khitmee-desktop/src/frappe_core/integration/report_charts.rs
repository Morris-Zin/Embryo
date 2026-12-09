use super::{AppWindow, FullDeskControllers};
use crate::frappe_core::state::slint_model;
use crate::frappe_report::{ChartSelection, CHART_TYPES};
use crate::ReportChartAxis;
use slint::ComponentHandle;
use std::{cell::RefCell, rc::Rc};

pub(super) fn bind(app: &AppWindow, desk: &Rc<RefCell<FullDeskControllers>>) {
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
                    app.set_chart_dialog_open(false);
                }
                None => app.set_chart_dialog_error("Please select X and Y fields".into()),
            }
        }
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
}
