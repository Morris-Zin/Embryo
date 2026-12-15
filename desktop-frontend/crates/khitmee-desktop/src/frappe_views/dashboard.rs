//! DocType dashboard (`/app/<doctype>/view/dashboard`), see `ORACLE.md` section 1.
//!
//! The exported Slint structs are filled field-by-field by `frappe_core`, so
//! chart geometry travels inside them: the first `n` points of a chart are the
//! y-axis ticks (`color_index == -n`, the first tick's `value_text` is the zero
//! line ratio) and the remaining points are the data.

use crate::format;
use crate::frappe_core::boot::frappe_extract_boot;
use crate::frappe_views::tidy_error;
use chrono::Datelike;
use khitmee_erp::sysdefaults::SysDefaults;
use khitmee_erp::views::{parse_dashboard_chart_response, retry_when_busy};
use khitmee_erp::views::{DashboardChartData, NumberCardMeta};
use khitmee_erp::ErpClient;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NumberCardViewModel {
    pub name: String,
    pub id: String,
    pub filters: Value,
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
    #[serde(default)]
    pub document_name: String,
    /// SVG path of a line chart in a 1000 x 1000 view box, empty otherwise.
    pub name: String,
    pub title: String,
    pub chart_type: String,
    pub timespan: String,
    pub interval: String,
    pub from_date: String,
    pub to_date: String,
    pub subtitle: String,
    pub total_text: String,
    pub points: Vec<ChartPointViewModel>,
}

