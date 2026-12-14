use super::{ReportController, ReportMode};
use khitmee_erp::report::{ReportChart, ReportChartDataset, ReportColumn, ReportResult};
use serde_json::Value;

pub(crate) const CHART_TYPES: [&str; 5] = ["Bar", "Line", "Percentage", "Pie", "Donut"];

#[derive(Clone, Debug, Default)]
pub(crate) struct ChartSelection {
    pub(crate) kind: usize,
    pub(crate) x: String,
    pub(crate) axes: Vec<(String, String)>,
}

impl ChartSelection {
    pub(super) fn chart(&self, result: &ReportResult) -> Option<ReportChart> {
        let (numbers, labels) = chart_columns(result);
        let x = labels.iter().find(|(_, column)| column.fieldname == self.x)?.0;
        let rows = result.rows.iter().take(result.rows.len().saturating_sub(usize::from(result.add_total_row)));
        let datasets: Vec<_> = self.axes.iter().filter_map(|(field, _)| {
            let (index, column) = numbers.iter().find(|(_, column)| column.fieldname == *field)?;
            Some(ReportChartDataset {
                name: column.label.clone(),
                values: rows.clone().map(|row| match row.values.get(*index).unwrap_or(&Value::Null) {
                    Value::Bool(value) => f64::from(u8::from(*value)),
                    Value::String(value) => value.trim().parse().unwrap_or_default(),
                    value => value.as_f64().unwrap_or_default(),
                }).collect(),
            })
        }).collect();
        if datasets.is_empty() { return None; }
        Some(ReportChart {
            chart_type: CHART_TYPES.get(self.kind)?.to_ascii_lowercase(),
            labels: rows.map(|row| match row.values.get(x).unwrap_or(&Value::Null) {
                Value::String(text) => text.clone(),
                Value::Null => String::new(),
                value => value.to_string(),
            }).collect(),
            title: format!("{}: {} vs {}", result.report_name, datasets[0].name, result.columns[x].label),
            colors: self.axes.iter().filter(|(field, _)| numbers.iter().any(|(_, column)| column.fieldname == *field))
                .map(|(_, color)| color.clone()).collect(),
            options: Default::default(),
            datasets,
        })
    }
}

fn chart_columns(result: &ReportResult) -> (Vec<(usize, &ReportColumn)>, Vec<(usize, &ReportColumn)>) {
    let Some(first) = result.rows.first() else { return Default::default(); };
    result.columns.iter().enumerate().partition(|(index, _)| first.values.get(*index).is_some_and(Value::is_number))
}

impl ReportController {
    pub(crate) fn chart_choices(&self) -> (Vec<&ReportColumn>, Vec<&ReportColumn>) {
        let Some(result) = self.state.result.as_ref().filter(|_| matches!(self.state.mode, ReportMode::QueryOrScript)) else {
            return Default::default();
        };
        let (numbers, labels) = chart_columns(result);
        (numbers.into_iter().map(|(_, column)| column).collect(), labels.into_iter().map(|(_, column)| column).collect())
    }

    pub(crate) fn chart_selection(&self) -> Option<&ChartSelection> {
        self.chart_selection.as_ref()
    }

    pub(crate) fn select_chart(&mut self, selection: ChartSelection, preview: bool) -> Option<crate::ReportChartPlot> {
        let result = self.state.result.as_mut()?;
        let chart = selection.chart(result)?;
        let mut plot = super::chart::project(&chart);
        self.chart_selection = Some(selection);
        if preview { plot.title = "".into(); } else { result.chart = Some(chart); }
        Some(plot)
    }
}
