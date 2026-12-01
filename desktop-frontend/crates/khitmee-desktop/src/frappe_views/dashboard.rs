use khitmee_erp::views::{
    DashboardChartData, DashboardChartMeta, NumberCardMeta, NumberCardResult,
};
use khitmee_erp::ErpClient;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NumberCardViewModel {
    pub name: String,
    pub label: String,
    pub value: String,
    pub subtitle: String,
    pub trend: String,
    pub trend_positive: bool,
    pub accent_index: i32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChartPointViewModel {
    pub label: String,
    pub value: f64,
    pub value_text: String,
    pub ratio: f32,
    pub color_index: i32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChartCardViewModel {
    pub name: String,
    pub title: String,
    pub chart_type: String,
    pub subtitle: String,
    pub total_text: String,
    pub points: Vec<ChartPointViewModel>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DashboardViewState {
    pub doctype: String,
    pub number_cards: Vec<NumberCardViewModel>,
    pub chart_cards: Vec<ChartCardViewModel>,
    pub status_message: String,
    pub loading: bool,
}

impl DashboardViewState {
    pub fn load_from_erp(client: &ErpClient, doctype: &str) -> Result<Self, String> {
        let card_metas = client
            .number_cards_for_doctype(doctype)
            .map_err(|err| format!("Failed to load number cards for {doctype}: {err}"))?;
        let mut number_cards = Vec::with_capacity(card_metas.len());
        for (idx, meta) in card_metas.iter().enumerate() {
            let result = client
                .number_card_get_result(&meta.raw, None)
                .unwrap_or(NumberCardResult {
                    value: 0.0,
                    formatted_value: "0".to_owned(),
                    fieldtype: "Int".to_owned(),
                    stats_time_interval: None,
                });
            number_cards.push(build_number_card_vm(meta, &result, idx));
        }

        let chart_metas = client
            .dashboard_charts_for_doctype(doctype)
            .map_err(|err| format!("Failed to load dashboard charts for {doctype}: {err}"))?;
        let mut chart_cards = Vec::with_capacity(chart_metas.len());
        for meta in &chart_metas {
            if let Ok(data) = client.dashboard_chart_get(&meta.name, &meta.chart_type, None, false) {
                chart_cards.push(build_chart_card_vm(meta, &data));
            }
        }

        let status_message = if number_cards.is_empty() && chart_cards.is_empty() {
            format!("No dashboard cards or charts configured for {doctype}.")
        } else {
            String::new()
        };

        Ok(Self {
            doctype: doctype.to_owned(),
            number_cards,
            chart_cards,
            status_message,
            loading: false,
        })
    }
}

pub fn build_number_card_vm(
    meta: &NumberCardMeta,
    result: &NumberCardResult,
    index: usize,
) -> NumberCardViewModel {
    let subtitle = result
        .stats_time_interval
        .clone()
        .unwrap_or_else(|| format!("{} · {}", meta.function, meta.document_type));
    NumberCardViewModel {
        name: meta.name.clone(),
        label: meta.label.clone(),
        value: result.formatted_value.clone(),
        subtitle,
        trend: String::new(),
        trend_positive: result.value >= 0.0,
        accent_index: (index % 6) as i32,
    }
}

pub fn build_chart_card_vm(
    meta: &DashboardChartMeta,
    data: &DashboardChartData,
) -> ChartCardViewModel {
    let normalized_type = normalize_chart_type(&data.chart_type);
    let first_series = data.datasets.first();
    let values: &[f64] = first_series.map(|s| s.values.as_slice()).unwrap_or(&[]);
    let point_count = data.labels.len().max(values.len()).min(12);

    let max_val = values
        .iter()
        .take(point_count)
        .copied()
        .map(f64::abs)
        .fold(0.0_f64, f64::max);
    let sum_val: f64 = values.iter().take(point_count).copied().sum();
    let is_proportional = matches!(normalized_type.as_str(), "Donut" | "Pie" | "Percentage");

    let mut points = Vec::with_capacity(point_count);
    for idx in 0..point_count {
        let label = data
            .labels
            .get(idx)
            .cloned()
            .unwrap_or_else(|| format!("#{}", idx + 1));
        let value = values.get(idx).copied().unwrap_or(0.0);
        let ratio = if is_proportional {
            let denom = values
                .iter()
                .take(point_count)
                .map(|v| v.max(0.0))
                .sum::<f64>();
            if denom > 0.0 {
                (value.max(0.0) / denom) as f32
            } else {
                0.0
            }
        } else if max_val > 0.0 {
            (value.abs() / max_val) as f32
        } else {
            0.0
        };
        points.push(ChartPointViewModel {
            label,
            value,
            value_text: format_chart_number(value),
            ratio: ratio.clamp(0.0, 1.0),
            color_index: (idx % 6) as i32,
        });
    }

    let subtitle = first_series
        .map(|s| s.name.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| meta.document_type.clone());

    ChartCardViewModel {
        name: meta.name.clone(),
        title: meta.chart_name.clone(),
        chart_type: normalized_type,
        subtitle,
        total_text: if point_count > 0 {
            format_chart_number(sum_val)
        } else {
            String::new()
        },
        points,
    }
}

pub fn normalize_chart_type(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "line" => "Line".to_owned(),
        "donut" => "Donut".to_owned(),
        "pie" => "Pie".to_owned(),
        "percentage" => "Percentage".to_owned(),
        _ => "Bar".to_owned(),
    }
}

pub fn format_chart_number(value: f64) -> String {
    let abs = value.abs();
    if abs >= 1_000_000.0 {
        format!("{:.1}M", value / 1_000_000.0)
    } else if abs >= 10_000.0 {
        format!("{:.1}k", value / 1_000.0)
    } else if (value - value.round()).abs() < 1e-6 {
        format!("{}", value.round() as i64)
    } else {
        format!("{value:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use khitmee_erp::views::DashboardChartSeries;
    use serde_json::json;

    #[test]
    fn normalizes_bar_and_donut_chart_points() {
        let meta = DashboardChartMeta {
            name: "Revenue".to_owned(),
            chart_name: "Monthly Revenue".to_owned(),
            chart_type: "Bar".to_owned(),
            document_type: "Sales Invoice".to_owned(),
            color: None,
        };
        let data = DashboardChartData {
            chart_name: "Monthly Revenue".to_owned(),
            chart_type: "Bar".to_owned(),
            labels: vec!["Oct".to_owned(), "Nov".to_owned(), "Dec".to_owned()],
            datasets: vec![DashboardChartSeries {
                name: "Net Total".to_owned(),
                values: vec![500.0, 1000.0, 250.0],
                chart_type: Some("bar".to_owned()),
            }],
            y_markers: vec![],
        };
        let vm = build_chart_card_vm(&meta, &data);
        assert_eq!(vm.chart_type, "Bar");
        assert_eq!(vm.points.len(), 3);
        assert!((vm.points[0].ratio - 0.5).abs() < 1e-4);
        assert!((vm.points[1].ratio - 1.0).abs() < 1e-4);
        assert!((vm.points[2].ratio - 0.25).abs() < 1e-4);
        assert_eq!(vm.total_text, "1750");

        let donut_data = DashboardChartData {
            chart_type: "Donut".to_owned(),
            ..data
        };
        let donut_vm = build_chart_card_vm(&meta, &donut_data);
        assert_eq!(donut_vm.chart_type, "Donut");
        let ratio_sum: f32 = donut_vm.points.iter().map(|p| p.ratio).sum();
        assert!((ratio_sum - 1.0).abs() < 1e-4);
    }

    #[test]
    fn builds_number_card_view_model() {
        let meta = NumberCardMeta {
            name: "Total Orders".to_owned(),
            label: "Open Orders".to_owned(),
            document_type: "Sales Order".to_owned(),
            function: "Count".to_owned(),
            color: None,
            raw: json!({"name": "Total Orders"}),
        };
        let result = NumberCardResult {
            value: 18.0,
            formatted_value: "18".to_owned(),
            fieldtype: "Int".to_owned(),
            stats_time_interval: Some("Weekly".to_owned()),
        };
        let vm = build_number_card_vm(&meta, &result, 7);
        assert_eq!(vm.label, "Open Orders");
        assert_eq!(vm.value, "18");
        assert_eq!(vm.subtitle, "Weekly");
        assert_eq!(vm.accent_index, 1);
    }
}
