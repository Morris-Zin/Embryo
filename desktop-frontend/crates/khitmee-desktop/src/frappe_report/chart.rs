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
    let values: Vec<f64> = chart.datasets.iter()
        .flat_map(|series| (0..slots).map(|slot| series.values.get(slot).copied().unwrap_or(0.0)))
        .collect();
    let interval_values = frappe_chart_intervals(&values, matches!(chart.chart_type.as_str(), "line" | "area"));
    let low = interval_values.first().copied().unwrap_or(0.0);
    let high = interval_values.last().copied().unwrap_or(1.0);
    let range = if high > low { high - low } else { 1.0 };
    let series: Vec<String> = chart.datasets.iter().enumerate().map(|(index, dataset)| {
        if dataset.name.is_empty() { format!("Series {}", index + 1) } else { dataset.name.clone() }
    }).collect();
    let slot_details: Vec<String> = (0..slots).map(|slot| {
        let rows = chart.datasets.iter().zip(&series).map(|(dataset, name)| {
            let amount = dataset.values.get(slot).copied().unwrap_or(0.0);
            format!("{name}  {}", detail(amount))
        }).collect::<Vec<_>>();
        format!("{}\n{}", chart.labels[slot], rows.join("\n"))
    }).collect();
    let mut samples = Vec::new();
    for (index, dataset) in chart.datasets.iter().enumerate() {
        let mut previous_ratio = 0.0;
        for (slot, label) in chart.labels.iter().enumerate() {
            let amount = dataset.values.get(slot).copied().unwrap_or(0.0);
            let ratio = (amount - low) / range;
            let formatted = value(amount);
            samples.push(ReportChartSample {
                slot: slot as i32,
                series: index as i32,
                label: label.as_str().into(),
                detail: slot_details[slot].clone().into(),
                detail_value: detail(amount).into(),
                value: formatted.into(),
                ratio: ratio as f32,
                previous_ratio,
                start: 0.0,
                end: 0.0,
            });
            previous_ratio = ratio as f32;
        }
    }
    let ticks = interval_values.iter().map(|tick| axis(*tick).into()).collect::<Vec<_>>();
    ReportChartPlot {
        kind: kind.into(),
        title: chart.title.as_str().into(),
        colors: chart_colors(chart),
        zero: (-low / range).clamp(0.0, 1.0) as f32,
        ticks: slint_model(ticks),
        labels: slint_model(chart.labels.iter().map(|label| label.as_str().into()).collect()),
        samples: slint_model(samples),
        series: slint_model(series.into_iter().map(Into::into).collect()),
        ..Default::default()
    }
}

// frappe-charts 2.0.0-rc31 calcChartIntervals.
fn frappe_chart_intervals(values: &[f64], with_minimum: bool) -> Vec<f64> {
    let max = values.iter().copied().filter(|value| value.is_finite()).fold(f64::NEG_INFINITY, f64::max);
    let min = values.iter().copied().filter(|value| value.is_finite()).fold(f64::INFINITY, f64::min);
    if !max.is_finite() || !min.is_finite() { return vec![0.0, 1.0]; }
    if max >= 0.0 && min >= 0.0 {
        return chart_intervals(max, if with_minimum { min } else { 0.0 });
    }
    if max > 0.0 && min < 0.0 {
        let abs_min = min.abs();
        if max >= abs_min {
            return positive_first_intervals(max, abs_min);
        }
        let mut intervals = positive_first_intervals(abs_min, max);
        intervals.reverse();
        return intervals.into_iter().map(|value| -value).collect();
    }
    let pseudo_max = min.abs();
    let pseudo_min = max.abs();
    let mut intervals = chart_intervals(pseudo_max, if with_minimum { pseudo_min } else { 0.0 });
    intervals.reverse();
    intervals.into_iter().map(|value| -value).collect()
}

fn positive_first_intervals(max: f64, abs_min: f64) -> Vec<f64> {
    let mut intervals = chart_intervals(max, 0.0);
    let interval = intervals.get(1).copied().unwrap_or(1.0) - intervals.first().copied().unwrap_or(0.0);
    let mut value = 0.0;
    while value < abs_min {
        value += interval;
        intervals.insert(0, -value);
    }
    intervals
}