pub const CUSTOM_DATE_RANGE: &str = "Select Date Range";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChartTimeSettings {
    pub timespan: String,
    pub interval: String,
    pub date_range: Option<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DashboardViewState {
    pub doctype: String,
    #[serde(default)]
    pub dashboard_name: String,
    #[serde(default)]
    pub named_dashboard: bool,
    pub number_cards: Vec<NumberCardViewModel>,
    pub chart_cards: Vec<ChartCardViewModel>,
    pub chart_choices: std::collections::HashMap<String, ChartTimeSettings>,
    pub status_message: String,
    pub loading: bool,
}

/// Values the web evaluates `dynamic_filters_json` expressions against.
#[derive(Clone, Debug, Default)]
pub struct DynamicContext {
    pub default_company: String,
    pub fiscal_year: Option<(String, String)>,
    pub fiscal_year_name: Option<String>,
    pub today: String,
}

impl DynamicContext {
    /// The values the web reads from its boot payload.
    pub fn from_boot(boot: &Value, today: String) -> Self {
        let company = boot
            .pointer("/user/defaults/company")
            .or_else(|| boot.pointer("/user/defaults/Company"))
            .map(|value| value.get(0).unwrap_or(value))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let fiscal = |index: usize| {
            boot.pointer(&format!("/current_fiscal_year/{index}"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        Self {
            default_company: company.to_owned(),
            fiscal_year: fiscal(1).zip(fiscal(2)),
            fiscal_year_name: fiscal(0),
            today,
        }
    }

    fn load(client: &ErpClient) -> Self {
        let today = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now())
            .date_naive()
            .format("%Y-%m-%d")
            .to_string();
        let boot = retry_when_busy(|| client.app_html())
            .ok()
            .and_then(|html| frappe_extract_boot(&html))
            .unwrap_or(Value::Null);
        Self::from_boot(&boot, today)
    }

    /// Evaluates the handful of expression shapes ERPNext ships; `None` for
    /// anything that would need a JavaScript engine.
    pub(crate) fn evaluate(&self, expression: &str) -> Option<Value> {
        let expression = expression.trim();
        if expression == "erpnext.utils.get_fiscal_year()" {
            return self.fiscal_year_name.as_deref().map(|year| json!(year));
        }
        let lowered = expression.to_ascii_lowercase();
        if lowered.contains("current_fiscal_year") {
            let year = self.today.get(0..4).unwrap_or("1970");
            let (start, end) = self
                .fiscal_year
                .clone()
                .unwrap_or_else(|| (format!("{year}-01-01"), format!("{year}-12-31")));
            return Some(json!([start, end]));
        }
        if lowered.contains("\"company\"")
            || lowered.contains("'company'")
            || lowered.ends_with("sys_defaults.company")
        {
            return Some(json!(self.default_company));
        }
        if matches!(
            expression.trim_end_matches("()"),
            "frappe.datetime.get_today" | "frappe.datetime.nowdate"
        ) {
            return Some(json!(self.today));
        }
        None
    }
}

/// `filters_json` plus the evaluated `dynamic_filters_json` of a card or chart.
pub fn startup_filter_error(client: &ErpClient, context: &DynamicContext) -> Option<String> {
    if !context.default_company.is_empty() {
        return None;
    }
    let home = client.workspace_desktop_page_with_visibility("Home", Some(true)).ok()?;
    home.charts.iter().find_map(|chart| {
        let document = client.load_doc_with_info("Dashboard Chart", &chart.chart_name).ok()?;
        let filters: serde_json::Map<String, Value> =
            serde_json::from_str(document.doc["dynamic_filters_json"].as_str()?).ok()?;
        filters.iter().find_map(|(field, expression)| {
            let expression = expression.as_str()?;
            expression.trim_start().starts_with("locals[\":Company\"]")
                .then(|| format!("Invalid expression set in filter {field}"))
        })
    })
}

pub fn merged_filters(doc: &Value, context: &DynamicContext) -> Value {
    let parse = |key: &str| {
        doc.get(key)
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
    };
    let static_filters = parse("filters_json");
    let dynamic_filters = parse("dynamic_filters_json");
    let has_dynamic_object = matches!(&dynamic_filters, Some(Value::Object(map)) if !map.is_empty());
    if matches!(static_filters, Some(Value::Object(_))) || has_dynamic_object {
        let mut map = match static_filters {
            Some(Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        match dynamic_filters {
            Some(Value::Object(dynamic)) => {
                for (key, expr) in dynamic {
                    if let Some(value) = expr
                        .as_str()
                        .and_then(|expression| context.evaluate(expression))
                    {
                        map.insert(key, value);
                    }
                }
            }
            Some(Value::Array(dynamic)) => {
                for filter in dynamic.into_iter().filter_map(|item| match item {
                    Value::Array(parts) => Some(parts),
                    _ => None,
                }) {
                    if let (Some(key), Some(expr)) = (
                        filter.get(1).and_then(Value::as_str),
                        filter.get(3).and_then(Value::as_str),
                    ) {
                        if let Some(value) = context.evaluate(expr) {
                            map.insert(key.to_owned(), value);
                        }
                    }
                }
            }
            _ => {}
        }
        return Value::Object(map);
    }
    let mut filters = match static_filters {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    if let Some(Value::Array(dynamic)) = dynamic_filters {
        for mut filter in dynamic.into_iter().filter_map(|item| match item {
            Value::Array(parts) => Some(parts),
            _ => None,
        }) {
            let Some(value) = filter
                .get(3)
                .and_then(Value::as_str)
                .and_then(|expression| context.evaluate(expression))
            else {
                continue;
            };
            filter[3] = value;
            filters.push(Value::Array(filter));
        }
    }
    Value::Array(filters)
}

impl DashboardViewState {
    pub fn display_title(&self) -> String {
        let name = if self.named_dashboard {
            self.dashboard_name.as_str()
        } else {
            self.doctype.as_str()
        };
        if name.is_empty() {
            "Dashboard".to_owned()
        } else if self.named_dashboard && name.to_ascii_lowercase().contains("dashboard") {
            name.to_owned()
        } else {
            format!("{name} Dashboard")
        }
    }

    pub fn load_from_erp(
        client: &ErpClient,
        doctype: &str,
        chart_choices: std::collections::HashMap<String, ChartTimeSettings>,
    ) -> Result<Self, String> {
        let failed = |what: &str, err: String| {
            tidy_error(&format!("Failed to load {what} for {doctype}: {err}"))
        };
        let (card_docs, chart_docs) = std::thread::scope(|scope| {
            let charts = scope.spawn(|| retry_when_busy(|| client.dashboard_chart_docs(doctype)));
            let cards = retry_when_busy(|| client.number_cards_for_doctype(doctype));
            (cards, charts.join().expect("dashboard chart request"))
        });
        let card_docs = card_docs.map_err(|err| failed("number cards", err.to_string()))?;
        let chart_docs = chart_docs.map_err(|err| failed("dashboard charts", err.to_string()))?;
        let state = Self {
            doctype: doctype.to_owned(),
            chart_choices,
            ..Self::default()
        };
        Self::populate_from_docs(client, state, card_docs, chart_docs)
    }

    pub fn load_named_from_erp(
        client: &ErpClient,
        dashboard_name: &str,
        chart_choices: std::collections::HashMap<String, ChartTimeSettings>,
    ) -> Result<Self, String> {
        let failed = |what: &str, err: String| {
            tidy_error(&format!(
                "Failed to load {what} for dashboard {dashboard_name}: {err}"
            ))
        };
        let (card_names, chart_names) = std::thread::scope(|scope| {
            let charts =
                scope.spawn(|| retry_when_busy(|| client.dashboard_permitted_charts(dashboard_name)));
            let cards = retry_when_busy(|| client.dashboard_permitted_cards(dashboard_name));
            (cards, charts.join().expect("permitted dashboard charts request"))
        });
        let card_names = card_names.map_err(|err| failed("permitted cards", err.to_string()))?;
        let chart_names = chart_names.map_err(|err| failed("permitted charts", err.to_string()))?;
        let (card_docs, chart_docs) = std::thread::scope(|scope| {
            let charts =
                scope.spawn(|| retry_when_busy(|| client.dashboard_chart_docs_by_names(&chart_names)));
            let cards = retry_when_busy(|| client.number_cards_by_names(&card_names));
            (cards, charts.join().expect("named dashboard chart docs request"))
        });
        let card_docs = card_docs.map_err(|err| failed("number cards", err.to_string()))?;
        let chart_docs = chart_docs.map_err(|err| failed("dashboard charts", err.to_string()))?;
        let state = Self {
            dashboard_name: dashboard_name.to_owned(),
            named_dashboard: true,
            chart_choices,
            ..Self::default()
        };
        Self::populate_from_docs(client, state, card_docs, chart_docs)
    }

    fn populate_from_docs(
        client: &ErpClient,
        mut state: Self,
        card_docs: Vec<NumberCardMeta>,
        chart_docs: Vec<Value>,
    ) -> Result<Self, String> {
        if card_docs.is_empty() && chart_docs.is_empty() {
            return Ok(state);
        }
        let dynamic = card_docs
            .iter()
            .map(|card| &card.raw)
            .chain(&chart_docs)
            .any(|doc| !text(doc, "dynamic_filters_json").is_empty());
        let mut doctypes = std::collections::BTreeSet::new();
        if !state.named_dashboard && !state.doctype.is_empty() {
            doctypes.insert(state.doctype.clone());
        }
        for card in &card_docs {
            if !card.document_type.is_empty() {
                doctypes.insert(card.document_type.clone());
            }
        }
        for chart in &chart_docs {
            let dt = text(chart, "document_type");
            if !dt.is_empty() {
                doctypes.insert(dt.to_owned());
            }
        }
        let doctypes: Vec<String> = doctypes.into_iter().collect();
        let (defaults, context, metas) = std::thread::scope(|scope| {
            let defaults = scope.spawn(|| client.system_defaults());
            let context = scope.spawn(|| {
                if dynamic {
                    DynamicContext::load(client)
                } else {
                    DynamicContext::default()
                }
            });
            let metas = concurrent_in_order(&doctypes, |dt| {
                (
                    dt.clone(),
                    retry_when_busy(|| client.doctype_metadata(dt)).unwrap_or(Value::Null),
                )
            })
            .into_iter()
            .collect::<std::collections::HashMap<String, Value>>();
            (
                defaults.join().expect("system defaults request"),
                context.join().expect("Desk boot request"),
                metas,
            )
        });

        let card_results = concurrent_in_order(&card_docs, |card| {
            let filters = merged_filters(&card.raw, &context);
            let result = retry_when_busy(|| client.number_card_get_result(&card.raw, Some(&filters)))
                .ok()
                .map(|result| result.value);
            let wants_stats = card
                .raw
                .get("show_percentage_stats")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                != 0;
            let percentage = result.filter(|_| wants_stats).and_then(|value| {
                retry_when_busy(|| client.number_card_percentage_difference(&card.raw, &filters, value))
                    .ok()
                    .flatten()
            });
            (filters, result, percentage)
        });
        let chart_choices = &state.chart_choices;
        let chart_results = concurrent_in_order(&chart_docs, |chart| {
            let name = text(chart, "name");
            let filters = merged_filters(chart, &context);
            let choice = chart_choices.get(name);
            let interval = choice
                .map(|choice| choice.interval.as_str())
                .filter(|interval| !interval.is_empty());
            let timespan = choice
                .map(|choice| choice.timespan.as_str())
                .filter(|timespan| !timespan.is_empty());
            let range = choice.and_then(|choice| choice.date_range.as_ref());
            let request_timespan =
                timespan.filter(|span| *span != CUSTOM_DATE_RANGE || range.is_some());
            if text(chart, "chart_type") == "Custom" {
                let config = json!({
                    "time_interval": interval,
                    "timespan": request_timespan,
                    "from_date": range.map(|(start, _)| start.as_str()),
                    "to_date": range.map(|(_, end)| end.as_str()),
                    "heatmap_year": Value::Null,
                });
                return retry_when_busy(|| {
                    crate::frappe_workspace::chart_filters::fetch_filtered_chart(
                        client, chart, &config, &filters, true,
                    )
                })
                .map(|payload| parse_dashboard_chart_response(name, text(chart, "type"), &payload));
            }
            retry_when_busy(|| {
                client.dashboard_chart_get_raw(
                    name,
                    Some(&filters),
                    true,
                    interval,
                    request_timespan,
                    range.map(|(start, _)| start.as_str()),
                    range.map(|(_, end)| end.as_str()),
                )
            })
            .map(|payload| parse_dashboard_chart_response(name, text(chart, "type"), &payload))
        });

        for (index, (card, (filters, result, percentage))) in
            card_docs.iter().zip(card_results).enumerate()
        {
            let dt = if card.document_type.is_empty() {
                state.doctype.as_str()
            } else {
                card.document_type.as_str()
            };
            let currency = !text(&card.raw, "currency").is_empty()
                || metas.get(dt).is_some_and(|meta| {
                    is_currency_field(meta, dt, text(&card.raw, "aggregate_function_based_on"))
                });
            let mut vm = build_number_card_vm(card, result, currency, percentage, &defaults);
            vm.accent_index = (index % 6) as i32;
            vm.filters = filters;
            state.number_cards.push(vm);
        }

        for (chart, data) in chart_docs.iter().zip(chart_results) {
            let name = text(chart, "name");
            let choice = state.chart_choices.get(name);
            let interval = choice
                .map(|choice| choice.interval.as_str())
                .filter(|interval| !interval.is_empty());
            let timespan = choice
                .map(|choice| choice.timespan.as_str())
                .filter(|timespan| !timespan.is_empty());
            let range = choice.and_then(|choice| choice.date_range.as_ref());
            let dt = {
                let raw = text(chart, "document_type");
                if raw.is_empty() { state.doctype.as_str() } else { raw }
            };
            let currency = !text(chart, "currency").is_empty()
                || metas
                    .get(dt)
                    .is_some_and(|meta| is_currency_field(meta, dt, text(chart, "value_based_on")));
            let mut vm = build_chart_card_vm(chart, data.as_ref().ok(), currency, &defaults);
            if let Some(value) = timespan {
                vm.timespan = value.to_owned();
            }
            if let Some(value) = interval {
                vm.interval = value.to_owned();
            }
            if let Some((start, end)) = range {
                vm.from_date = start.clone();
                vm.to_date = end.clone();
            }
            if let Err(err) = data {
                vm.subtitle = tidy_error(&format!("Could not load: {err}"));
            }
            state.chart_cards.push(vm);
        }
        Ok(state)
    }

    pub fn failed(doctype: &str, message: &str) -> Self {
        Self {
            doctype: doctype.to_owned(),
            status_message: message.to_owned(),
            ..Self::default()
        }
    }

    pub fn failed_named(dashboard_name: &str, message: &str) -> Self {
        Self {
            dashboard_name: dashboard_name.to_owned(),
            named_dashboard: true,
            status_message: message.to_owned(),
            ..Self::default()
        }
    }
}

fn text<'a>(doc: &'a Value, key: &str) -> &'a str {
    doc.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub(crate) fn is_currency_field(meta: &Value, doctype: &str, fieldname: &str) -> bool {
    meta.get("docs")
        .and_then(Value::as_array)
        .and_then(|docs| docs.iter().find(|doc| text(doc, "name") == doctype))
        .and_then(|doc| doc.get("fields"))
        .and_then(Value::as_array)
        .map(|fields| {
            fields.iter().any(|field| {
                text(field, "fieldname") == fieldname && text(field, "fieldtype") == "Currency"
            })
        })
        .unwrap_or(false)
}

/// The web's `shorten_number(value, country, min_digits)` for western grouping:
/// returns the mantissa and its `K`/`M`/`B`/`T` suffix.
pub fn shorten_number(value: f64, min_digits: usize) -> (f64, &'static str) {
    let digits = format!("{:.0}", value.abs().trunc()).len();
    if digits < min_digits {
        return (value.round(), "");
    }
    let abs = value.abs();
    let (divisor, suffix) = if abs >= 1e12 {
        (1e12, "T")
    } else if abs >= 1e9 {
        (1e9, "B")
    } else if abs >= 1e6 {
        (1e6, "M")
    } else if abs >= 1e3 {
        (1e3, "K")
    } else {
        (1.0, "")
    };
    ((value / divisor * 100.0).round() / 100.0, suffix)
}

fn plain_number(value: f64, defaults: &SysDefaults) -> String {
    if (value - value.round()).abs() < 1e-9 {
        format::format_number(value, 0, defaults)
    } else {
        format::format_number(value, defaults.currency_precision, defaults)
    }
}

pub fn build_number_card_vm(
    meta: &NumberCardMeta,
    result: Option<f64>,
    currency: bool,
    percentage: Option<f64>,
    defaults: &SysDefaults,
) -> NumberCardViewModel {
    let full = meta
        .raw
        .get("show_full_number")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        != 0;
    let value = match result {
        None => "N/A".to_owned(),
        Some(number) if meta.function.eq_ignore_ascii_case("Count") => {
            plain_number(number, defaults)
        }
        Some(number) => {
            let (mantissa, suffix) = if full {
                (number, "")
            } else {
                shorten_number(number, 5)
            };
            let formatted = if currency {
                format::format_currency(mantissa, Some(text(&meta.raw, "currency")), defaults)
            } else {
                plain_number(mantissa, defaults)
            };
            format!("{formatted} {suffix}").trim_end().to_owned()
        }
    };
    let caption = match text(&meta.raw, "stats_time_interval") {
        "Daily" => "since yesterday",
        "Weekly" => "since last week",
        "Monthly" => "since last month",
        "Yearly" => "since last year",
        _ => "",
    };
    let trend = percentage
        .map(|change| {
            let arrow = if change > 0.0 {
                "↑ "
            } else if change < 0.0 {
                "↓ "
            } else {
                ""
            };
            format!("{arrow}{} %", plain_number(change.abs(), defaults))
        })
        .unwrap_or_default();
    NumberCardViewModel {
        name: meta.document_type.clone(),
        id: meta.name.clone(),
        filters: json!([]),
        label: meta.label.clone(),
        value,
        subtitle: if trend.is_empty() {
            String::new()
        } else {
            caption.to_owned()
        },
        trend,
        trend_positive: percentage.unwrap_or(0.0) >= 0.0,
        accent_index: 0,
    }
}

/// Axis bounds and step covering `values` with at most eight tick labels.
pub fn axis_scale(values: &[f64]) -> (f64, f64, f64) {
    let max = values.iter().copied().fold(0.0_f64, f64::max);
    let min = values.iter().copied().fold(0.0_f64, f64::min);
    let span = max - min;
    if span <= 0.0 || !span.is_finite() {
        return (0.0, 5.0, 1.0);
    }
    let raw = span / 7.0;
    let magnitude = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .iter()
        .map(|factor| factor * magnitude)
        .find(|step| *step >= raw)
        .unwrap_or(10.0 * magnitude);
    ((min / step).floor() * step, (max / step).ceil() * step, step)
}

fn axis_label(value: f64, currency: Option<&str>, defaults: &SysDefaults) -> String {
    let (mantissa, suffix) = shorten_number(value, 4);
    let decimals = (0..2)
        .find(|decimals| {
            let scaled = mantissa * 10f64.powi(*decimals);
            (scaled - scaled.round()).abs() < 1e-6
        })
        .unwrap_or(2);
    let number = format::format_number(mantissa, decimals as usize, defaults);
    let number = format!("{number} {suffix}").trim_end().to_owned();
    let Some(code) = currency else {
        return number;
    };
    let code = code.trim();
    let symbol = if code.is_empty() || code.eq_ignore_ascii_case(&defaults.default_currency) {
        defaults.currency_symbol.as_str()
    } else {
        code
    };
    if defaults.currency_symbol_on_right {
        format!("{number} {symbol}")
    } else {
        format!("{symbol} {number}")
    }
}

/// X labels as the web thins them: month series show every other month with the
/// year on January; other long series show every n-th label.
pub fn axis_x_labels(labels: &[String]) -> Vec<String> {
    let months: Option<Vec<chrono::NaiveDate>> = labels
        .iter()
        .map(|label| {
            chrono::NaiveDate::parse_from_str(&format!("1 {label}"), "%d %b %Y").ok()
        })
        .collect();
    if let Some(months) = months {
        let thin = months.len() > 8;
        return months
            .iter()
            .map(|date| {
                if thin && date.month() % 2 == 0 {
                    String::new()
                } else if date.month() == 1 {
                    date.year().to_string()
                } else {
                    date.format("%b").to_string()
                }
            })
            .collect();
    }
    let step = labels.len().div_ceil(8).max(1);
    labels
        .iter()
        .enumerate()
        .map(|(index, label)| {
            if index % step == 0 {
                label.clone()
            } else {
                String::new()
            }
        })
        .collect()
}

pub fn build_chart_card_vm(
    chart: &Value,
    data: Option<&DashboardChartData>,
    currency: bool,
    defaults: &SysDefaults,
) -> ChartCardViewModel {
    let chart_type = normalize_chart_type(text(chart, "type"));
    let title = match text(chart, "chart_name") {
        "" => text(chart, "name"),
        title => title,
    };
    let timeseries = chart.get("timeseries").and_then(Value::as_i64).unwrap_or(0) != 0;
    let mut vm = ChartCardViewModel {
        document_name: text(chart, "name").to_owned(),
        name: String::new(),
        title: title.to_owned(),
        chart_type: chart_type.clone(),
        timespan: text(chart, "timespan").to_owned(),
        interval: text(chart, "time_interval").to_owned(),
        from_date: text(chart, "from_date").to_owned(),
        to_date: text(chart, "to_date").to_owned(),
        subtitle: "Last synced just now".to_owned(),
        total_text: if timeseries {
            format!(
                "{} · {}",
                text(chart, "timespan"),
                text(chart, "time_interval")
            )
        } else {
            String::new()
        },
        points: Vec::new(),
    };
    let Some(data) = data else {
        return vm;
    };
    let values: Vec<f64> = data
        .datasets
        .first()
        .map(|series| series.values.clone())
        .unwrap_or_default();
    if values.is_empty() || data.labels.is_empty() {
        return vm;
    }
    let count = data.labels.len().min(values.len());
    let (labels, values) = (&data.labels[..count], &values[..count]);
    let currency_code = text(chart, "currency");
    let tooltip = |label: &str, value: f64| {
        let value = if currency {
            format::format_currency(value, Some(currency_code), defaults)
        } else {
            plain_number(value, defaults)
        };
        format!("{label}: {value}")
    };

    if matches!(chart_type.as_str(), "Donut" | "Pie" | "Percentage") {
        let total: f64 = values.iter().map(|value| value.max(0.0)).sum();
        if total <= 0.0 {
            return vm;
        }
        let mut cumulative = 0.0;
        for (index, (label, value)) in labels.iter().zip(values).enumerate() {
            cumulative += value.max(0.0) / total;
            vm.points.push(ChartPointViewModel {
                label: label.clone(),
                value: *value,
                value_text: format!(
                    "{} ({:.0}%)",
                    tooltip(label, *value),
                    value.max(0.0) / total * 100.0
                ),
                ratio: cumulative.min(1.0) as f32,
                color_index: (index % 6) as i32,
            });
        }
        return vm;
    }

    let (low, high, step) = axis_scale(values);
    let ratio = |value: f64| ((value - low) / (high - low)).clamp(0.0, 1.0) as f32;
    let ticks = ((high - low) / step).round() as i32 + 1;
    for tick in 0..ticks {
        let value = low + step * f64::from(tick);
        vm.points.push(ChartPointViewModel {
            label: axis_label(value, currency.then_some(currency_code), defaults),
            value,
            value_text: format!("{:.5}", ratio(0.0)),
            ratio: ratio(value),
            color_index: -ticks,
        });
    }
    for ((label, axis), value) in labels.iter().zip(axis_x_labels(labels)).zip(values) {
        vm.points.push(ChartPointViewModel {
            label: axis,
            value: *value,
            value_text: tooltip(label, *value),
            ratio: ratio(*value),
            color_index: 0,
        });
    }
    if chart_type == "Line" {
        vm.name = values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                format!(
                    "{} {:.1} {:.1}",
                    if index == 0 { "M" } else { "L" },
                    (index as f64 + 0.5) / count as f64 * 1000.0,
                    (1.0 - f64::from(ratio(*value))) * 1000.0
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
    }
    vm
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

#[cfg(test)]
mod tests {
    use super::*;
    use khitmee_erp::views::{parse_number_card_metas, DashboardChartSeries};

    fn usd() -> SysDefaults {
        SysDefaults {
            default_currency: "USD".to_owned(),
            currency_symbol: "$".to_owned(),
            ..SysDefaults::default()
        }
    }

    fn data(labels: &[&str], values: &[f64]) -> DashboardChartData {
        DashboardChartData {
            chart_name: "c".to_owned(),
            chart_type: "Bar".to_owned(),
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
            datasets: vec![DashboardChartSeries {
                name: "s".to_owned(),
                values: values.to_vec(),
                chart_type: None,
            }],
            y_markers: vec![],
        }
    }

    #[test]
    fn number_cards_format_like_the_web_widget() {
        let metas = parse_number_card_metas(&json!([{
            "name": "Total Outgoing Bills", "label": "Total Outgoing Bills",
            "document_type": "Sales Invoice", "function": "Sum",
            "stats_time_interval": "Monthly"
        }]));
        let zero = build_number_card_vm(&metas[0], Some(0.0), true, None, &usd());
        assert_eq!(zero.name, "Sales Invoice");
        assert_eq!(zero.value, "$ 0.00");
        assert_eq!(zero.trend, "");
        let large = build_number_card_vm(&metas[0], Some(3_054_662.99), true, Some(-5.0), &usd());
        assert_eq!(large.value, "$ 3.05 M");
        assert_eq!(large.trend, "↓ 5 %");
        assert_eq!(large.subtitle, "since last month");
        assert!(!large.trend_positive);
        let failed = build_number_card_vm(&metas[0], None, true, None, &usd());
        assert_eq!(failed.value, "N/A");
    }

    #[test]
    fn configured_card_and_chart_currency_wins_over_the_site_default() {
        let metas = parse_number_card_metas(&json!([{
            "name": "Kyat Sales", "label": "Kyat Sales", "currency": "MMK",
            "document_type": "Sales Invoice", "function": "Sum"
        }]));
        let card = build_number_card_vm(&metas[0], Some(1_500.0), true, None, &usd());
        assert!(card.value.starts_with("MMK "), "{}", card.value);
        let chart = json!({"name": "Kyat", "type": "Bar", "timeseries": 1, "currency": "MMK",
            "timespan": "Last Year", "time_interval": "Monthly"});
        let vm = build_chart_card_vm(&chart, Some(&data(&["Jan 2026", "Feb 2026"], &[100.0, 200.0])), true, &usd());
        assert!(vm.points.iter().any(|point| point.label.starts_with("MMK ")));
        assert!(vm.points.iter().all(|point| !point.label.starts_with("$ ")));
    }

    #[test]
    fn bar_chart_carries_axis_ticks_then_data() {
        let chart = json!({"name": "Bills", "type": "Bar", "timeseries": 1,
            "timespan": "Last Year", "time_interval": "Monthly"});
        let labels = [
            "Dec 2025", "Jan 2026", "Feb 2026", "Mar 2026", "Apr 2026", "May 2026", "Jun 2026",
            "Jul 2026", "Aug 2026", "Sep 2026", "Oct 2026", "Nov 2026",
        ];
        let mut values = [2_500_000.0; 12];
        values[6] = 3_194_281.0;
        let vm = build_chart_card_vm(&chart, Some(&data(&labels, &values)), true, &usd());
        assert_eq!(vm.total_text, "Last Year · Monthly");
        assert_eq!(vm.points[0].color_index, -8);
        assert_eq!(vm.points[0].label, "$ 0");
        assert_eq!(vm.points[1].label, "$ 500 K");
        assert_eq!(vm.points[5].label, "$ 2.5 M");
        assert_eq!(vm.points[7].label, "$ 3.5 M");
        assert_eq!(vm.points.len(), 20);
        let shown: Vec<&str> = vm.points[8..].iter().map(|p| p.label.as_str()).collect();
        assert_eq!(shown, ["", "2026", "", "Mar", "", "May", "", "Jul", "", "Sep", "", "Nov"]);
        assert!((vm.points[14].ratio - 3_194_281.0 / 3_500_000.0).abs() < 1e-4);
        assert!(vm.points[14].value_text.starts_with("Jun 2026: $ 3,194,281"));
    }

    #[test]
    fn line_and_donut_charts_and_empty_data() {
        let line = build_chart_card_vm(
            &json!({"name": "L", "type": "Line"}),
            Some(&data(&["a", "b"], &[1.0, 2.0])),
            false,
            &usd(),
        );
        assert!(line.name.starts_with("M 250.0 "));
        assert_eq!(line.document_name, "L");
        let donut = build_chart_card_vm(
            &json!({"name": "D", "type": "Donut"}),
            Some(&data(&["a", "b"], &[1.0, 3.0])),
            false,
            &usd(),
        );
        assert!((donut.points[0].ratio - 0.25).abs() < 1e-6);
        assert_eq!(donut.document_name, "D");
        assert!((donut.points[1].ratio - 1.0).abs() < 1e-6);
        let empty = build_chart_card_vm(&json!({"name": "E"}), Some(&data(&[], &[])), false, &usd());
        assert!(empty.points.is_empty());
        assert_eq!(axis_scale(&[]), (0.0, 5.0, 1.0));
        assert_eq!(axis_scale(&[-40.0, 100.0]), (-40.0, 100.0, 20.0));
    }

    #[test]
    fn dynamic_context_mirrors_the_boot_payload() {
        let empty = DynamicContext::from_boot(&Value::Null, "2026-12-02".to_owned());
        assert_eq!(empty.default_company, "");
        assert_eq!(empty.fiscal_year, None);
        assert_eq!(empty.fiscal_year_name, None);
        let boot = json!({"user": {"defaults": {"company": "Khit"}},
            "current_fiscal_year": ["FY", "2026-04-01", "2027-03-31"]});
        let context = DynamicContext::from_boot(&boot, "2026-12-02".to_owned());
        assert_eq!(context.default_company, "Khit");
        assert_eq!(context.fiscal_year.unwrap().0, "2026-04-01");
        assert_eq!(context.fiscal_year_name.as_deref(), Some("FY"));
    }

    #[test]
    fn dynamic_filters_are_evaluated_like_the_web() {
        let context = DynamicContext {
            default_company: String::new(),
            fiscal_year: Some(("2026-01-01".to_owned(), "2026-12-31".to_owned())),
            fiscal_year_name: Some("FY 2026".to_owned()),
            today: "2026-12-02".to_owned(),
        };
        let doc = json!({
            "filters_json": r#"[["Sales Invoice","docstatus","=","1"]]"#,
            "dynamic_filters_json": r#"[["Sales Invoice","company","=","frappe.defaults.get_user_default(\"Company\")"],["Sales Invoice","posting_date","Between","(frappe.boot.current_fiscal_year || []).slice(1)"],["Sales Invoice","x","=","window.alert(1)"]]"#,
        });
        assert_eq!(
            merged_filters(&doc, &context),
            json!([
                ["Sales Invoice", "docstatus", "=", "1"],
                ["Sales Invoice", "company", "=", ""],
                ["Sales Invoice", "posting_date", "Between", ["2026-01-01", "2026-12-31"]],
            ])
        );

        let report_chart = json!({
            "filters_json": r#"{"periodicity":"Yearly"}"#,
            "dynamic_filters_json": r#"{"company":"frappe.defaults.get_user_default(\"Company\")"}"#,
        });
        assert_eq!(
            merged_filters(&report_chart, &context),
            json!({"periodicity": "Yearly", "company": ""})
        );

        let doctype_with_empty_dynamic_object = json!({
            "filters_json": "[]",
            "dynamic_filters_json": "{}",
        });
        assert_eq!(
            merged_filters(&doctype_with_empty_dynamic_object, &context),
            json!([])
        );
    }

    #[test]
    fn report_chart_dynamic_filters_evaluate_get_fiscal_year() {
        let boot = json!({
            "user": {"defaults": {"company": "Khit Co"}},
            "current_fiscal_year": ["2026-2027", "2026-04-01", "2027-03-31"]
        });
        let context = DynamicContext::from_boot(&boot, "2026-12-02".to_owned());
        assert_eq!(
            context.evaluate("erpnext.utils.get_fiscal_year()"),
            Some(json!("2026-2027"))
        );
        let report_chart = json!({
            "filters_json": r#"{"periodicity":"Yearly"}"#,
            "dynamic_filters_json": r#"{"company":"frappe.defaults.get_user_default(\"Company\")","fiscal_year":"erpnext.utils.get_fiscal_year()"}"#,
        });
        assert_eq!(
            merged_filters(&report_chart, &context),
            json!({
                "periodicity": "Yearly",
                "company": "Khit Co",
                "fiscal_year": "2026-2027",
            })
        );

        let missing_fy = DynamicContext::from_boot(
            &json!({"user": {"defaults": {"company": "Khit Co"}}}),
            "2026-12-02".to_owned(),
        );
        assert_eq!(missing_fy.evaluate("erpnext.utils.get_fiscal_year()"), None);
        assert_eq!(
            merged_filters(&report_chart, &missing_fy),
            json!({
                "periodicity": "Yearly",
                "company": "Khit Co",
            })
        );
    }
}

#[cfg(test)]
#[path = "dashboard_load_tests.rs"]
mod load_tests;

const DASHBOARD_CONCURRENCY: usize = 6;

fn concurrent_in_order<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let work = &work;
    items.chunks(DASHBOARD_CONCURRENCY).flat_map(|chunk| std::thread::scope(|scope| {
        let handles = chunk.iter().map(|item| scope.spawn(move || work(item))).collect::<Vec<_>>();
        handles.into_iter().map(|handle| handle.join().expect("dashboard request")).collect::<Vec<_>>()
    })).collect()
}
