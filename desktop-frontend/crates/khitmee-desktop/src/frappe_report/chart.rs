use crate::frappe_core::state::slint_model;
use crate::{ReportChartPlot, ReportChartSample};
use khitmee_erp::report::ReportChart;

pub(crate) fn project(chart: &ReportChart) -> ReportChartPlot {
    project_formatted(chart, short_number, short_number, |value| value.to_string())
}

pub(crate) fn project_formatted(
    chart: &ReportChart,
    axis: impl Fn(f64) -> String,
    value: impl Fn(f64) -> String,
    detail: impl Fn(f64) -> String,
) -> ReportChartPlot {
    let slots = chart.labels.len();
    let kind = match chart.chart_type.as_str() {
        "pie" => return circular_plot(chart, "Pie", value, detail),
        "donut" => return circular_plot(chart, "Donut", value, detail),
        "percentage" => return circular_plot(chart, "Percentage", value, detail),
        "line" => "Line",
        "area" => "Area",
        "horizontal-bar" => "Horizontal Bar",
        _ => "Bar",
    };
    let (low, high) = chart.datasets.iter().flat_map(|series| series.values.iter().take(slots))
        .fold((0.0_f64, 0.0_f64), |(low, high), &value| (low.min(value), high.max(value)));
    let range = if high > low { high - low } else { 1.0 };
    let mut samples = Vec::new();
    let mut series = Vec::new();
    for (index, dataset) in chart.datasets.iter().enumerate() {
        let mut previous_ratio = 0.0;
        let name = if dataset.name.is_empty() { format!("Series {}", index + 1) } else { dataset.name.clone() };
        for (slot, (label, amount)) in chart.labels.iter().zip(&dataset.values).enumerate() {
            let ratio = (amount - low) / range;
            let formatted = value(*amount);
            samples.push(ReportChartSample {
                slot: slot as i32,
                series: index as i32,
                label: label.as_str().into(),
                detail: format!("{label} · {name} · {}", detail(*amount)).into(),
                value: formatted.into(),
                ratio: ratio as f32,
                previous_ratio,
                start: 0.0,
                end: 0.0,
            });
            previous_ratio = ratio as f32;
        }
        series.push(name.into());
    }
    let ticks = (0..=4).map(|index| axis(low + range * index as f64 / 4.0).into()).collect();
    ReportChartPlot {
        kind: kind.into(),
        title: chart.title.as_str().into(),
        colors: chart_colors(chart),
        zero: (-low / range) as f32,
        ticks: slint_model(ticks),
        labels: slint_model(chart.labels.iter().map(|label| label.as_str().into()).collect()),
        samples: slint_model(samples),
        series: slint_model(series),
        ..Default::default()
    }
}

fn chart_colors(chart: &ReportChart) -> slint::ModelRc<slint::Color> {
    slint_model(chart.colors.iter().map(|color| {
        color.strip_prefix('#').filter(|hex| hex.len() == 6)
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .map(|rgb| slint::Color::from_argb_encoded(0xff00_0000 | rgb))
            .unwrap_or_default()
    }).collect())
}

fn circular_plot(chart: &ReportChart, kind: &str, format: impl Fn(f64) -> String, detail: impl Fn(f64) -> String) -> ReportChartPlot {
    let slices: Vec<_> = chart.labels.iter().enumerate().filter_map(|(slot, label)| {
        let value = chart.datasets.iter().filter_map(|series| series.values.get(slot)).sum::<f64>();
        (value >= 0.0).then_some((label, value))
    }).collect();
    let total: f64 = slices.iter().map(|(_, value)| value).sum();
    let mut sum = 0.0;
    let samples = slices.iter().enumerate().map(|(slot, (label, value))| {
        let start = if total > 0.0 { (sum / total) as f32 } else { 0.0 };
        sum += value;
        let formatted = format(*value);
        ReportChartSample {
            slot: slot as i32,
            label: label.as_str().into(),
            detail: format!("{label} · {}", detail(*value)).into(),
            value: formatted.into(),
            start,
            end: if total > 0.0 { (sum / total) as f32 } else { 0.0 },
            ..Default::default()
        }
    }).collect();
    ReportChartPlot {
        kind: kind.into(),
        title: chart.title.as_str().into(),
        colors: chart_colors(chart),
        labels: slint_model(slices.into_iter().map(|(label, _)| label.as_str().into()).collect()),
        samples: slint_model(samples),
        ..Default::default()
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