fn chart_intervals(max: f64, min: f64) -> Vec<f64> {
    let exponent = if max == 0.0 { 0 } else { max.abs().log10().floor() as i32 };
    let magnitude = 10_f64.powi(exponent);
    let mut lower = (min / magnitude).floor() * magnitude;
    let mut step = magnitude;
    let mut parts = 5_i32;
    if max > lower {
        step = nice_step(max - lower);
        lower = (lower / step).floor() * step;
        parts = ((max - lower) / step).ceil() as i32;
    }
    (0..=parts).map(|index| precision12(lower + step * index as f64)).collect()
}

fn precision12(value: f64) -> f64 {
    if !value.is_finite() { return value; }
    format!("{value:.11e}").parse().unwrap_or(value)
}

fn nice_step(range: f64) -> f64 {
    let rough = range / 5.0;
    if rough <= 0.0 || !rough.is_finite() { return 1.0; }
    let magnitude = 10_f64.powi(rough.log10().floor() as i32);
    [1.0, 2.0, 2.5, 5.0, 10.0].into_iter()
        .find(|step| step * magnitude >= rough)
        .unwrap_or(10.0) * magnitude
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

#[cfg(test)]
mod tests {
    use super::*;
    use khitmee_erp::report::ReportChartDataset;
    use slint::Model;

    fn chart(chart_type: &str, values: &[&[f64]]) -> ReportChart {
        ReportChart {
            chart_type: chart_type.into(),
            title: String::new(),
            colors: Vec::new(),
            options: Default::default(),
            labels: vec!["Jan".into(), "Feb".into()],
            datasets: values.iter().enumerate().map(|(index, values)| ReportChartDataset {
                name: format!("Series {}", index + 1),
                values: values.to_vec(),
            }).collect(),
        }
    }

    fn ticks(plot: &ReportChartPlot) -> Vec<String> {
        plot.ticks.iter().map(|tick| tick.to_string()).collect()
    }

    #[test]
    fn axis_ticks_use_frappe_charts_nice_intervals() {
        let bar = project_formatted(&chart("bar", &[&[120.0, 240.0]]), short_number, short_number, short_number);
        assert_eq!(ticks(&bar), vec!["0", "50", "100", "150", "200", "250"]);
        assert_eq!(bar.samples.iter().map(|sample| sample.ratio).max_by(f32::total_cmp).unwrap(), 0.96);

        let line = project_formatted(&chart("line", &[&[120.0, 240.0]]), short_number, short_number, short_number);
        assert_eq!(ticks(&line), vec!["100", "150", "200", "250"]);
        assert_eq!(line.zero, 0.0);

        let short = project_formatted(&chart("line", &[&[120.0]]), short_number, short_number, short_number);
        assert_eq!(ticks(&short).first().map(String::as_str), Some("0"));
        assert!(short.samples.iter().all(|sample| (0.0..=1.0).contains(&sample.ratio)));

        let mixed = project_formatted(&chart("bar", &[&[-90.0, 150.0]]), short_number, short_number, short_number);
        assert_eq!(ticks(&mixed), vec!["-100", "-50", "0", "50", "100", "150"]);

        let tight = project_formatted(&chart("line", &[&[190.0, 240.0]]), short_number, short_number, short_number);
        assert_eq!(ticks(&tight), vec!["100", "150", "200", "250"]);
    }

    #[test]
    fn hover_detail_groups_every_series_at_the_label() {
        let plot = project_formatted(
            &chart("line", &[&[10.0, 20.0], &[30.0, 40.0]]),
            short_number,
            |value| format!("{value:.0}"),
            |value| format!("{value:.0}"),
        );
        let samples = plot.samples.iter().collect::<Vec<_>>();
        assert_eq!(samples[0].detail.as_str(), "Jan\nSeries 1  10\nSeries 2  30");
        assert_eq!(samples[0].detail, samples[2].detail);
        assert_eq!(samples[1].detail.as_str(), "Feb\nSeries 1  20\nSeries 2  40");
    }
}
