use crate::frappe_core::state::slint_model;
use crate::{ReportChartPlot, ReportChartSample};
use khitmee_erp::report::ReportChart;

pub(super) fn project(chart: &ReportChart) -> ReportChartPlot {
    let slots = chart.labels.len();
    let pie = matches!(chart.chart_type.as_str(), "pie" | "donut" | "percentage");
    let kind = match chart.chart_type.as_str() {
        "pie" => "Pie",
        "donut" => "Donut",
        "percentage" => "Percentage",
        "line" => "Line",
        _ => "Bar",
    };
    let (low, high) = chart.datasets.iter().flat_map(|series| series.values.iter().take(slots))
        .fold((0.0_f64, 0.0_f64), |(low, high), &value| (low.min(value), high.max(value)));
    let range = if high > low { high - low } else { 1.0 };
    let percentage;
    let datasets = if kind == "Percentage" {
        let mut values = vec![0.0; slots];
        for dataset in &chart.datasets {
            for (sum, value) in values.iter_mut().zip(&dataset.values) { *sum += value; }
        }
        percentage = [khitmee_erp::report::ReportChartDataset { name: String::new(), values }];
        &percentage[..]
    } else { &chart.datasets };
    let total = if pie {
        datasets[0].values.iter().take(slots).map(|value| value.max(0.0)).sum()
    } else { 0.0 };
    let mut samples = Vec::new();
    let mut series = Vec::new();
    for (index, dataset) in datasets.iter().enumerate().take(if pie { 1 } else { usize::MAX }) {
        let mut angle = 0.0;
        let mut previous_ratio = 0.0;
        let name = if dataset.name.is_empty() { format!("Series {}", index + 1) } else { dataset.name.clone() };
        for (slot, (label, value)) in chart.labels.iter().zip(&dataset.values).enumerate() {
            let ratio = (value - low) / range;
            let end = if total > 0.0 { (angle + value.max(0.0) / total).min(1.0) } else { 0.0 };
            samples.push(ReportChartSample {
                slot: slot as i32,
                series: index as i32,
                label: label.as_str().into(),
                value: short_number(*value).into(),
                detail: format!("{label} · {name} · {value}").into(),
                ratio: ratio as f32,
                previous_ratio,
                start: angle as f32,
                end: end as f32,
            });
            angle = end;
            previous_ratio = ratio as f32;
        }
        series.push(name.into());
    }
    let ticks = (0..=4).map(|index| short_number(low + range * index as f64 / 4.0).into()).collect();
    ReportChartPlot {
        kind: kind.into(),
        title: chart.title.as_str().into(),
        colors: slint_model(chart.colors.iter().map(|color| {
            color.strip_prefix('#').filter(|hex| hex.len() == 6)
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .map(|rgb| slint::Color::from_argb_encoded(0xff00_0000 | rgb))
                .unwrap_or_default()
        }).collect()),
        zero: (-low / range) as f32,
        ticks: slint_model(ticks),
        labels: slint_model(chart.labels.iter().map(|label| label.as_str().into()).collect()),
        samples: slint_model(samples),
        series: slint_model(series),
    }
}

fn short_number(value: f64) -> String {
    let (scale, suffix) = match value.abs() {
        value if value >= 1e9 => (1e9, "B"),
        value if value >= 1e6 => (1e6, "M"),
        value if value >= 1e3 => (1e3, "K"),
        _ => (1.0, ""),
    };
    let text = format!("{:.2}", value / scale);
    format!("{}{suffix}", text.trim_end_matches('0').trim_end_matches('.'))
}
